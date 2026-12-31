//! A priority-preemptive kernel with the task, queue, semaphore, timer and heap
//! calls that the application expects from the ROM's RTOS layer.

use core::arch::{asm, naked_asm};
use core::ptr::null_mut;

const TASKS: usize = 48;
const TIMERS: usize = 128;
/// The application looks a timer up by its index in this array.
const TIMER_COUNT: u32 = 0x0020_13fb;
const TIMER_ARRAY: u32 = 0x0020_222c;
const HEAP: u32 = 0x0021_0000;
const HEAP_END: u32 = 0x0030_0000;
const FOREVER: u64 = u64::MAX;
const TIMER_PRIORITY: u32 = 9;

#[derive(Clone, Copy, PartialEq)]
enum State {
    Free,
    Ready,
    Blocked,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Task {
    stack: *mut u32,
    priority: u32,
    base_priority: u32,
    state: State,
    woken: bool,
    wait: usize,
    deadline: u64,
    last_run: u64,
    memory: *mut u8,
    name: [u8; 16],
    signal: u32,
    notifications: u32,
}

const FREE: Task = Task {
    stack: null_mut(), priority: 0, base_priority: 0, state: State::Free, woken: false,
    wait: 0, deadline: 0, last_run: 0, memory: null_mut(), name: [0; 16], signal: 0,
    notifications: 0,
};

/// The application computes a timer's address with a stride of 48 bytes.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub struct Timer {
    used: bool,
    running: bool,
    reload: bool,
    id: u32,
    period: u32,
    deadline: u64,
    callback: usize,
    name: *const u8,
    padding: [u32; 4],
}

const NO_TIMER: Timer = Timer {
    used: false, running: false, reload: false, id: 0, period: 0, deadline: 0, callback: 0,
    name: core::ptr::null(),
    padding: [0; 4],
};

const _: () = assert!(size_of::<Timer>() == 0x30);

#[repr(C)]
struct Kernel {
    tasks: [Task; TASKS],
    timers: [Timer; TIMERS],
    current: *mut Task,
    ticks: u64,
    switches: u64,
    started: bool,
    free: *mut Block,
    available: usize,
}

static mut KERNEL: core::mem::MaybeUninit<Kernel> = core::mem::MaybeUninit::uninit();

fn kernel() -> &'static mut Kernel {
    unsafe { &mut *(&raw mut KERNEL).cast::<Kernel>() }
}

#[inline(always)]
pub fn lock() -> u32 {
    let state: u32;
    unsafe { asm!("mrs {0}, primask", "cpsid i", out(reg) state) };
    state
}

#[inline(always)]
pub fn unlock(state: u32) {
    unsafe { asm!("msr primask, {0}", "isb", in(reg) state) };
}

pub extern "C" fn os_lock() -> u32 {
    lock()
}

pub extern "C" fn os_unlock(state: u32) {
    unlock(state)
}

pub unsafe extern "C" fn lock_into(state: *mut u32) {
    let saved = lock();
    unsafe { state.write(saved) };
}

pub unsafe extern "C" fn unlock_from(state: *const u32) {
    unlock(unsafe { state.read() })
}

fn in_interrupt() -> bool {
    let ipsr: u32;
    unsafe { asm!("mrs {0}, ipsr", out(reg) ipsr) };
    ipsr & 0x1ff != 0
}

pub unsafe fn init() {
    let k = kernel();
    k.tasks = [FREE; TASKS];
    k.timers = [NO_TIMER; TIMERS];
    k.current = null_mut();
    k.ticks = 0;
    k.switches = 0;
    k.started = false;
    let first = HEAP as *mut Block;
    unsafe {
        *first = Block { size: (HEAP_END - HEAP) as usize, next: null_mut() };
    }
    k.free = first;
    k.available = (HEAP_END - HEAP) as usize;
    unsafe {
        (TIMER_COUNT as *mut u8).write_volatile(TIMERS as u8);
        crate::write(TIMER_ARRAY, &raw const k.timers as u32);
    }
}

pub fn current_name() -> &'static str {
    let k = kernel();
    if k.current.is_null() {
        return "main";
    }
    unsafe { crate::libc::text((*k.current).name.as_ptr()) }
}

// Heap: address-ordered first fit with coalescing. Eight-byte header and alignment.
// The application's `realloc` reads the block size from the low 20 bits of the word
// below the payload, and stores its caller in the word before that.

