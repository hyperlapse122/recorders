//! Diagnostic output through the PL011 at `UART`.

use core::fmt::{self, Write};

const UART: u32 = 0x5ff0_0000;

pub struct Console;

pub fn init() {
    unsafe {
        // Eight-bit words, then enable the port and its transmitter and receiver.
        crate::write(UART + 0x2c, 3 << 5);
        crate::write(UART + 0x30, 0x301);
    }
}

pub fn byte(value: u8) {
    unsafe { crate::write(UART, value as u32) }
}

impl Write for Console {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        text.bytes().for_each(byte);
        Ok(())
    }
}

macro_rules! println {
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let state = $crate::kernel::lock();
        let _ = write!($crate::console::Console, $($arg)*);
        $crate::console::byte(b'\n');
        $crate::kernel::unlock(state);
    }};
}
