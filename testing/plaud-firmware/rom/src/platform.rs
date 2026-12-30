//! Clocks, logging, always-on registers and flash services.

use crate::kernel::{lock, unlock};
use crate::libc::{Arguments, format, text};
use core::ffi::VaList;

pub const CPU_HZ: u32 = 100_000_000;

static mut SEED: u32 = 0x2545_f491;
/// The always-on domain is reached through ROM accessors, so it lives here.
static mut ALWAYS_ON: [u8; 0x1000] = [0; 0x1000];

pub fn init() {
    unsafe { SEED = 0x2545_f491 };
}

pub extern "C" fn timestamp() -> u32 {
    crate::kernel::time()
}

/// Microseconds since the start, from the tick count and the SysTick counter.
pub extern "C" fn microseconds() -> u32 {
    const RELOAD: *const u32 = 0xe000_e014 as *const u32;
    const CURRENT: *const u32 = 0xe000_e018 as *const u32;
    const CONTROL: *const u32 = 0xe000_ed04 as *const u32;
    const TICK_PENDING: u32 = 1 << 26;
    loop {
        let before = timestamp();
        let pending = unsafe { CONTROL.read_volatile() } & TICK_PENDING;
        let elapsed = unsafe { RELOAD.read_volatile() - CURRENT.read_volatile() };
        let late = unsafe { CONTROL.read_volatile() } & TICK_PENDING;
        if timestamp() == before && pending == late {
            // With interrupts masked, the tick count is one behind.
            let ticks = before.wrapping_add((pending != 0) as u32);
            return ticks.wrapping_mul(1000).wrapping_add(elapsed / (CPU_HZ / 1_000_000));
        }
    }
}

pub extern "C" fn delay_us(microseconds: u32) {
    // Three instructions per round at 100 MIPS of virtual time.
    let rounds = microseconds.saturating_mul(CPU_HZ / 1_000_000 / 2);
    if rounds > 0 {
        unsafe {
            core::arch::asm!("1: subs {0}, #1", "bne 1b", inout(reg) rounds => _);
        }
    }
}

pub extern "C" fn delay_ms(milliseconds: u32) {
    for _ in 0..milliseconds {
        delay_us(1000);
    }
}

/// A fixed-seed generator, so that runs repeat. `maximum` is inclusive.
pub extern "C" fn random(maximum: u32) -> u32 {
    unsafe {
        let mut x = SEED;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        SEED = x;
        if maximum == u32::MAX { x } else { x % (maximum + 1) }
    }
}

// Logging. The package has no message table, so records show identifiers and arguments.

const STRINGS: usize = 16;
const TOKEN: u32 = 0x7e00_0000;
static mut TEXTS: [[u8; 96]; STRINGS] = [[0; 96]; STRINGS];
static mut NEXT_TEXT: usize = 0;

unsafe fn keep(length: usize, byte: impl Fn(usize) -> u8) -> u32 {
    unsafe {
        let state = crate::kernel::lock();
        let index = NEXT_TEXT % STRINGS;
        NEXT_TEXT += 1;
        let slot = &mut (*(&raw mut TEXTS))[index];
        let length = length.min(95);
        for (i, b) in slot.iter_mut().enumerate().take(length) {
            *b = byte(i);
        }
        slot[length] = 0;
        crate::kernel::unlock(state);
        TOKEN | index as u32
    }
}

pub unsafe extern "C" fn trace_string(_info: u32, value: *const u8) -> u32 {
    unsafe {
        if value.is_null() {
            return keep(6, |i| b"(null)"[i]);
        }
        keep(crate::libc::length(value), |i| *value.add(i))
    }
}

pub unsafe extern "C" fn trace_binary(_info: u32, length: u32, value: *const u8) -> u32 {
    let length = (length as u16 as usize).min(31);
    unsafe {
        keep(length * 3, |i| {
            let nibble = |n: u8| if n < 10 { b'0' + n } else { b'a' + n - 10 };
            let byte = *value.add(i / 3);
            match i % 3 {
                0 => nibble(byte >> 4),
                1 => nibble(byte & 15),
                _ => b' ',
            }
        })
    }
}

struct Values<'a>(&'a [u32]);

impl core::fmt::Display for Values<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for value in self.0 {
            if value & 0xffff_fff0 == TOKEN {
                let slot = unsafe { (*(&raw const TEXTS))[(value & 15) as usize].as_ptr() };
                write!(f, " \"{}\"", unsafe { text(slot) })?;
            } else {
                write!(f, " {:#x}", value)?;
            }
        }
        Ok(())
    }
}

pub unsafe extern "C" fn trace(info: u32, message: u32, count: u32, args: ...) {
    let mut values = [0; 16];
    let count = (count as usize).min(values.len());
    unsafe {
        let mut args = Arguments::of(&args);
        values[..count].iter_mut().for_each(|value| *value = args.word());
    }
    println!("app {:08x} {:07x}{}", info, message, Values(&values[..count]));
}

