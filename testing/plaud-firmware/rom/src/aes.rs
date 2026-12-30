//! AES-128 with FIPS-197 byte order.

const fn times2(x: u8) -> u8 {
    (x << 1) ^ (((x >> 7) & 1) * 0x1b)
}

/// The substitution box, from inverses in GF(2^8) walked by powers of 3.
const SBOX: [u8; 256] = {
    let mut table = [0u8; 256];
    let (mut p, mut q) = (1u8, 1u8);
    loop {
        p ^= times2(p);
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 {
            q ^= 0x09;
        }
        table[p as usize] = q
            ^ q.rotate_left(1)
            ^ q.rotate_left(2)
            ^ q.rotate_left(3)
            ^ q.rotate_left(4)
            ^ 0x63;
        if p == 1 {
            break;
        }
    }
    table[0] = 0x63;
    table
};

fn substitute(x: u8) -> u8 {
    SBOX[x as usize]
}

fn encrypt(mut block: [u8; 16], mut key: [u8; 16]) -> [u8; 16] {
    let mut constant = 1;
    let add = |block: &mut [u8; 16], key: &[u8; 16]| (0..16).for_each(|i| block[i] ^= key[i]);
    add(&mut block, &key);
    for round in 1..=10 {
        let mut next = [0; 16];
        for i in 0..16 {
            next[i] = substitute(block[(i + 4 * (i % 4)) % 16]);
        }
        if round < 10 {
            for column in next.as_chunks_mut::<4>().0 {
                let all = column.iter().fold(0, |sum, x| sum ^ x);
                let c = *column;
                for i in 0..4 {
                    column[i] = c[i] ^ all ^ times2(c[i] ^ c[(i + 1) % 4]);
                }
            }
        }
        for i in 0..4 {
            key[i] ^= substitute(key[12 + (i + 1) % 4]);
        }
        key[0] ^= constant;
        constant = times2(constant);
        for i in 4..16 {
            key[i] ^= key[i - 4];
        }
        add(&mut next, &key);
        block = next;
    }
    block
}

pub unsafe extern "C" fn aes128_encrypt(
    input: *const [u8; 16],
    key: *const [u8; 16],
    output: *mut [u8; 16],
) -> bool {
    unsafe { *output = encrypt(*input, *key) };
    true
}

/// Copies `length` bytes in reverse order.
pub unsafe extern "C" fn copy_backwards(from: *const u8, to: *mut u8, length: u32) {
    for index in 0..length as usize {
        unsafe { *to.add(index) = *from.add(length as usize - 1 - index) };
    }
}

/// The FIPS-197 appendix C.1 vector. The ROM checks it once at reset.
pub fn self_test() -> bool {
    let block = core::array::from_fn(|i| (i * 0x11) as u8);
    let key = core::array::from_fn(|i| i as u8);
    encrypt(block, key)
        == [
            0x69, 0xc4, 0xe0, 0xd8, 0x6a, 0x7b, 0x04, 0x30, 0xd8, 0xcd, 0xb7, 0x80, 0x70, 0xb4,
            0xc5, 0x5a,
        ]
}