#[repr(C)]
struct Block {
    next: *mut Block,
    size: usize,
}

const SIZE: usize = 0xf_ffff;
const IN_USE: usize = 0x5a50_0000;

pub fn allocate(size: usize) -> *mut u8 {
    if size == 0 {
        return null_mut();
    }
    let need = size.saturating_add(8 + 7) & !7;
    let state = lock();
    let k = kernel();
    let mut link = &raw mut k.free;
    let mut result = null_mut();
    unsafe {
        while !(*link).is_null() {
            let block = *link;
            if (*block).size >= need {
                if (*block).size - need >= 16 {
                    let rest = block.cast::<u8>().add(need).cast::<Block>();
                    *rest = Block { size: (*block).size - need, next: (*block).next };
                    *link = rest;
                    (*block).size = need;
                } else {
                    *link = (*block).next;
                }
                k.available -= (*block).size;
                (*block).size |= IN_USE;
                result = block.cast::<u8>().add(8);
                break;
            }
            link = &raw mut (*block).next;
        }
    }
    unlock(state);
    if result.is_null() {
        println!("rom: heap exhausted for {} bytes in {}", size, current_name());
    }
    result
}

pub fn release(memory: *mut u8) {
    if memory.is_null() {
        return;
    }
    let state = lock();
    let k = kernel();
    unsafe {
        let block = memory.sub(8).cast::<Block>();
        if (*block).size & !SIZE != IN_USE {
            unlock(state);
            println!("rom: invalid free of {:p} in {}", memory, current_name());
            return;
        }
        (*block).size &= SIZE;
        k.available += (*block).size;
        let mut previous: *mut Block = null_mut();
        let mut next = k.free;
        while !next.is_null() && next < block {
            previous = next;
            next = (*next).next;
        }
        (*block).next = next;
        if !next.is_null() && block.cast::<u8>().add((*block).size) == next.cast() {
            (*block).size += (*next).size;
            (*block).next = (*next).next;
        }
        if previous.is_null() {
            k.free = block;
        } else if previous.cast::<u8>().add((*previous).size) == block.cast() {
            (*previous).size += (*block).size;
            (*previous).next = (*block).next;
        } else {
            (*previous).next = block;
        }
    }
    unlock(state);
}

pub extern "C" fn mem_alloc(_kind: u32, size: usize) -> *mut u8 {
    allocate(size)
}

pub unsafe extern "C" fn mem_zalloc(_kind: u32, size: usize) -> *mut u8 {
    let memory = allocate(size);
    if !memory.is_null() {
        unsafe { memory.write_bytes(0, size) };
    }
    memory
}

/// The application never frees an aligned block.
pub unsafe extern "C" fn mem_aligned_alloc(_kind: u32, size: usize, alignment: u32) -> *mut u8 {
    let alignment = (alignment as usize & 0xff).max(8);
    let memory = allocate(size.saturating_add(alignment));
    if memory.is_null() {
        return memory;
    }
    ((memory as usize).next_multiple_of(alignment)) as *mut u8
}

pub extern "C" fn mem_free(memory: *mut u8) {
    release(memory)
}

pub extern "C" fn mem_peek(_kind: u32) -> usize {
    kernel().available
}

// Scheduling.

fn pend() {
    unsafe { crate::write(0xe000_ed04, 1 << 28) };
}

fn wake(token: usize) {
    let k = kernel();
    let mut best: Option<usize> = None;
    for (index, task) in k.tasks.iter().enumerate() {
        if task.state == State::Blocked
            && task.wait == token
            && best.is_none_or(|b| {
                task.priority > k.tasks[b].priority
                    || (task.priority == k.tasks[b].priority && task.last_run < k.tasks[b].last_run)
            })
        {
            best = Some(index);
        }
    }
    if let Some(index) = best {
        let task = &mut k.tasks[index];
        task.state = State::Ready;
        task.woken = true;
        task.wait = 0;
        pend();
    }
}

/// Blocks the current task on `token`. The caller holds the lock, which is released
/// while the task waits. Returns whether `wake` ended the wait before `deadline`.
fn block(token: usize, deadline: u64, state: u32) -> bool {
    let k = kernel();
    unsafe {
        let task = &mut *k.current;
        task.state = State::Blocked;
        task.wait = token;
        task.deadline = deadline;
        task.woken = false;
        pend();
        unlock(state);
        asm!("dsb", "isb");
        lock();
        task.woken
    }
}