pub unsafe extern "C" fn log_direct(_info: u32, template: *const u8, args: ...) {
    unsafe { log(template, &args) }
}

unsafe fn log(template: *const u8, args: &VaList) {
    unsafe {
        let state = crate::kernel::lock();
        "app ".bytes().for_each(crate::console::byte);
        let mut last = 0;
        format(
            &mut |byte| {
                last = byte;
                if byte != b'\r' {
                    crate::console::byte(byte)
                }
            },
            template,
            &mut Arguments::of(args),
        );
        if last != b'\n' {
            crate::console::byte(b'\n');
        }
        crate::kernel::unlock(state);
    }
}

// Always-on registers: 16-bit cells addressed by byte offset.

fn cell(offset: u32) -> *mut u8 {
    unsafe { (&raw mut ALWAYS_ON).cast::<u8>().add(offset as usize & 0xffe) }
}

/// Bit 15 of this register is the level of the adapter input.
const ADAPTER: u32 = 0xc1e;

pub extern "C" fn aon_read(offset: u32) -> u32 {
    let value = unsafe { cell(offset).cast::<u16>().read() as u32 };
    if offset == ADAPTER {
        return value & 0x6fff
            | (crate::power::plugged() as u32) << 15
            | (crate::power::pressed() as u32) << 12;
    }
    value
}

pub extern "C" fn aon_write(offset: u32, value: u32) {
    unsafe { cell(offset).cast::<u16>().write(value as u16) }
}

pub extern "C" fn aon_read_8(offset: u32) -> u32 {
    unsafe { (&raw const ALWAYS_ON).cast::<u8>().add(offset as usize & 0xfff).read() as u32 }
}

pub extern "C" fn aon_write_8(offset: u32, value: u32) {
    unsafe { (&raw mut ALWAYS_ON).cast::<u8>().add(offset as usize & 0xfff).write(value as u8) }
}

pub extern "C" fn aon_update(offset: u32, mask: u32, value: u32) {
    aon_write(offset, (aon_read(offset) & !mask) | (value & mask));
}

// Shared DMA channel ownership, one bit per channel.

static mut CHANNELS: u32 = 0;

pub extern "C" fn dma_channels() -> u32 {
    unsafe { CHANNELS }
}

pub extern "C" fn set_dma_channels(mask: u32) {
    unsafe { CHANNELS = mask & 0xffff };
}

/// The application installs the interrupt handler itself after a successful request.
pub unsafe extern "C" fn dma_request(channel: *mut u8, _handler: usize, _fast: u32) -> bool {
    unsafe {
        let free = (!CHANNELS & 0xffff).trailing_zeros();
        if free >= 16 {
            return false;
        }
        CHANNELS |= 1 << free;
        *channel = free as u8;
        true
    }
}

pub extern "C" fn dma_release(channel: u32) {
    unsafe { CHANNELS &= !(1 << (channel & 15)) };
}

type FlashCallback = unsafe extern "C" fn();
static mut FLASH_READ: Option<(*const u8, *mut u8, usize, FlashCallback)> = None;
static mut FLASH_READING: bool = false;

/// Copies from flash, then calls back. A callback that starts the next part only
/// queues it, so a long image does not deepen the stack.
pub unsafe extern "C" fn flash_read_async(
    from: *const u8, to: *mut u8, length: usize, done: FlashCallback,
) -> u32 {
    unsafe {
        let state = lock();
        FLASH_READ = Some((from, to, length, done));
        if !FLASH_READING {
            FLASH_READING = true;
            while let Some((from, to, length, done)) = (*(&raw mut FLASH_READ)).take() {
                unlock(state);
                core::ptr::copy_nonoverlapping(from, to, length);
                done();
                lock();
            }
            FLASH_READING = false;
        }
        unlock(state);
    }
    1
}

/// Flash control. The mapped array accepts writes directly, so mode changes do nothing.
pub unsafe extern "C" fn flash_control(command: u32, a: u32, b: u32, c: u32) -> u32 {
    println!("rom: flash control {:#x} ({:#x}, {:#x}, {:#x})", command, a, b, c);
    0
}

// Images. The OTA header lists an address and a size for each image identifier.

const HEADER: u32 = 0x2790;
const HEADER_SIZE: u32 = 0x1000;

unsafe fn image(bank: u32, identifier: u32) -> u32 {
    unsafe {
        let header = crate::read(crate::BOOT_BANKS + 4 * bank);
        match identifier {
            HEADER => header,
            0x2791..=0x27a0 => crate::read(header + 0x2a8 + 8 * (identifier - 0x2791)),
            _ => 0,
        }
    }
}

pub extern "C" fn image_address(identifier: u32) -> u32 {
    unsafe { image(0, identifier) }
}

pub extern "C" fn spare_image_address(identifier: u32) -> u32 {
    unsafe { image(1, identifier) }
}

pub extern "C" fn image_header_size() -> u32 {
    HEADER_SIZE
}

