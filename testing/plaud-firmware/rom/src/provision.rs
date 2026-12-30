//! Prepares the state that a factory stores in a new recorder.
//!
//! The host sends the serial number and the binding state. A task then passes
//! them to the application's own setters, which validate and store them. The
//! host supplies the addresses of the setters, because they differ per release.
//! Nothing here touches the account keys or the signature check of a session.

use core::cell::UnsafeCell;

const SERIAL: usize = 16;
const STACK: u32 = 4096;
const PRIORITY: u32 = 2;

struct Request(UnsafeCell<[u8; 8 + 1 + SERIAL + 1]>);
unsafe impl Sync for Request {}
static REQUEST: Request = Request(UnsafeCell::new([0; 8 + 1 + SERIAL + 1]));

/// The body is the address of the serial setter, the address of the binding
/// setter, the binding state, and the serial number.
pub unsafe fn request(body: &[u8]) -> bool {
    if body.len() != 8 + 1 + SERIAL {
        return false;
    }
    unsafe {
        let request = &mut *REQUEST.0.get();
        request[..body.len()].copy_from_slice(body);
        request[body.len()] = 0;
        crate::kernel::task_create(
            core::ptr::null_mut(), c"provision".as_ptr().cast(), run as *const () as usize, 0, STACK, PRIORITY,
        )
    }
}

unsafe extern "C" fn run(_: u32) {
    unsafe {
        let request = &*REQUEST.0.get();
        let word = |at: usize| u32::from_le_bytes([request[at], request[at + 1], request[at + 2], request[at + 3]]);
        let set_serial: unsafe extern "C" fn(*const u8) -> u32 = core::mem::transmute(word(0) as usize);
        let set_bound: unsafe extern "C" fn(u32) -> u32 = core::mem::transmute(word(4) as usize);
        let serial = set_serial(request[9..].as_ptr());
        let bound = set_bound(request[8] as u32);
        println!("rom: provisioned: serial {}, binding {}", serial, bound);
        if serial != 0 && bound != 0 {
            crate::ble::provisioned();
        }
        crate::kernel::task_delete(core::ptr::null_mut());
    }
}
