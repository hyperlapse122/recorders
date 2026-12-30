//! Arithmetic helpers. Doubles travel in core registers.

use core::arch::naked_asm;

pub extern "C" fn dadd(a: f64, b: f64) -> f64 { a + b }
pub extern "C" fn dsub(a: f64, b: f64) -> f64 { a - b }
pub extern "C" fn drsb(a: f64, b: f64) -> f64 { b - a }
pub extern "C" fn dmul(a: f64, b: f64) -> f64 { a * b }
pub extern "C" fn ddiv(a: f64, b: f64) -> f64 { a / b }
pub extern "C" fn dfix(a: f64) -> i32 { a as i32 }
pub extern "C" fn dfixu(a: f64) -> u32 { a as u32 }
pub extern "C" fn dflt(a: i32) -> f64 { a as f64 }
pub extern "C" fn dfltu(a: u32) -> f64 { a as f64 }
pub extern "C" fn f2d(a: u32) -> f64 { f32::from_bits(a) as f64 }

/// 0, 1 or 2 when `a` is less than, equal to or greater than `b`. Unordered compares greater.
extern "C" fn order(a: f64, b: f64) -> u32 {
    if a < b { 0 } else if a == b { 1 } else { 2 }
}

/// Sets Z and C like an unsigned comparison and preserves the argument registers.
#[unsafe(naked)]
pub unsafe extern "C" fn cdcmple() {
    naked_asm!(
        "push {{r0-r3, r4, lr}}", "bl {order}", "cmp r0, #1", "pop {{r0-r3, r4, pc}}",
        order = sym order
    )
}

#[unsafe(naked)]
pub unsafe extern "C" fn cdrcmple() {
    naked_asm!(
        "push {{r0-r3, r4, lr}}",
        "mov r4, r0", "mov r0, r2", "mov r2, r4", "mov r4, r1", "mov r1, r3", "mov r3, r4",
        "bl {order}", "cmp r0, #1", "pop {{r0-r3, r4, pc}}",
        order = sym order
    )
}

unsafe extern "C" {
    pub fn __aeabi_uldivmod();
    pub fn __aeabi_llsl();
}

pub fn fabs(a: f64) -> f64 {
    f64::from_bits(a.to_bits() & !(1 << 63))
}

pub extern "C" fn floor(a: f64) -> f64 {
    if fabs(a) >= 4_503_599_627_370_496.0 || a != a {
        return a;
    }
    let whole = a as i64 as f64;
    if whole > a { whole - 1.0 } else { whole }
}

/// `round` from the math library. It passes doubles in FPU registers, unlike the helpers above.
#[unsafe(naked)]
pub unsafe extern "C" fn round_away() {
    extern "C" fn nearest(a: f64) -> f64 {
        let below = floor(fabs(a));
        let whole = if fabs(a) - below >= 0.5 { below + 1.0 } else { below };
        if a < 0.0 { -whole } else { whole }
    }
    core::arch::naked_asm!(
        ".fpu fpv4-sp-d16", "push {{r4, lr}}", "vmov r0, r1, s0, s1", "bl {nearest}",
        "vmov s0, s1, r0, r1", "pop {{r4, pc}}",
        nearest = sym nearest
    )
}

/// Rounds a non-negative value to the nearest integer, ties to even.
pub fn round(a: f64) -> f64 {
    let whole = floor(a);
    let rest = a - whole;
    if rest > 0.5 || (rest == 0.5 && (whole as u64) & 1 == 1) { whole + 1.0 } else { whole }
}

pub fn power_of_ten(exponent: i32) -> f64 {
    let magnitude = (0..exponent.unsigned_abs()).fold(1.0, |value, _| value * 10.0);
    if exponent < 0 { 1.0 / magnitude } else { magnitude }
}

/// The decimal exponent of a positive finite value.
pub fn decimal_exponent(a: f64) -> i32 {
    if a == 0.0 {
        return 0;
    }
    let (mut value, mut exponent) = (a, 0);
    while value >= 10.0 {
        value /= 10.0;
        exponent += 1;
    }
    while value < 1.0 {
        value *= 10.0;
        exponent -= 1;
    }
    exponent
}