/// `state` is the interrupt mask of the caller. A task that masks interrupts keeps the processor.
fn may_block(deadline: u64, state: u32) -> bool {
    let k = kernel();
    k.started && state == 0 && !in_interrupt() && deadline > k.ticks
}

fn deadline(milliseconds: u32) -> u64 {
    if milliseconds == u32::MAX { FOREVER } else { kernel().ticks + milliseconds as u64 }
}

pub unsafe extern "C" fn select(stack: *mut u32) -> *mut u32 {
    unsafe {
        let k = kernel();
        if k.current.is_null() {
            // The task before this one deleted itself, so its stack is free from here on.
            for task in k.tasks.iter_mut().filter(|task| task.state == State::Free) {
                release(core::mem::replace(&mut task.memory, null_mut()));
            }
        } else {
            (*k.current).stack = stack;
        }
        k.switches += 1;
        let mut best = usize::MAX;
        for (index, task) in k.tasks.iter().enumerate() {
            if task.state != State::Ready {
                continue;
            }
            if best == usize::MAX
                || task.priority > k.tasks[best].priority
                || (task.priority == k.tasks[best].priority
                    && task.last_run < k.tasks[best].last_run)
            {
                best = index;
            }
        }
        k.current = &raw mut k.tasks[best];
        (*k.current).last_run = k.switches;
        (*k.current).stack
    }
}

#[unsafe(naked)]
pub unsafe extern "C" fn pend_sv() {
    naked_asm!(
        ".fpu fpv4-sp-d16",
        "cpsid i",
        "mrs r0, psp",
        "cbz r0, 1f",
        "tst lr, #0x10", "it eq", "vstmdbeq r0!, {{s16-s31}}",
        "stmdb r0!, {{r4-r11, lr}}",
        "1:",
        "bl {select}",
        "ldmia r0!, {{r4-r11, lr}}",
        "tst lr, #0x10", "it eq", "vldmiaeq r0!, {{s16-s31}}",
        "msr psp, r0",
        "cpsie i",
        "bx lr",
        select = sym select
    )
}

pub unsafe extern "C" fn sys_tick() {
    let state = lock();
    let k = kernel();
    k.ticks += 1;
    let now = k.ticks;
    let mut switch = false;
    for task in &mut k.tasks {
        if task.state == State::Blocked && task.deadline <= now {
            task.state = State::Ready;
            task.wait = 0;
            switch = true;
        }
    }
    if k.timers.iter().any(|t| t.running && t.deadline <= now) {
        wake(&raw const k.timers as usize);
    }
    crate::ble::poll();
    if switch || k.ticks % 10 == 0 {
        pend();
    }
    unlock(state);
}

unsafe extern "C" fn exit() {
    unsafe { task_delete(null_mut()) };
}

unsafe fn spawn(entry: usize, name: *const u8, bytes: usize, argument: u32, priority: u32) -> *mut Task {
    unsafe {
        let bytes = (bytes.max(512) + 512 + 7) & !7;
        let memory = allocate(bytes);
        if memory.is_null() {
            return null_mut();
        }
        let state = lock();
        let k = kernel();
        let Some(task) = k.tasks.iter_mut().find(|task| task.state == State::Free) else {
            unlock(state);
            println!("rom: no free task slot");
            release(memory);
            return null_mut();
        };
        let mut stack = memory.add(bytes).cast::<u32>().sub(8);
        for (index, value) in
            [argument, 0, 0, 0, 0, exit as *const () as u32, entry as u32 & !1, 1 << 24].into_iter().enumerate()
        {
            stack.add(index).write(value);
        }
        stack = stack.sub(9);
        stack.add(8).write(0xffff_fffd);
        *task = Task {
            stack, priority, base_priority: priority, state: State::Ready, memory, ..FREE
        };
        if !name.is_null() {
            for (index, slot) in task.name.iter_mut().take(15).enumerate() {
                *slot = *name.add(index);
                if *slot == 0 {
                    break;
                }
            }
        }
        let task = task as *mut Task;
        if k.started {
            pend();
        }
        unlock(state);
        println!("rom: task {} priority {} stack {}", crate::libc::text(name), priority, bytes);
        task
    }
}

pub unsafe extern "C" fn task_create(
    handle: *mut *mut Task, name: *const u8, entry: usize, argument: u32, stack: u32, priority: u32,
) -> bool {
    unsafe {
        let task = spawn(entry, name, stack as u16 as usize, argument, priority as u16 as u32);
        if !handle.is_null() {
            *handle = task;
        }
        !task.is_null()
    }
}

