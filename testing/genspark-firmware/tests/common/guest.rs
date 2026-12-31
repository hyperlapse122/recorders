//! A firmware image without anything from the manufacturer: a small program for
//! the pi32v2 core that drives the radio like the real firmware, and answers a
//! central with packets that were prepared for exactly one conversation.

use super::peer::Packet;

/// Where the application runs, and where it starts.
const FLASH: u32 = 0x600_0000;
const ENTRY: usize = 0x100;
const DATA: usize = 0x2_0000;

const RADIO: u32 = 0xf0_0000;
const COMMAND: u32 = RADIO + 0x801c;
const ENABLE: u32 = RADIO + 0x8028;
const ACKNOWLEDGE: u32 = RADIO + 0x802c;
const TABLE: u32 = RADIO + 0xfc84;

/// The parameter block of the link. This address keeps both receive flags in
/// one pair of bytes, and both receive headers in one word.
const BLOCK: u32 = 0x11_2002;
const BUFFERS: u32 = 0x11_0000;
const BLOCKS: u32 = 0x11_1000;

const PERIPHERAL: u32 = 7;

/// Adds the header and the scrambler of an update image.
fn image(mut application: Vec<u8>, key: u16) -> Vec<u8> {
    for (index, block) in application.chunks_mut(32).enumerate() {
        let mut stream = key ^ (index * 8) as u16;
        for byte in block {
            *byte ^= stream as u8;
            stream = stream << 1 ^ if stream & 0x8000 != 0 { 0x1021 } else { 0 };
        }
    }
    [b"<<602GSPKtest0.0.0>>".to_vec(), application].concat()
}

/// An image whose first instruction does not exist.
pub(crate) fn broken(key: u16) -> Vec<u8> {
    image(vec![0xff; 0x1000], key)
}

/// An image that waits for ever.
pub(crate) fn idle(key: u16) -> Vec<u8> {
    let mut guest = Guest::default();
    guest.sleep_for_ever();
    guest.image(key)
}

/// An image that advertises, accepts one connection, and then sends the packets
/// of `answers`: the first ones at once, and the others each after one packet
/// of the central.
pub(crate) fn recorder(advertising: &[Vec<u8>; 2], answers: &[Vec<Packet>], key: u16) -> Vec<u8> {
    let mut guest = Guest::default();
    guest.advertise(advertising);
    guest.accept();
    for (index, packets) in answers.iter().enumerate() {
        if index > 0 {
            guest.receive();
        }
        for (kind, payload) in packets {
            guest.send(*kind, payload);
        }
    }
    guest.sleep_for_ever();
    guest.image(key)
}

/// Interrupts 72 to 79 of the first core.
const INTERRUPTS: u32 = 0xff_e124;

/// Registers 0, 1, and 4 are scratch, 2 and 3 point to the flag and the length of
/// the next packet to receive, 5 counts received packets, and 6 and 7
/// acknowledge the radio's interrupts.
#[derive(Default)]
struct Guest {
    code: Vec<u16>,
    data: Vec<u8>,
    sent: u32,
}

impl Guest {
    fn image(self, key: u16) -> Vec<u8> {
        let mut application = vec![0; ENTRY];
        application.extend(self.code.iter().flat_map(|half| half.to_le_bytes()));
        assert!(application.len() < DATA);
        application.resize(DATA, 0);
        application.extend(self.data);
        image(application, key)
    }

    fn set(&mut self, register: u16, value: u32) {
        self.code
            .extend([0xffc0 | register, value as u16, (value >> 16) as u16]);
    }

    fn store_word(&mut self, address: u32, value: u32) {
        self.set(1, address);
        self.set(0, value);
        self.code.push(0x6080 | 1 << 4);
    }

    fn store_byte(&mut self, address: u32, value: u32) {
        self.set(1, address);
        self.set(0, value & 0xff);
        self.code.push(0x4088 | 1 << 4);
    }

    /// Stores the two halves of a pointer, which the block keeps apart.
    fn store_pointer(&mut self, low: u32, high: u32, value: u32) {
        for (at, half) in [(low, value), (high, value >> 16)] {
            self.store_byte(BLOCK + at, half);
            self.store_byte(BLOCK + at + 1, half >> 8);
        }
    }

    fn command(&mut self, register: u32, value: u32) {
        self.store_word(COMMAND + 4, value);
        self.store_word(COMMAND, 5 | register << 10);
    }

    fn sleep_for_ever(&mut self) {
        self.store_word(INTERRUPTS, 0);
        self.code.extend([IDLE, goto(-2)]);
    }

    /// Sleeps until `register` is not 0. `look` looks again.
    fn wait(&mut self, register: u16, look: impl FnOnce(&mut Self)) {
        let start = self.code.len();
        look(self);
        self.code.push(branch_unless_zero(register, 2));
        self.code.push(IDLE);
        self.code
            .push(goto(start as i32 - (self.code.len() as i32 + 1)));
    }

