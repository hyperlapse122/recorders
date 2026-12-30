//! External power and the multi-function button, which belong to the power management block.

use crate::{read, set_vector, write};

/// Bit 0 is the level of the adapter input, and bit 1 is the button.
const INPUT: u32 = 0x5ff2_0000;
/// Shared with the application: 0 is unknown, 1 is plugged, 2 is unplugged.
const STATE: u32 = 0x0020_1198;
/// Features of the block. Bit 0 allows the application to watch the adapter, and the two
/// seven-bit fields from bit 10 and bit 17 are its settling times in units of 10 ms.
const FEATURES: u32 = 0x0020_119c;
const INSERTED: u32 = 140;
const REMOVED: u32 = 141;

pub fn plugged() -> bool {
    unsafe { read(INPUT) & 1 != 0 }
}

pub fn pressed() -> bool {
    unsafe { read(INPUT) & 2 != 0 }
}

unsafe extern "C" fn detect() {
    unsafe { (STATE as *mut u8).write_volatile(if plugged() { 1 } else { 2 }) }
}

pub fn init() {
    unsafe {
        write(STATE, 0);
        write(FEATURES, 1 | 5 << 10 | 5 << 17);
        detect();
        // The application saves these handlers and calls them from its own.
        set_vector(INSERTED, detect as *const () as u32);
        set_vector(REMOVED, detect as *const () as u32);
    }
}
