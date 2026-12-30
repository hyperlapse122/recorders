//! Reports calls that reach a ROM or patch entry this program does not implement.

use core::arch::naked_asm;

const LIMIT: usize = 512;
static mut SEEN: [(u32, u32); LIMIT] = [(0, 0); LIMIT];

#[unsafe(naked)]
pub unsafe extern "C" fn fault() {
    naked_asm!(
        "mov r0, sp", "tst lr, #4", "beq 1f", "mrs r0, psp", "1:",
        "mov r1, lr", "push {{r4, lr}}", "bl {handle}", "pop {{r4, pc}}",
        handle = sym handle
    )
}

unsafe fn count(key: u32) -> u32 {
    unsafe {
        let seen = &mut *(&raw mut SEEN);
        for entry in seen {
            if entry.1 == 0 || entry.0 == key {
                *entry = (key, entry.1 + 1);
                return entry.1;
            }
        }
        1
    }
}

unsafe extern "C" fn handle(frame: *mut u32, exc_return: u32) {
    unsafe {
        let saved = frame.cast::<[u32; 8]>().read();
        let register = |index: usize| saved[index];
        let (lr, pc) = (register(5), register(6));
        let status = crate::read(0xe000_ed28);
        crate::write(0xe000_ed28, status);
        // A call into the ROM window, or through a null patch pointer.
        let null = status & 0x2_0000 != 0;
        if (null || pc < 0x0020_0000) && lr < 0x1000_0000 {
            let pc = if null { 0 } else { pc };
            let times = count(if null { lr } else { pc });
            if times <= 4 || times.is_power_of_two() {
                println!(
                    "rom: missing {:#x} from {:#x} ({:#x}, {:#x}, {:#x}, {:#x}) #{}",
                    pc, lr & !1, register(0), register(1), register(2), register(3), times
                );
            }
            *frame = 0;
            *frame.add(6) = lr & !1;
            *frame.add(7) = (register(7) & !0x0600_fc00) | (1 << 24);
            return;
        }
        println!(
            "rom: fault {:#x} frame {:p} pc {:#x} lr {:#x} status {:#x} address {:#x} r0 {:#x} r1 {:#x} r2 {:#x} r3 {:#x} r12 {:#x} task {}",
            exc_return, frame, pc, lr, status, crate::read(0xe000_ed38), register(0), register(1), register(2),
            register(3), register(4), crate::kernel::current_name()
        );
        loop {
            core::arch::asm!("wfi");
        }
    }
}

/// The application's assertion handler. It reports the failure and continues.
pub unsafe extern "C" fn assertion(file: *const u8, line: u32) -> u32 {
    unsafe {
        println!("rom: assertion {}:{}", crate::libc::text(file), line);
    }
    0
}

/// Reports an interrupt that has no handler and masks it.
pub unsafe extern "C" fn interrupt() {
    let vector: u32;
    unsafe {
        core::arch::asm!("mrs {0}, ipsr", out(reg) vector);
        let line = (vector & 0x1ff) - 16;
        crate::write(0xe000_e180 + line / 32 * 4, 1 << (line % 32));
    }
    println!("rom: unhandled interrupt {}", (vector & 0x1ff) - 16);
}