    /// The function `take`: acknowledges the interrupts, and empties a receive
    /// buffer. The radio sends nothing while both are full.
    fn define_take(&mut self) {
        self.code.extend([
            goto(TAKE_LENGTH),
            store_acknowledge(),
            load_byte(0, 2),
            branch_unless_zero(0, 1),
            RETURN,
            load_byte(4, 3),
        ]);
        self.set(0, 0);
        self.code.extend([
            0x4088 | 2 << 4,     // b[r2] = r0
            0x2038 | 2,          // r2 ^= 1
            0x2038 | 1 << 8 | 3, // r3 ^= 2
            branch_unless_zero(4, 1),
            RETURN,
            add(5, 1),
            RETURN,
        ]);
        assert_eq!(self.code.len() as i32, TAKE_LENGTH + 1);
    }

    fn call_take(&mut self) {
        let offset = 1 - (self.code.len() as i32 + 2);
        let bits = offset as u32 & 0x3f_ffff;
        self.code
            .extend([0xea80 | (bits >> 16) as u16, bits as u16]);
    }

    fn add(&mut self, data: &[u8]) -> u32 {
        let at = self.data.len();
        self.data.extend(data);
        FLASH + (DATA + at) as u32
    }

    fn advertise(&mut self, advertising: &[Vec<u8>; 2]) {
        self.define_take();
        self.set(5, 0);
        self.set(6, ACKNOWLEDGE);
        self.set(7, 0xffff);
        // The radio's interrupts end `idle`. No handler runs without the global switch.
        self.store_word(INTERRUPTS, 0xff00_0000);
        self.store_word(TABLE, BLOCKS);
        self.store_word(BLOCKS, 1 << 31 | BLOCK);
        for (index, packet) in (0..).zip(advertising) {
            let data = self.add(packet);
            // ADV_IND or SCAN_RSP, both from a random address.
            self.store_byte(BLOCK + 22 + 2 * index, 0x10 + 4 * index);
            self.store_byte(BLOCK + 27 + 2 * index, packet.len() as u32);
            self.store_pointer(18 + 2 * index, 0x11a + 2 * index, data);
            self.store_pointer(30 + 2 * index, 0x11e + 2 * index, BUFFERS + 0x200 * index);
            self.store_byte(BLOCK + 0x64 + index, 1); // nothing to send
        }
        self.store_word(ENABLE, 0x101);
        self.command(0, 0);
        self.command(1, 160); // an interval of 100 ms
        self.command(2, 2 << 12); // an advertiser
        self.command(14, 0x8000);
    }

    /// Waits for a connection request and becomes the peripheral of the link.
    fn accept(&mut self) {
        self.set(1, BLOCK + 16);
        self.wait(0, |guest| {
            guest.code.extend([store_acknowledge(), load_byte(0, 1)]);
        });
        self.store_byte(BLOCK + 14, 0);
        self.store_byte(BLOCK + 16, 0);
        self.set(2, BLOCK + 0x66);
        self.set(3, BLOCK + 43);
        self.command(1, 24); // an interval of 15 ms, as the central wants it
        self.command(2, PERIPHERAL << 12);
        self.command(15, 0);
    }

    /// Waits for a packet that is not empty.
    fn receive(&mut self) {
        self.wait(5, Self::call_take);
        self.code.push(add(5, -1));
    }

    fn send(&mut self, kind: u8, payload: &[u8]) {
        let index = self.sent & 1;
        self.sent += 1;
        let data = self.add(payload);
        self.set(1, BLOCK + 0x64 + index);
        self.wait(0, |guest| {
            guest.call_take();
            guest.code.push(load_byte(0, 1));
        });
        self.store_byte(BLOCK + 26 + 2 * index, kind.into());
        self.store_byte(BLOCK + 27 + 2 * index, payload.len() as u32);
        self.store_pointer(18 + 2 * index, 0x11a + 2 * index, data);
        self.store_byte(BLOCK + 0x64 + index, 0);
    }
}

const IDLE: u16 = 0x0001;
const RETURN: u16 = 0x0080;
const TAKE_LENGTH: i32 = 15;

/// Loads the byte that `address` points to.
fn load_byte(register: u16, address: u16) -> u16 {
    0x4008 | register | address << 4
}

fn store_acknowledge() -> u16 {
    0x6080 | 6 << 4 | 7 // [r6] = r7
}

/// Jumps over this many halfwords, counted from the next instruction.
fn goto(offset: i32) -> u16 {
    let bits = offset as u16 & 0x7ff;
    0x8004 | bits >> 9 | (bits >> 5 & 0xf) << 4 | (bits & 0x1f) << 8
}

fn branch_unless_zero(register: u16, offset: i32) -> u16 {
    let bits = offset as u16 & 0xff;
    0x4080 | register | bits >> 5 << 4 | (bits & 0x1f) << 8
}

/// Adds 1 to 31, or subtracts 1.
fn add(register: u16, value: i16) -> u16 {
    if value < 0 {
        assert_eq!(value, -1);
        0x3ff8 | register
    } else {
        0x20c0 | register | (value as u16) << 8
    }
}