/// The FreeRTOS-shaped constructor behind a patch pointer. Stack depth is in words.
pub unsafe extern "C" fn task_create_generic(
    entry: usize, name: *const u8, words: u32, argument: u32, priority: u32, handle: *mut *mut Task,
) -> u32 {
    unsafe { task_create(handle, name, entry, argument, words * 4, priority) as u32 }
}

pub unsafe extern "C" fn task_delete(task: *mut Task) -> bool {
    unsafe {
        let state = lock();
        let k = kernel();
        let task = if task.is_null() { k.current } else { task };
        (*task).state = State::Free;
        if task == k.current {
            // `select` releases the stack, which stays in use until the switch.
            k.current = null_mut();
            pend();
        } else {
            release(core::mem::replace(&mut (*task).memory, null_mut()));
        }
        unlock(state);
        true
    }
}

fn target(task: *mut Task) -> *mut Task {
    if task.is_null() { kernel().current } else { task }
}

pub extern "C" fn task_yield() -> bool {
    pend();
    true
}

pub unsafe extern "C" fn task_handle_get(handle: *mut *mut Task) -> bool {
    unsafe { *handle = kernel().current };
    true
}

pub unsafe extern "C" fn task_priority_get(task: *mut Task, priority: *mut u16) -> bool {
    unsafe { *priority = (*target(task)).base_priority as u16 };
    true
}

pub unsafe extern "C" fn task_priority_set(task: *mut Task, priority: u32) -> bool {
    let state = lock();
    unsafe {
        let task = &mut *target(task);
        task.base_priority = priority & 0xffff;
        task.priority = priority & 0xffff;
    }
    pend();
    unlock(state);
    true
}

pub unsafe extern "C" fn task_signal_send(task: *mut Task, signal: u32) -> bool {
    let state = lock();
    unsafe { (*task).signal |= signal };
    wake(task as usize);
    unlock(state);
    true
}

pub unsafe extern "C" fn task_signal_recv(signal: *mut u32, wait: u32) -> bool {
    let state = lock();
    let until = deadline(wait);
    unsafe {
        let task = kernel().current;
        while (*task).signal == 0 {
            if !may_block(until, state) {
                unlock(state);
                return false;
            }
            block(task as usize, until, state);
        }
        if !signal.is_null() {
            *signal = (*task).signal;
        }
        (*task).signal = 0;
    }
    unlock(state);
    true
}

/// FreeRTOS task notification with the increment action.
pub unsafe extern "C" fn notify(task: *mut Task, _value: u32, action: u32, _previous: *mut u32) -> u32 {
    if action != 2 {
        println!("rom: unsupported notification action {}", action);
    }
    let state = lock();
    unsafe { (*task).notifications += 1 };
    wake(task as usize);
    unlock(state);
    1
}

pub unsafe extern "C" fn notify_take(clear: u32, wait: u32) -> u32 {
    let state = lock();
    let until = deadline(wait);
    let value = unsafe {
        let task = kernel().current;
        while (*task).notifications == 0 && may_block(until, state) {
            block(task as usize, until, state);
        }
        let value = (*task).notifications;
        (*task).notifications = if clear != 0 { 0 } else { value.saturating_sub(1) };
        value
    };
    unlock(state);
    value
}

pub extern "C" fn delay(milliseconds: u32) {
    let state = lock();
    let until = deadline(milliseconds.max(1));
    if may_block(until, state) {
        block(1, until, state);
        unlock(state);
    } else {
        unlock(state);
        crate::platform::delay_us(milliseconds * 1000);
    }
}

pub extern "C" fn time() -> u32 {
    let k = kernel();
    k.ticks as u32
}

pub extern "C" fn sched_start() -> bool {
    unsafe {
        let k = kernel();
        spawn(idle as *const () as usize, c"idle".as_ptr().cast(), 512, 0, 0);
        spawn(timer_task as *const () as usize, c"timer".as_ptr().cast(), 8192, 0, TIMER_PRIORITY);
        // PendSV has the lowest priority. SysTick runs just above it.
        crate::write(0xe000_ed20, 0xe0f0_0000);
        println!("rom: scheduler started");
        k.started = true;
        asm!("msr psp, {0}", in(reg) 0);
        crate::write(0xe000_e014, crate::platform::CPU_HZ / 1000 - 1);
        crate::write(0xe000_e018, 0);
        crate::write(0xe000_e010, 7);
        pend();
        asm!("cpsie i", "isb");
        loop {
            asm!("wfi");
        }
    }
}