pub extern "C" fn active_header() -> u32 {
    image_address(HEADER)
}

/// The simulated machine always boots the first bank.
pub extern "C" fn bank_header(bank: u32) -> u32 {
    unsafe { image((bank != 1) as u32, HEADER) }
}

pub extern "C" fn flash_size() -> u32 {
    0x100_0000
}

pub extern "C" fn has_two_banks() -> bool {
    true
}

// Flash. Success is 0x1b in this driver.

const FLASH_OK: u32 = 0x1b;

pub unsafe extern "C" fn flash_read(address: u32, to: *mut u8, length: usize) -> u32 {
    unsafe { to.copy_from(address as *const u8, length) };
    FLASH_OK
}

/// Programming only clears bits.
pub unsafe extern "C" fn flash_write(address: u32, from: *const u8, length: usize) -> u32 {
    unsafe {
        for index in 0..length {
            let cell = (address as *mut u8).add(index);
            *cell &= *from.add(index);
        }
    }
    FLASH_OK
}

/// Mode 1 erases a 4 KiB sector and mode 2 a 64 KiB block.
pub unsafe extern "C" fn flash_erase(address: u32, mode: u32) -> u32 {
    let size = if mode & 0xff == 1 { 0x1000 } else { 0x1_0000 };
    unsafe { ((address & !(size - 1)) as *mut u8).write_bytes(0xff, size as usize) };
    FLASH_OK
}

/// The array has no busy time, so the status register always reads 0.
pub unsafe extern "C" fn flash_status(_chip: u32, value: *mut u8) -> u32 {
    unsafe { value.write(0) };
    FLASH_OK
}

pub extern "C" fn flash_done() -> u32 {
    FLASH_OK
}

// Interrupt routing.

#[repr(C)]
pub struct Interrupt {
    line: u8,
    priority: u32,
    enabled: u8,
}

pub unsafe extern "C" fn interrupt_configure(settings: *const Interrupt) {
    unsafe {
        let line = (*settings).line as u32;
        if (*settings).enabled == 0 {
            crate::write(0xe000_e180 + line / 32 * 4, 1 << (line % 32));
            return;
        }
        ((0xe000_e400 + line) as *mut u8).write_volatile(((*settings).priority << 5) as u8);
        crate::write(0xe000_e100 + line / 32 * 4, 1 << (line % 32));
    }
}

/// Shared lines carry several sources, and the ROM splits them in software. The board gives each
/// source the line that matches its own vector instead, from this one up.
const FIRST_OWN_LINE: u32 = 92;
const LAST_OWN_LINE: u32 = 203;

pub fn enable_own_lines() {
    for line in FIRST_OWN_LINE..=LAST_OWN_LINE {
        unsafe {
            ((0xe000_e400 + line) as *mut u8).write_volatile(5 << 5);
            crate::write(0xe000_e100 + line / 32 * 4, 1 << (line % 32));
        }
    }
}

pub extern "C" fn vector_disable(vector: u32) {
    let line = vector - 16;
    unsafe { crate::write(0xe000_e180 + line / 32 * 4, 1 << (line % 32)) }
}

pub extern "C" fn vector_clear(vector: u32) {
    let line = vector - 16;
    unsafe { crate::write(0xe000_e280 + line / 32 * 4, 1 << (line % 32)) }
}

pub extern "C" fn vector_enable(vector: u32) {
    let line = vector - 16;
    unsafe { crate::write(0xe000_e100 + line / 32 * 4, 1 << (line % 32)) }
}

/// The interrupt line for a pad of ports A, B and C.
pub extern "C" fn pad_line(pad: u32) -> u32 {
    let vector = match pad & 0xff {
        0 => 25,
        1 => 26,
        2..=7 => 64,
        9 => 62,
        16 => 63,
        8..=15 => 65,
        17..=23 => 66,
        24..=31 => 67,
        port_b @ 32..=63 => 68 + (port_b - 32) / 8,
        port_c => 88 + (port_c - 64) / 8,
    };
    vector - 16
}

pub extern "C" fn pad_vector(pad: u32) -> u32 {
    match pad & 0xff {
        0 => 25,
        1 => 26,
        pad => 140 + pad,
    }
}

/// 1 before the scheduler starts and 2 while it runs.
pub extern "C" fn scheduler_state() -> u32 {
    if crate::kernel::started() { 2 } else { 1 }
}

pub unsafe extern "C" fn trace_address(_info: u32, value: *const u8) -> u32 {
    unsafe {
        keep(17, |i| {
            let byte = *value.add(5 - i / 3);
            let nibble = |n: u8| if n < 10 { b'0' + n } else { b'a' + n - 10 };
            match i % 3 {
                0 => nibble(byte >> 4),
                1 => nibble(byte & 15),
                _ => b':',
            }
        })
    }
}

pub extern "C" fn accept() -> bool {
    true
}

pub extern "C" fn ignore() -> u32 {
    0
}
