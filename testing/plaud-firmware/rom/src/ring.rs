//! Byte ring buffers. The application owns the control block.

#[repr(C)]
pub struct Ring {
    data: *mut u8,
    /// Read and write positions, each in `0..2 * size`, so a full buffer differs from an empty one.
    head: usize,
    tail: usize,
    size: usize,
}

impl Ring {
    fn count(&self) -> usize {
        (self.tail + 2 * self.size - self.head) % (2 * self.size).max(1)
    }

    fn at(&self, position: usize) -> *mut u8 {
        unsafe { self.data.add(position % self.size) }
    }
}

pub unsafe extern "C" fn ring_init(ring: *mut Ring, data: *mut u8, size: usize) -> bool {
    unsafe { *ring = Ring { data, head: 0, tail: 0, size } };
    true
}

pub unsafe extern "C" fn ring_write(ring: *mut Ring, from: *const u8, length: usize) -> usize {
    let ring = unsafe { &mut *ring };
    let length = length.min(ring.size - ring.count());
    for index in 0..length {
        unsafe { *ring.at(ring.tail + index) = *from.add(index) };
    }
    ring.tail = (ring.tail + length) % (2 * ring.size).max(1);
    length
}

pub unsafe extern "C" fn ring_read(ring: *mut Ring, length: usize, to: *mut u8) -> usize {
    let ring = unsafe { &mut *ring };
    let length = length.min(ring.count());
    for index in 0..length {
        unsafe { *to.add(index) = *ring.at(ring.head + index) };
    }
    ring.head = (ring.head + length) % (2 * ring.size).max(1);
    length
}

pub unsafe extern "C" fn ring_count(ring: *const Ring) -> usize {
    unsafe { (*ring).count() }
}

pub unsafe extern "C" fn ring_space(ring: *const Ring) -> usize {
    unsafe { (*ring).size - (*ring).count() }
}

pub unsafe extern "C" fn ring_clear(ring: *mut Ring) {
    unsafe {
        (*ring).head = 0;
        (*ring).tail = 0;
    }
}
