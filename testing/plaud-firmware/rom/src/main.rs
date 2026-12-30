//! Replacement for the RTL8773D mask ROM, which the OTA package does not contain.
//!
//! The application calls ROM services at fixed addresses. At reset this program
//! fills the ROM window with trap instructions, then writes a branch to each
//! service implemented here. A call to any other address is logged and returns 0.
#![no_std]
#![no_main]

#[macro_use]
mod console;
mod aes;
mod ble;
mod kernel;
mod libc;
mod math;
mod platform;
mod power;
mod provision;
mod ring;
mod slots;
mod trap;

use core::arch::naked_asm;

const WINDOW: u32 = 0x0012_0000;
/// `udf #0x5a` in both halves.
const TRAP: u32 = 0xde5a_de5a;
/// The application switches to this vector table after it registers its handlers.
const RAM_VECTORS: u32 = 0x0020_0000;
/// The core clock in hertz, which delay loops read.
const CPU_CLOCK: u32 = 0x0020_07e8;
const VECTOR_COUNT: u32 = 0x370 / 4 - 1;
const ROM_RAM: u32 = 0x0020_0370;
const ROM_RAM_END: u32 = 0x0021_0000;
/// The host stores the application vector table address here before reset.
const BOOT_VECTORS: u32 = 0x007f_fff0;
/// The OTA headers of the active and the spare bank.
pub const BOOT_BANKS: u32 = 0x007f_fff4;

#[repr(C)]
struct Vectors {
    stack: u32,
    handlers: [unsafe extern "C" fn(); 15],
}

#[unsafe(link_section = ".vectors")]
#[unsafe(no_mangle)]
static VECTORS: Vectors = Vectors {
    stack: 0x0021_0000,
    handlers: [
        reset, trap::fault, trap::fault, trap::fault, trap::fault, trap::fault, trap::fault,
        trap::fault, trap::fault, trap::fault, trap::fault, trap::fault, trap::fault,
        kernel::pend_sv, kernel::sys_tick,
    ],
};

#[unsafe(no_mangle)]
#[unsafe(naked)]
unsafe extern "C" fn reset() {
    naked_asm!("cpsid i", "bl {start}", "b .", start = sym start)
}

pub unsafe fn write(address: u32, value: u32) {
    unsafe { (address as *mut u32).write_volatile(value) }
}

pub unsafe fn read(address: u32) -> u32 {
    unsafe { (address as *const u32).read_volatile() }
}

fn branch(from: u32, to: u32) -> u32 {
    let offset = (to & !1).wrapping_sub(from + 4);
    let sign = (offset >> 24) & 1;
    let j1 = ((offset >> 23) & 1) ^ sign ^ 1;
    let j2 = ((offset >> 22) & 1) ^ sign ^ 1;
    let high = 0xf000 | (sign << 10) | ((offset >> 12) & 0x3ff);
    let low = 0x9000 | (j1 << 13) | (j2 << 11) | ((offset >> 1) & 0x7ff);
    high | (low << 16)
}

pub unsafe extern "C" fn set_vector(index: u32, handler: u32) -> u32 {
    if (16..=VECTOR_COUNT).contains(&index) {
        unsafe { write(RAM_VECTORS + 4 * index, handler) };
        return 1;
    }
    0
}

unsafe extern "C" {
    static state_start: u32;
    static state_end: u32;
}

unsafe extern "C" fn start() -> ! {
    unsafe {
        // No static relies on its initializer: each module sets its state in `init`.
        for address in ((&raw const state_start as u32)..(&raw const state_end as u32)).step_by(4) {
            write(address, 0);
        }
        for address in (ROM_RAM..ROM_RAM_END - 0x400).step_by(4) {
            write(address, 0);
        }
        for address in (0..WINDOW).step_by(4) {
            write(address, TRAP);
        }
        for slot in slots::ROM {
            let target = branch(slot.0, slot.1 as u32);
            (slot.0 as *mut u16).write_volatile(target as u16);
            ((slot.0 + 2) as *mut u16).write_volatile((target >> 16) as u16);
        }
        for slot in slots::RAM {
            write(slot.0, slot.1 as u32);
        }
        // Full access to the FPU, and separate usage and bus faults.
        write(0xe000_ed88, read(0xe000_ed88) | (0xf << 20));
        write(0xe000_ed24, read(0xe000_ed24) | (7 << 16));
        for index in 0..VECTOR_COUNT {
            let handler = VECTORS.handlers.get(index as usize).copied().unwrap_or(trap::interrupt);
            write(RAM_VECTORS + 4 * (index + 1), handler as *const () as u32);
        }
        write(CPU_CLOCK, 100_000_000);
        console::init();
        assert!(aes::self_test());
        ble::init();
        kernel::init();
        platform::init();
        power::init();
        platform::enable_own_lines();
        let vectors = read(BOOT_VECTORS);
        write(RAM_VECTORS, read(vectors));
        write(0xe000_ed08, RAM_VECTORS);
        println!("rom: starting application {:#010x}", read(vectors + 4));
        core::arch::asm!(
            "msr msp, {stack}", "bx {entry}",
            stack = in(reg) read(vectors), entry = in(reg) read(vectors + 4),
            options(noreturn)
        )
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    println!("rom: panic {}", info);
    loop {}
}