pub fn started() -> bool {
    kernel().started
}

unsafe extern "C" fn idle() {
    loop {
        unsafe { asm!("wfi") };
    }
}

// Message queues.

struct Queue {
    storage: *mut u8,
    size: usize,
    capacity: usize,
    count: usize,
    head: usize,
}

pub unsafe extern "C" fn queue_create(
    handle: *mut *mut u8, _name: *const u8, count: usize, size: usize,
) -> bool {
    unsafe {
        let queue = allocate(count.saturating_mul(size).saturating_add(size_of::<Queue>())).cast::<Queue>();
        *handle = queue.cast();
        if queue.is_null() {
            return false;
        }
        *queue = Queue { storage: queue.add(1).cast(), size, capacity: count, count: 0, head: 0 };
        true
    }
}

pub extern "C" fn queue_delete(queue: *mut u8) -> bool {
    release(queue);
    !queue.is_null()
}

pub unsafe extern "C" fn queue_count(queue: *mut u8, count: *mut u32) -> bool {
    if queue.is_null() {
        return false;
    }
    unsafe { *count = (*queue.cast::<Queue>()).count as u32 };
    true
}

unsafe fn push(handle: *mut u8, message: *const u8, wait: u32, front: bool) -> bool {
    if handle.is_null() {
        return false;
    }
    let state = lock();
    let until = deadline(wait);
    unsafe {
        let queue = handle.cast::<Queue>();
        while (*queue).count == (*queue).capacity {
            if !may_block(until, state) {
                unlock(state);
                println!("rom: queue {:p} is full in {}", handle, current_name());
                return false;
            }
            block(handle as usize + 1, until, state);
        }
        let q = &mut *queue;
        let slot = if front {
            q.head = (q.head + q.capacity - 1) % q.capacity;
            q.head
        } else {
            (q.head + q.count) % q.capacity
        };
        q.storage.add(slot * q.size).copy_from(message, q.size);
        q.count += 1;
    }
    wake(handle as usize);
    unlock(state);
    true
}

pub unsafe extern "C" fn queue_send(handle: *mut u8, message: *const u8, wait: u32) -> bool {
    unsafe { push(handle, message, wait, false) }
}

pub unsafe extern "C" fn queue_receive(handle: *mut u8, message: *mut u8, wait: u32) -> bool {
    if handle.is_null() {
        return false;
    }
    let state = lock();
    let until = deadline(wait);
    unsafe {
        let queue = handle.cast::<Queue>();
        while (*queue).count == 0 {
            if !may_block(until, state) {
                unlock(state);
                return false;
            }
            block(handle as usize, until, state);
        }
        let q = &mut *queue;
        message.copy_from(q.storage.add(q.head * q.size), q.size);
        q.head = (q.head + 1) % q.capacity;
        q.count -= 1;
        wake(handle as usize + 1);
    }
    unlock(state);
    true
}

// Fixed-size block pools, by a one-byte identifier. Blocks come from the heap.

pub unsafe extern "C" fn pool_create(identifier: *mut u8, _name: u32, _size: u32, _count: u32) -> bool {
    static mut NEXT: u8 = 0;
    unsafe {
        NEXT += 1;
        *identifier = NEXT;
    }
    true
}

pub extern "C" fn pool_take(_pool: u32, size: u32) -> *mut u8 {
    allocate(size as u16 as usize)
}

pub extern "C" fn pool_give(memory: *mut u8) -> bool {
    release(memory);
    true
}

// Semaphores and mutexes.

pub struct Semaphore {
    count: u32,
    maximum: u32,
}

pub unsafe extern "C" fn sem_create(
    handle: *mut *mut Semaphore, _name: *const u8, initial: u32, maximum: u32,
) -> bool {
    unsafe {
        let semaphore = allocate(size_of::<Semaphore>()).cast::<Semaphore>();
        *handle = semaphore;
        if semaphore.is_null() {
            return false;
        }
        *semaphore = Semaphore { count: initial, maximum };
        true
    }
}

pub extern "C" fn sem_delete(semaphore: *mut Semaphore) -> bool {
    release(semaphore.cast());
    true
}

