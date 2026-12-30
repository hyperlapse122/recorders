//! The C library entry points that the application reaches through the ROM.

use crate::math::{decimal_exponent, fabs, power_of_ten, round};
use core::ffi::VaList;

pub unsafe fn length(text: *const u8) -> usize {
    let mut n = 0;
    unsafe {
        while *text.add(n) != 0 {
            n += 1;
        }
    }
    n
}

pub unsafe fn text(text: *const u8) -> &'static str {
    if text.is_null() {
        return "(null)";
    }
    unsafe {
        let bytes = core::slice::from_raw_parts(text, length(text).min(200));
        core::str::from_utf8(bytes).unwrap_or("(binary)")
    }
}

pub unsafe extern "C" fn strlen(text: *const u8) -> usize {
    unsafe { length(text) }
}

pub unsafe extern "C" fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    unsafe {
        for i in 0..n {
            let (x, y) = (*a.add(i), *b.add(i));
            if x != y {
                return x as i32 - y as i32;
            }
        }
    }
    0
}

pub unsafe extern "C" fn memcpy(to: *mut u8, from: *const u8, n: usize) -> *mut u8 {
    unsafe { to.copy_from_nonoverlapping(from, n) };
    to
}

pub unsafe extern "C" fn memmove(to: *mut u8, from: *const u8, n: usize) -> *mut u8 {
    unsafe { to.copy_from(from, n) };
    to
}

pub unsafe extern "C" fn aeabi_memset(to: *mut u8, n: usize, value: u32) {
    unsafe { to.write_bytes(value as u8, n) };
}

pub unsafe extern "C" fn aeabi_memclr(to: *mut u8, n: usize) {
    unsafe { to.write_bytes(0, n) };
}

pub unsafe extern "C" fn strcmp(a: *const u8, b: *const u8) -> i32 {
    unsafe { strncmp(a, b, usize::MAX) }
}

pub unsafe extern "C" fn strncmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    unsafe {
        for i in 0..n {
            let (x, y) = (*a.add(i), *b.add(i));
            if x != y || x == 0 {
                return x as i32 - y as i32;
            }
        }
    }
    0
}

pub unsafe extern "C" fn strcpy(to: *mut u8, from: *const u8) -> *mut u8 {
    unsafe { memcpy(to, from, length(from) + 1) }
}

pub unsafe extern "C" fn strncpy(to: *mut u8, from: *const u8, n: usize) -> *mut u8 {
    unsafe {
        let used = length(from).min(n);
        memcpy(to, from, used);
        to.add(used).write_bytes(0, n - used);
    }
    to
}

pub unsafe extern "C" fn setlocale(_category: i32, _name: *const u8) -> *const u8 {
    c"C".as_ptr().cast()
}

/// Per-task error numbers are not modelled. One variable serves every task.
pub extern "C" fn errno() -> *mut i32 {
    static mut ERRNO: i32 = 0;
    &raw mut ERRNO
}

const fn classes() -> [u8; 257] {
    const SPACE: u8 = 1;
    const PUNCTUATION: u8 = 2;
    const BLANK: u8 = 4;
    const LOWER: u8 = 8;
    const UPPER: u8 = 16;
    const DIGIT: u8 = 32;
    const CONTROL: u8 = 64;
    const HEX: u8 = 128;
    let mut table = [0; 257];
    let mut c = 0;
    while c < 128 {
        let b = c as u8;
        table[c + 1] = match b {
            9..=13 => CONTROL | SPACE,
            b' ' => SPACE | BLANK,
            b'0'..=b'9' => DIGIT,
            b'a'..=b'f' => LOWER | HEX,
            b'g'..=b'z' => LOWER,
            b'A'..=b'F' => UPPER | HEX,
            b'G'..=b'Z' => UPPER,
            0..=31 | 127 => CONTROL,
            _ => PUNCTUATION,
        };
        c += 1;
    }
    table
}

static CLASSES: [u8; 257] = classes();

pub extern "C" fn isdigit(character: i32) -> i32 {
    (b'0' as i32..=b'9' as i32).contains(&character) as i32
}

/// The C library's extended floating-point number: a biased exponent and a 64-bit
/// significand with an explicit leading bit, most significant word first.
#[repr(C)]
pub struct Extended {
    exponent: u32,
    high: u32,
    low: u32,
}

/// Ten to the power that `sscanf` scales the digits of a real number by.
pub unsafe extern "C" fn scale_of_ten(result: *mut Extended, power: u32) {
    let mut significand = 1u64 << 63;
    let mut exponent = 0x3fff;
    for _ in 0..power {
        let product = significand as u128 * 10;
        let excess = u128::BITS - u64::BITS - product.leading_zeros();
        let rounded = product + (1 << (excess - 1));
        significand = (rounded >> excess) as u64;
        exponent += excess;
    }
    unsafe {
        result.write(Extended {
            exponent,
            high: (significand >> 32) as u32,
            low: significand as u32,
        });
    }
}

pub extern "C" fn ctype_table() -> *const *const u8 {
    struct Pointer(#[expect(dead_code, reason = "the application reads it")] *const u8);
    unsafe impl Sync for Pointer {}
    static TABLE: Pointer = Pointer(unsafe { (&raw const CLASSES).cast::<u8>().add(1) });
    (&raw const TABLE).cast()
}

/// The words of a C variable argument list under the base AAPCS.
pub struct Arguments(*const u32);

impl Arguments {
    pub unsafe fn of(list: &VaList) -> Self {
        Self(unsafe { core::mem::transmute_copy(list) })
    }

    pub unsafe fn word(&mut self) -> u32 {
        unsafe {
            let value = *self.0;
            self.0 = self.0.add(1);
            value
        }
    }

    unsafe fn long(&mut self) -> u64 {
        unsafe {
            self.0 = ((self.0 as usize + 7) & !7) as *const u32;
            self.word() as u64 | (self.word() as u64) << 32
        }
    }
}

struct Field {
    left: bool,
    plus: bool,
    space: bool,
    alternate: bool,
    zero: bool,
    width: usize,
    precision: Option<usize>,
}

struct Buffer {
    bytes: [u8; 72],
    used: usize,
}

impl Buffer {
    fn push(&mut self, byte: u8) {
        if self.used < self.bytes.len() {
            self.bytes[self.used] = byte;
            self.used += 1;
        }
    }

    fn digits(&mut self, mut value: u64, base: u64, upper: bool, minimum: usize) {
        let mut reversed = [0; 32];
        let mut n = 0;
        while value != 0 || n < minimum.min(32) {
            let digit = (value % base) as u8;
            reversed[n] = match digit {
                0..=9 => b'0' + digit,
                _ if upper => b'A' + digit - 10,
                _ => b'a' + digit - 10,
            };
            value /= base;
            n += 1;
        }
        reversed[..n].iter().rev().for_each(|&digit| self.push(digit));
    }

    /// Digits past the range of 64 bits are zeros.
    fn fixed(&mut self, value: f64, precision: usize) {
        let mut exact = precision;
        while exact > 0 && value * power_of_ten(exact as i32) >= 1.8e19 {
            exact -= 1;
        }
        let scale = power_of_ten(exact as i32) as u64;
        let scaled = round(value * scale as f64) as u64;
        self.digits(scaled / scale, 10, false, 1);
        if precision > 0 {
            self.push(b'.');
            self.digits(scaled % scale, 10, false, exact);
            (exact..precision).for_each(|_| self.push(b'0'));
        }
    }

    fn trim_zeros(&mut self) {
        if self.bytes[..self.used].contains(&b'.') {
            while self.bytes[self.used - 1] == b'0' {
                self.used -= 1;
            }
            if self.bytes[self.used - 1] == b'.' {
                self.used -= 1;
            }
        }
    }

    fn exponential(&mut self, value: f64, precision: usize, trim: bool) {
        let mut exponent = decimal_exponent(value);
        let mut mantissa = value / power_of_ten(exponent);
        if round(mantissa * power_of_ten(precision as i32)) >= power_of_ten(precision as i32 + 1) {
            mantissa /= 10.0;
            exponent += 1;
        }
        self.fixed(mantissa, precision);
        if trim {
            self.trim_zeros();
        }
        self.push(b'e');
        self.push(if exponent < 0 { b'-' } else { b'+' });
        self.digits(exponent.unsigned_abs() as u64, 10, false, 2);
    }

    fn real(&mut self, value: f64, kind: u8, precision: usize) {
        if value.is_nan() || value.is_infinite() {
            let word = if value.is_nan() { b"nan" } else { b"inf" };
            word.iter().for_each(|&b| self.push(b));
            return;
        }
        match kind {
            b'f' => self.fixed(value, precision.min(17)),
            b'e' => self.exponential(value, precision.min(17), false),
            _ => {
                let precision = precision.clamp(1, 17);
                let exponent = decimal_exponent(value);
                if exponent < -4 || exponent >= precision as i32 {
                    self.exponential(value, precision - 1, true);
                    return;
                }
                self.fixed(value, (precision as i32 - 1 - exponent) as usize);
                self.trim_zeros();
            }
        }
    }
}

fn pad(sink: &mut dyn FnMut(u8), byte: u8, count: usize) {
    (0..count).for_each(|_| sink(byte));
}

fn emit(sink: &mut dyn FnMut(u8), field: &Field, prefix: &[u8], body: &[u8], zero: bool) {
    let space = field.width.saturating_sub(prefix.len() + body.len());
    if !field.left && !zero {
        pad(sink, b' ', space);
    }
    prefix.iter().for_each(|&b| sink(b));
    if !field.left && zero {
        pad(sink, b'0', space);
    }
    body.iter().for_each(|&b| sink(b));
    if field.left {
        pad(sink, b' ', space);
    }
}

pub unsafe fn format(sink: &mut dyn FnMut(u8), format: *const u8, args: &mut Arguments) {
    unsafe {
        let mut at = format;
        let mut next = || {
            let byte = *at;
            if byte != 0 {
                at = at.add(1);
            }
            byte
        };
        loop {
            let byte = next();
            if byte == 0 {
                return;
            }
            if byte != b'%' {
                sink(byte);
                continue;
            }
            let mut field = Field {
                left: false, plus: false, space: false, alternate: false, zero: false, width: 0,
                precision: None,
            };
            let mut c = next();
            loop {
                match c {
                    b'-' => field.left = true,
                    b'+' => field.plus = true,
                    b' ' => field.space = true,
                    b'#' => field.alternate = true,
                    b'0' => field.zero = true,
                    _ => break,
                }
                c = next();
            }
            if c == b'*' {
                let width = args.word() as i32;
                field.left |= width < 0;
                field.width = width.unsigned_abs() as usize;
                c = next();
            }
            while c.is_ascii_digit() {
                field.width = field.width * 10 + (c - b'0') as usize;
                c = next();
            }
            if c == b'.' {
                c = next();
                let mut precision = 0;
                let mut given = true;
                if c == b'*' {
                    let value = args.word() as i32;
                    given = value >= 0;
                    precision = value.max(0) as usize;
                    c = next();
                }
                while c.is_ascii_digit() {
                    precision = precision * 10 + (c - b'0') as usize;
                    c = next();
                }
                field.precision = given.then_some(precision);
            }
            let (mut longs, mut shorts) = (0, 0);
            loop {
                match c {
                    b'l' => longs += 1,
                    b'h' => shorts += 1,
                    b'j' | b'L' => longs = 2,
                    b'z' | b't' => {}
                    _ => break,
                }
                c = next();
            }
            let mut body = Buffer { bytes: [0; 72], used: 0 };
            let signed = |negative: bool| -> &[u8] {
                if negative { b"-" } else if field.plus { b"+" } else if field.space { b" " } else { b"" }
            };
            match c {
                0 => return,
                b'd' | b'i' | b'u' | b'x' | b'X' | b'o' => {
                    let raw = if longs >= 2 { args.long() } else { args.word() as u64 };
                    let decimal = matches!(c, b'd' | b'i');
                    let value = match (longs >= 2, shorts, decimal) {
                        (true, ..) => raw as i64,
                        (_, 0, true) => raw as i32 as i64,
                        (_, 1, true) => raw as i16 as i64,
                        (_, _, true) => raw as i8 as i64,
                        (_, 0, false) => raw as i64,
                        (_, 1, false) => raw as u16 as i64,
                        (_, _, false) => raw as u8 as i64,
                    };
                    let base = match c { b'x' | b'X' => 16, b'o' => 8, _ => 10 };
                    let magnitude = if decimal { value.unsigned_abs() } else { value as u64 };
                    body.digits(magnitude, base, c == b'X', field.precision.unwrap_or(1));
                    let prefix: &[u8] = match c {
                        _ if decimal => signed(value < 0),
                        b'x' if field.alternate && value != 0 => b"0x",
                        b'X' if field.alternate && value != 0 => b"0X",
                        b'o' if field.alternate && value != 0 => b"0",
                        _ => b"",
                    };
                    let zero = field.zero && field.precision.is_none();
                    emit(sink, &field, prefix, &body.bytes[..body.used], zero);
                }
                b'p' => {
                    body.digits(args.word() as u64, 16, false, 8);
                    emit(sink, &field, b"", &body.bytes[..body.used], false);
                }
                b'c' => emit(sink, &field, b"", &[args.word() as u8], false),
                b's' => {
                    let mut value = args.word() as *const u8;
                    if value.is_null() {
                        value = c"(null)".as_ptr().cast();
                    }
                    let limit = field.precision.unwrap_or(usize::MAX);
                    let mut n = 0;
                    while n < limit && *value.add(n) != 0 {
                        n += 1;
                    }
                    emit(sink, &field, b"", core::slice::from_raw_parts(value, n), false);
                }
                b'f' | b'F' | b'e' | b'E' | b'g' | b'G' => {
                    let value = f64::from_bits(args.long());
                    let precision = field.precision.unwrap_or(6);
                    body.real(fabs(value), c.to_ascii_lowercase(), precision);
                    let prefix = signed(value.is_sign_negative());
                    emit(sink, &field, prefix, &body.bytes[..body.used], field.zero);
                }
                _ => sink(c),
            }
        }
    }
}

unsafe fn print(to: *mut u8, size: usize, template: *const u8, args: &mut Arguments) -> i32 {
    unsafe {
        let mut total = 0;
        format(
            &mut |byte| {
                if total + 1 < size {
                    *to.add(total) = byte;
                }
                total += 1;
            },
            template,
            args,
        );
        if size > 0 {
            *to.add(total.min(size - 1)) = 0;
        }
        total as i32
    }
}

pub unsafe extern "C" fn vsnprintf(to: *mut u8, size: usize, template: *const u8, args: *const u32) -> i32 {
    unsafe { print(to, size, template, &mut Arguments(args)) }
}

pub unsafe extern "C" fn sprintf(to: *mut u8, template: *const u8, args: ...) -> i32 {
    unsafe { print(to, usize::MAX, template, &mut Arguments::of(&args)) }
}

pub unsafe extern "C" fn snprintf(to: *mut u8, size: usize, template: *const u8, args: ...) -> i32 {
    unsafe { print(to, size, template, &mut Arguments::of(&args)) }
}

type Print = unsafe extern "C" fn(byte: u32, stream: *mut Stream);

/// The part of a string stream that the C library's print functions share.
#[repr(C)]
pub struct Stream {
    at: *mut u8,
    end: *mut u8,
}

pub unsafe extern "C" fn print_to(
    template: *const u8,
    stream: *mut Stream,
    args: *const u32,
    print: Print,
) -> i32 {
    unsafe {
        let mut total = 0;
        format(
            &mut |byte| {
                print(byte as u32, stream);
                total += 1;
            },
            template,
            &mut Arguments(args),
        );
        total
    }
}

pub unsafe extern "C" fn put(byte: u32, stream: *mut Stream) {
    unsafe {
        *(*stream).at = byte as u8;
        (*stream).at = (*stream).at.add(1);
    }
}

pub unsafe extern "C" fn put_bounded(byte: u32, stream: *mut Stream) {
    unsafe {
        if (*stream).at < (*stream).end {
            put(byte, stream);
        }
    }
}

#[repr(C)]
struct Numeric {
    decimal_point: u32,
    text: [u8; 4],
}

#[repr(C)]
pub struct Locale([*const Numeric; 5]);

unsafe impl Sync for Locale {}

static NUMERIC: Numeric = Numeric { decimal_point: 4, text: *b".\0\0\0" };
static LOCALE: Locale = Locale([&NUMERIC; 5]);

pub extern "C" fn locale() -> &'static Locale {
    &LOCALE
}