pub unsafe extern "C" fn sem_take(semaphore: *mut Semaphore, wait: u32) -> bool {
    if semaphore.is_null() {
        return false;
    }
    let state = lock();
    let until = deadline(wait);
    unsafe {
        while (*semaphore).count == 0 {
            if !may_block(until, state) {
                unlock(state);
                return false;
            }
            block(semaphore as usize, until, state);
        }
        (*semaphore).count -= 1;
    }
    unlock(state);
    true
}

pub unsafe extern "C" fn sem_give(semaphore: *mut Semaphore) -> bool {
    if semaphore.is_null() {
        return false;
    }
    let state = lock();
    unsafe {
        let full = (*semaphore).count >= (*semaphore).maximum;
        if !full {
            (*semaphore).count += 1;
            wake(semaphore as usize);
        }
        unlock(state);
        !full
    }
}

pub struct Mutex {
    owner: *mut Task,
    depth: u32,
}

pub unsafe extern "C" fn mutex_create(handle: *mut *mut Mutex) -> bool {
    unsafe {
        let mutex = allocate(size_of::<Mutex>()).cast::<Mutex>();
        *handle = mutex;
        if mutex.is_null() {
            return false;
        }
        *mutex = Mutex { owner: null_mut(), depth: 0 };
        true
    }
}

pub extern "C" fn mutex_delete(mutex: *mut Mutex) -> bool {
    if mutex.is_null() {
        return false;
    }
    release(mutex.cast());
    true
}

pub unsafe extern "C" fn mutex_take(mutex: *mut Mutex, wait: u32) -> bool {
    if mutex.is_null() {
        return false;
    }
    let state = lock();
    let until = deadline(wait);
    unsafe {
        let current = kernel().current;
        while (*mutex).depth != 0 && (*mutex).owner != current {
            if !may_block(until, state) {
                unlock(state);
                return false;
            }
            let owner = (*mutex).owner;
            if !owner.is_null() && (*owner).priority < (*current).priority {
                (*owner).priority = (*current).priority;
            }
            block(mutex as usize, until, state);
        }
        (*mutex).owner = current;
        (*mutex).depth += 1;
    }
    unlock(state);
    true
}

pub unsafe extern "C" fn mutex_give(mutex: *mut Mutex) -> bool {
    if mutex.is_null() {
        return false;
    }
    let state = lock();
    unsafe {
        if (*mutex).owner != kernel().current {
            unlock(state);
            return false;
        }
        (*mutex).depth = (*mutex).depth.saturating_sub(1);
        if (*mutex).depth == 0 {
            let owner = (*mutex).owner;
            if !owner.is_null() {
                (*owner).priority = (*owner).base_priority;
            }
            (*mutex).owner = null_mut();
            wake(mutex as usize);
        }
    }
    unlock(state);
    true
}

// Software timers. Callbacks run in the timer task.

unsafe extern "C" fn timer_task() {
    let token = &raw const kernel().timers as usize;
    loop {
        let state = lock();
        let k = kernel();
        let now = k.ticks;
        let due = k
            .timers
            .iter_mut()
            .filter(|timer| timer.running && timer.deadline <= now)
            .min_by_key(|timer| timer.deadline);
        if let Some(timer) = due {
            if timer.reload {
                timer.deadline += timer.period.max(1) as u64;
            } else {
                timer.running = false;
            }
            let callback: extern "C" fn(*mut Timer) =
                unsafe { core::mem::transmute(timer.callback) };
            unlock(state);
            callback(timer);
        } else {
            block(token, FOREVER, state);
            unlock(state);
        }
    }
}

pub unsafe extern "C" fn timer_create(
    handle: *mut *mut Timer, name: *const u8, id: u32, period: u32, reload: bool, callback: usize,
) -> bool {
    unsafe {
        if handle.is_null() || !(*handle).is_null() {
            return !handle.is_null();
        }
        let state = lock();
        let slot = kernel().timers.iter_mut().find(|timer| !timer.used);
        let created = slot.is_some();
        if let Some(timer) = slot {
            *timer = Timer { used: true, running: false, reload, id, period, deadline: 0, callback, name, ..NO_TIMER };
            *handle = timer;
        }
        unlock(state);
        if !created {
            println!("rom: no free timer for {}", crate::libc::text(name));
        }
        created
    }
}

unsafe fn with_timer(handle: *mut *mut Timer, action: impl FnOnce(&mut Timer)) -> bool {
    unsafe {
        if handle.is_null() || (*handle).is_null() {
            return false;
        }
        let state = lock();
        action(&mut **handle);
        unlock(state);
        true
    }
}

pub unsafe extern "C" fn timer_index(timer: *const Timer) -> u32 {
    unsafe { timer.offset_from((&raw const kernel().timers).cast()) as u32 }
}

pub unsafe extern "C" fn timer_id_get(handle: *mut *mut Timer, id: *mut u32) -> bool {
    unsafe { with_timer(handle, |timer| *id = timer.id) }
}

pub unsafe extern "C" fn timer_start(handle: *mut *mut Timer) -> bool {
    let now = kernel().ticks;
    unsafe {
        with_timer(handle, |timer| {
            timer.deadline = now + timer.period.max(1) as u64;
            timer.running = true;
        })
    }
}

pub unsafe extern "C" fn timer_restart(handle: *mut *mut Timer, period: u32) -> bool {
    unsafe {
        with_timer(handle, |timer| timer.period = period);
        timer_start(handle)
    }
}

pub unsafe extern "C" fn timer_stop(handle: *mut *mut Timer) -> bool {
    unsafe { with_timer(handle, |timer| timer.running = false) }
}

pub unsafe extern "C" fn timer_delete(handle: *mut *mut Timer) -> bool {
    unsafe {
        let deleted = with_timer(handle, |timer| *timer = NO_TIMER);
        if deleted {
            *handle = null_mut();
        }
        deleted
    }
}

// Intrusive singly linked queues.

#[repr(C)]
pub struct Element {
    next: *mut Element,
}

#[repr(C)]
pub struct List {
    first: *mut Element,
    last: *mut Element,
    count: u16,
    flags: u16,
}

pub unsafe extern "C" fn list_init(list: *mut List) {
    unsafe { *list = List { first: null_mut(), last: null_mut(), count: 0, flags: 0 } };
}

pub unsafe extern "C" fn list_in(list: *mut List, element: *mut Element) {
    let state = lock();
    unsafe {
        (*element).next = null_mut();
        if (*list).last.is_null() {
            (*list).first = element;
        } else {
            (*(*list).last).next = element;
        }
        (*list).last = element;
        (*list).count += 1;
    }
    unlock(state);
}

pub unsafe extern "C" fn list_out(list: *mut List) -> *mut Element {
    let state = lock();
    unsafe {
        let element = (*list).first;
        if !element.is_null() {
            (*list).first = (*element).next;
            if (*list).first.is_null() {
                (*list).last = null_mut();
            }
            (*element).next = null_mut();
            (*list).count -= 1;
        }
        unlock(state);
        element
    }
}

pub unsafe extern "C" fn list_peek(list: *mut List, index: i32) -> *mut Element {
    let state = lock();
    unsafe {
        let mut element = (*list).first;
        let mut index = index;
        while index > 0 && !element.is_null() {
            element = (*element).next;
            index -= 1;
        }
        unlock(state);
        element
    }
}

pub unsafe extern "C" fn list_search(list: *mut List, wanted: *mut Element) -> bool {
    let state = lock();
    unsafe {
        let mut element = (*list).first;
        while !element.is_null() && element != wanted {
            element = (*element).next;
        }
        unlock(state);
        !element.is_null()
    }
}

/// Inserts `new` after `element`, or at the front when `element` is null.
pub unsafe extern "C" fn list_insert(list: *mut List, element: *mut Element, new: *mut Element) {
    let state = lock();
    unsafe {
        if element.is_null() {
            (*new).next = (*list).first;
            (*list).first = new;
        } else {
            (*new).next = (*element).next;
            (*element).next = new;
        }
        if (*new).next.is_null() {
            (*list).last = new;
        }
        (*list).count += 1;
    }
    unlock(state);
}

pub unsafe extern "C" fn list_delete(list: *mut List, wanted: *mut Element) -> bool {
    let state = lock();
    unsafe {
        let mut previous: *mut Element = null_mut();
        let mut element = (*list).first;
        while !element.is_null() && element != wanted {
            previous = element;
            element = (*element).next;
        }
        let found = !element.is_null();
        if found {
            if previous.is_null() {
                (*list).first = (*element).next;
            } else {
                (*previous).next = (*element).next;
            }
            if (*list).last == element {
                (*list).last = previous;
            }
            (*element).next = null_mut();
            (*list).count -= 1;
        }
        unlock(state);
        found
    }
}
