//! Bluetooth LE peripheral services of the ROM: advertising, one connection,
//! and the GATT server.
//!
//! The radio is a byte stream to the host at `RADIO`. Each frame is a kind, a
//! little-endian u16 length, and the payload. The host acts as the central: it
//! receives the application's own attribute table and advertising data, and it
//! addresses attributes by handle.

use crate::kernel::{list_in, list_init, lock, queue_send, unlock, Element, List};
use core::mem::MaybeUninit;

const RADIO: u32 = 0x5ff1_0000;

mod to_host {
    pub const READY: u8 = 0x01;
    pub const ATTRIBUTE: u8 = 0x02;
    pub const ADVERTISING_DATA: u8 = 0x03;
    pub const SCAN_RESPONSE: u8 = 0x04;
    pub const ADVERTISING: u8 = 0x05;
    pub const CONNECTION: u8 = 0x06;
    pub const VALUE: u8 = 0x07;
    pub const WRITTEN: u8 = 0x08;
    pub const READ: u8 = 0x09;
    pub const PROVISIONED: u8 = 0x0a;
}

mod from_host {
    pub const CONNECT: u8 = 0x81;
    pub const DISCONNECT: u8 = 0x82;
    pub const WRITE: u8 = 0x83;
    pub const READ: u8 = 0x84;
    pub const MTU: u8 = 0x85;
    pub const PROVISION: u8 = 0x90;
}

/// The byte that tells the application task to read its I/O message queue.
const IO_EVENT: u8 = 0x11;
/// The byte that makes the application task call `handle_event`.
const STACK_EVENT: u8 = 0;

const CONNECTION_ID: u8 = 0;
const MINIMUM_MTU: u16 = 23;
const MAXIMUM_MTU: u16 = 517;
const CONNECTION_HANDLE: u16 = 0x10;
const CHANNEL: u16 = 4;
const CREDITS: u16 = 8;
const NO_CONNECTION: u8 = 0xff;

const DISCONNECTED: u8 = 0;
const CONNECTING: u8 = 1;
const CONNECTED: u8 = 2;
const DISCONNECTING: u8 = 3;

const SETS: usize = 6;
const SERVICES: usize = 16;
const SUBSCRIPTIONS: usize = 16;
const FRAME: usize = 1024;
const EVENTS: usize = 32;

const INVALID_STATE: u32 = 2;
const INVALID_PARAMETER: u32 = 3;
const NOT_CONNECTED: u32 = 4;
const TERMINATED_BY_PEER: u16 = 0x113;
const TERMINATED_BY_HOST: u16 = 0x116;

#[repr(C)]
#[derive(Clone, Copy)]
struct Attribute {
    flags: u16,
    kind: [u8; 16],
    length: u16,
    value: *const u8,
    permissions: u32,
}

impl Attribute {
    const WIDE_KIND: u16 = 1;
    const VALUE_INCLUDED: u16 = 2;
    const VALUE_FROM_APPLICATION: u16 = 4;
    const CLIENT_CONFIGURATION: u16 = 0x2902;

    fn is_configuration(&self) -> bool {
        self.flags & Self::WIDE_KIND == 0
            && u16::from_le_bytes([self.kind[0], self.kind[1]]) == Self::CLIENT_CONFIGURATION
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Callbacks {
    read: Option<unsafe extern "C" fn(u16, u16, u8, u16, u16, *mut u16, *mut *const u8) -> u32>,
    write: Option<
        unsafe extern "C" fn(u16, u16, u8, u16, u32, u16, *const u8, *mut Option<AfterWrite>) -> u32,
    >,
    configured: Option<unsafe extern "C" fn(u16, u16, u8, u16, u16)>,
}

type AfterWrite = unsafe extern "C" fn(u16, u16, u8, u16, u16, *const u8);
type GapCallback = unsafe extern "C" fn(u32, *const *const u8) -> u32;
type ServerCallback = unsafe extern "C" fn(u32, *const u8) -> u32;

#[derive(Clone, Copy)]
struct Service {
    table: *const Attribute,
    count: u16,
    first: u16,
    callbacks: *const Callbacks,
}

/// What the phone wrote to a client configuration.
#[derive(Clone, Copy)]
struct Subscription {
    service: u8,
    index: u16,
    bits: u16,
}

#[derive(Clone, Copy, PartialEq)]
enum Advertising {
    Free,
    Idle,
    Active,
}

/// Classic Bluetooth: the data, then the message type.
type ClassicCallback = unsafe extern "C" fn(*const u8, u32);
const CLASSIC_READY: u32 = 0;
const CLASSIC_RADIO_MODE: u32 = 2;

#[derive(Clone, Copy)]
enum Event {
    Ready,
    Configured { set: u8, flags: u8 },
    Sent { service: u8, index: u16 },
    RadioMode,
}

struct Stack {
    events: *mut u8,
    messages: *mut u8,
    gap: Option<GapCallback>,
    classic: Option<ClassicCallback>,
    server: Option<ServerCallback>,
    services: [Option<Service>; SERVICES],
    subscriptions: [Option<Subscription>; SUBSCRIPTIONS],
    sets: [Advertising; SETS],
    pending: [Event; EVENTS],
    head: usize,
    count: usize,
    connection: u8,
    set: u8,
    mtu: u16,
    peer: [u8; 6],
    address: [u8; 6],
    interval: u16,
    latency: u16,
    timeout: u16,
    /// Bytes of the frame that is arriving.
    input: [u8; FRAME],
    received: usize,
    /// A complete frame waits for the application task.
    frame_ready: bool,
    frame_announced: bool,
}

const INITIAL: Stack = Stack {
    events: core::ptr::null_mut(),
    messages: core::ptr::null_mut(),
    gap: None,
    classic: None,
    server: None,
    services: [None; SERVICES],
    subscriptions: [None; SUBSCRIPTIONS],
    sets: [Advertising::Free; SETS],
    pending: [Event::Ready; EVENTS],
    head: 0,
    count: 0,
    connection: DISCONNECTED,
    set: NO_CONNECTION,
    mtu: 23,
    peer: [0; 6],
    // A locally administered address. No real device uses it.
    address: [0x01, 0x00, 0x00, 0x81, 0x08, 0x02],
    interval: 24,
    latency: 0,
    timeout: 500,
    input: [0; FRAME],
    received: 0,
    frame_ready: false,
    frame_announced: false,
};

static mut STACK: MaybeUninit<Stack> = MaybeUninit::uninit();

fn stack() -> &'static mut Stack {
    unsafe { (*(&raw mut STACK)).assume_init_mut() }
}

pub fn init() {
    unsafe {
        (*(&raw mut STACK)).write(INITIAL);
        crate::write(RADIO + 0x2c, 3 << 5);
        crate::write(RADIO + 0x30, 0x301);
    }
}

fn send_frame(kind: u8, parts: &[&[u8]]) {
    let state = lock();
    let length: usize = parts.iter().map(|part| part.len()).sum();
    let put = |byte: u8| unsafe { crate::write(RADIO, byte as u32) };
    put(kind);
    (length as u16).to_le_bytes().into_iter().for_each(put);
    parts.iter().flat_map(|part| part.iter()).for_each(|byte| put(*byte));
    unlock(state);
}

/// Collects host bytes. The system tick calls this, so it must not block.
pub fn poll() {
    let s = stack();
    if s.events.is_null() {
        return;
    }
    if s.frame_ready {
        announce_frame(s);
        return;
    }
    while unsafe { crate::read(RADIO + 0x18) } & 0x10 == 0 {
        let byte = unsafe { crate::read(RADIO) } as u8;
        if s.received < FRAME {
            s.input[s.received] = byte;
        }
        s.received += 1;
        if s.received >= 3 {
            let length = u16::from_le_bytes([s.input[1], s.input[2]]) as usize;
            if s.received == 3 + length {
                if s.received > FRAME {
                    println!("rom: radio frame of {} bytes dropped", length);
                    s.received = 0;
                    continue;
                }
                s.frame_ready = true;
                s.frame_announced = false;
                announce_frame(s);
                return;
            }
        }
    }
}

/// A full queue drops the event, so the next tick tries again.
fn announce_frame(s: &mut Stack) {
    if !s.frame_announced {
        s.frame_announced = unsafe { queue_send(s.events, &STACK_EVENT, 0) };
    }
}

fn post(event: Event) {
    let state = lock();
    let s = stack();
    if s.count < EVENTS {
        s.pending[(s.head + s.count) % EVENTS] = event;
        s.count += 1;
    }
    unlock(state);
    unsafe { queue_send(s.events, &STACK_EVENT, 0) };
}

/// Posts a GAP message to the application's I/O queue.
fn message(subtype: u16, a: u8, b: u8, cause: u16) {
    let mut message = [0u8; 8];
    message[2..4].copy_from_slice(&subtype.to_le_bytes());
    message[4] = a;
    message[5] = b;
    message[6..].copy_from_slice(&cause.to_le_bytes());
    let s = stack();
    unsafe {
        if queue_send(s.messages, message.as_ptr(), 0) {
            queue_send(s.events, &IO_EVENT, 0);
        }
    }
}

unsafe fn announce(kind: u32, data: &[u8]) {
    if let Some(callback) = stack().gap {
        let pointer = data.as_ptr();
        unsafe { callback(kind, &pointer) };
    }
}

// Startup.

pub unsafe extern "C" fn start(events: *mut u8, messages: *mut u8, _length: u32) -> bool {
    let s = stack();
    s.messages = messages;
    s.events = events;
    post(Event::Ready);
    true
}

/// Runs in the application task for each `STACK_EVENT`.
pub unsafe extern "C" fn handle_event(_event: u32) {
    let s = stack();
    let state = lock();
    let next = (s.count > 0).then(|| {
        let event = s.pending[s.head];
        s.head = (s.head + 1) % EVENTS;
        s.count -= 1;
        event
    });
    unlock(state);
    unsafe {
        match next {
            Some(Event::Ready) => {
                send_frame(to_host::READY, &[&s.address]);
                s.services.iter().flatten().for_each(|service| describe(service));
                message(1, 1, 0, 0);
                if let Some(callback) = s.classic {
                    callback(core::ptr::null(), CLASSIC_READY);
                }
            }
            Some(Event::RadioMode) => {
                if let Some(callback) = s.classic {
                    callback([0u8; 2].as_ptr(), CLASSIC_RADIO_MODE);
                }
            }
            Some(Event::Configured { set, flags }) => announce(0x60, &[0, 0, set, flags]),
            Some(Event::Sent { service, index }) => sent(service, index),
            None => {}
        }
        if s.frame_ready {
            host_frame();
            // The system tick also polls.
            let state = lock();
            s.received = 0;
            s.frame_ready = false;
            poll();
            unlock(state);
        }
    }
}

unsafe fn sent(service: u8, index: u16) {
    if let Some(callback) = stack().server {
        let result: [u16; 7] =
            [1, CREDITS, CONNECTION_HANDLE, CHANNEL, service as u16, index, 0];
        unsafe { callback(service as u32, result.as_ptr().cast()) };
    }
}

unsafe fn describe(service: &Service) {
    for index in 0..service.count {
        let attribute = unsafe { service.table.add(index as usize).read() };
        let handle = (service.first + index).to_le_bytes();
        let wide = attribute.flags & Attribute::WIDE_KIND != 0;
        let kind = &attribute.kind[..if wide { 16 } else { 2 }];
        let value: &[u8] = if attribute.flags & Attribute::VALUE_FROM_APPLICATION != 0 {
            &[]
        } else if attribute.flags & Attribute::VALUE_INCLUDED != 0 {
            &attribute.kind[2..2 + (attribute.length as usize).clamp(0, 14)]
        } else if attribute.value.is_null() {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(attribute.value, attribute.length as usize) }
        };
        send_frame(to_host::ATTRIBUTE, &[&handle, &[kind.len() as u8], kind, value]);
    }
}

// The host's requests.

pub fn provisioned() {
    let state = lock();
    send_frame(to_host::PROVISIONED, &[&[1]]);
    unlock(state);
}

fn find(handle: u16) -> Option<(u8, u16, Service)> {
    stack().services.iter().enumerate().find_map(|(id, service)| {
        let service = (*service)?;
        (service.first..service.first + service.count)
            .contains(&handle)
            .then(|| (id as u8, handle - service.first, service))
    })
}

unsafe fn host_frame() {
    let s = stack();
    let body = &s.input[3..s.received];
    let handle = || u16::from_le_bytes([body[0], body[1]]);
    unsafe {
        match s.input[0] {
            from_host::CONNECT if body.len() >= 9 => connect(body),
            from_host::DISCONNECT => disconnected(TERMINATED_BY_PEER),
            from_host::WRITE if body.len() >= 2 => {
                let status = write(handle(), &body[2..]);
                send_frame(to_host::WRITTEN, &[&body[..2], &status.to_le_bytes()]);
            }
            from_host::READ if body.len() >= 2 => read(handle()),
            from_host::MTU if body.len() == 2 && s.connection == CONNECTED => {
                s.mtu = handle().clamp(MINIMUM_MTU, MAXIMUM_MTU);
                message(4, CONNECTION_ID, 0, s.mtu);
            }
            from_host::PROVISION => {
                let accepted = crate::provision::request(body);
                if !accepted {
                    send_frame(to_host::PROVISIONED, &[&[0]]);
                }
            }
            kind => println!("rom: radio frame {:#x} of {} bytes ignored", kind, body.len()),
        }
    }
}

/// The body is the advertising set, the MTU, and the central's address.
unsafe fn connect(body: &[u8]) {
    let s = stack();
    let set = body[0];
    if s.connection != DISCONNECTED || s.sets.get(set as usize) != Some(&Advertising::Active) {
        send_frame(to_host::CONNECTION, &[&[s.connection]]);
        return;
    }
    s.set = set;
    s.mtu = u16::from_le_bytes([body[1], body[2]]).clamp(MINIMUM_MTU, MAXIMUM_MTU);
    s.peer.copy_from_slice(&body[3..9]);
    s.subscriptions = [None; SUBSCRIPTIONS];
    s.connection = CONNECTING;
    message(2, CONNECTION_ID, CONNECTING, 0);
    s.sets[set as usize] = Advertising::Idle;
    message(0x0b, set, 0, 0);
    s.connection = CONNECTED;
    list_channel(true);
    message(2, CONNECTION_ID, CONNECTED, 0);
    message(4, CONNECTION_ID, 0, s.mtu);
    send_frame(to_host::ADVERTISING, &[&[set, 0]]);
    send_frame(to_host::CONNECTION, &[&[CONNECTED]]);
}

/// The application reads the ROM's list of open channels itself, and answers a phone only on
/// a channel that it finds there.
fn list_channel(open: bool) {
    #[repr(C)]
    struct Record {
        element: Element,
        connection: u16,
        channel: u16,
    }
    const CHANNELS: *mut List = 0x20_ced0 as *mut List;
    static mut RECORD: MaybeUninit<Record> = MaybeUninit::uninit();
    unsafe {
        list_init(CHANNELS);
        if open {
            let record = (&raw mut RECORD).cast::<Record>();
            (&raw mut (*record).connection).write(CONNECTION_HANDLE);
            (&raw mut (*record).channel).write(CHANNEL);
            list_in(CHANNELS, record.cast());
        }
    }
}

fn disconnected(cause: u16) {
    let s = stack();
    if s.connection == DISCONNECTED {
        return;
    }
    s.connection = DISCONNECTED;
    list_channel(false);
    message(2, CONNECTION_ID, DISCONNECTED, cause);
    send_frame(to_host::CONNECTION, &[&[DISCONNECTED]]);
}

fn remember(new: Subscription) {
    let entries = &mut stack().subscriptions;
    let same = |entry: &Option<Subscription>| {
        entry.is_some_and(|old| old.service == new.service && old.index == new.index)
    };
    let slot = entries.iter().position(same).or_else(|| entries.iter().position(Option::is_none));
    match slot {
        Some(slot) => entries[slot] = Some(new),
        None => println!("rom: too many client configurations"),
    }
}

unsafe fn write(handle: u16, value: &[u8]) -> u16 {
    const NOT_FOUND: u16 = 0x40a;
    const NOT_PERMITTED: u16 = 0x403;
    if stack().connection != CONNECTED {
        return NOT_FOUND;
    }
    let Some((id, index, service)) = find(handle) else { return NOT_FOUND };
    unsafe {
        let callbacks = *service.callbacks;
        let attribute = *service.table.add(index as usize);
        if attribute.is_configuration() {
            let [low, high] = *value else { return 0x40d };
            let bits = u16::from_le_bytes([low, high]);
            remember(Subscription { service: id, index, bits });
            if let Some(configured) = callbacks.configured {
                configured(CONNECTION_HANDLE, CHANNEL, id, index, bits);
            }
            return 0;
        }
        let Some(write) = callbacks.write else { return NOT_PERMITTED };
        let mut after = None;
        let length = value.len() as u16;
        let status = write(
            CONNECTION_HANDLE, CHANNEL, id, index, 1, length, value.as_ptr(), &mut after,
        );
        if let Some(after) = after {
            after(CONNECTION_HANDLE, CHANNEL, id, index, length, value.as_ptr());
        }
        status as u16
    }
}

unsafe fn read(handle: u16) {
    let mut status = 0x40au32;
    let mut value: *const u8 = core::ptr::null();
    let mut length = 0u16;
    if let Some((id, index, service)) = find(handle) {
        unsafe {
            if let Some(read) = (*service.callbacks).read {
                status =
                    read(CONNECTION_HANDLE, CHANNEL, id, index, 0, &mut length, &mut value);
            }
        }
    }
    let data = if value.is_null() || status != 0 {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(value, length as usize) }
    };
    send_frame(to_host::READ, &[&handle.to_le_bytes(), &(status as u16).to_le_bytes(), data]);
}

// GATT server.

pub unsafe extern "C" fn server_callback(callback: Option<ServerCallback>) {
    stack().server = callback;
}

pub unsafe extern "C" fn add_service(
    id: *mut u8, table: *const u8, length: u32, callbacks: *const u8,
) -> bool {
    let s = stack();
    let Some(slot) = s.services.iter().position(Option::is_none) else { return false };
    let first = s.services.iter().flatten().map(|s| s.first + s.count).max().unwrap_or(1);
    let service = Service {
        table: table.cast(),
        count: (length as usize / size_of::<Attribute>()) as u16,
        first,
        callbacks: callbacks.cast(),
    };
    s.services[slot] = Some(service);
    unsafe { *id = slot as u8 };
    true
}

pub unsafe extern "C" fn subscription(
    connection: u32, service: u32, index: u32, bits: *mut u16,
) -> bool {
    let s = stack();
    let found = s.subscriptions.iter().flatten().find(|entry| {
        entry.service == service as u8 && entry.index == index as u16
    });
    match found {
        Some(entry) if s.connection == CONNECTED && connection as u16 == CONNECTION_HANDLE => {
            unsafe { *bits = entry.bits };
            true
        }
        _ => false,
    }
}

/// The application has its own copy of `send_data`, which works on the ROM's private state. It
/// first offers the data to this hook. A nonzero result means that the hook took over.
pub unsafe extern "C" fn send_hook(
    connection: u32, channel: u32, service: u32, index: u32, data: *const u8, length: u32,
    kind: u32, sent: *mut u8,
) -> u32 {
    unsafe {
        *sent = send_data(connection, channel, service, index, data, length, kind) as u8;
    }
    1
}

pub unsafe extern "C" fn send_data(
    connection: u32, _channel: u32, service: u32, index: u32, data: *const u8, length: u32,
    _kind: u32,
) -> bool {
    let s = stack();
    let Some(Some(target)) = s.services.get(service as u8 as usize) else { return false };
    if s.connection != CONNECTED
        || connection as u16 != CONNECTION_HANDLE
        || length as usize + 3 > s.mtu as usize
    {
        return false;
    }
    let value = unsafe { core::slice::from_raw_parts(data, length as u16 as usize) };
    send_frame(to_host::VALUE, &[&(target.first + index as u16).to_le_bytes(), value]);
    post(Event::Sent { service: service as u8, index: index as u16 });
    true
}

// GAP parameters.

pub unsafe extern "C" fn gap_callback(callback: Option<GapCallback>) {
    stack().gap = callback;
}

pub unsafe extern "C" fn classic_callback(callback: Option<ClassicCallback>) {
    stack().classic = callback;
}

/// No classic Bluetooth peer exists, so a mode change only has to be confirmed.
pub extern "C" fn set_radio_mode() -> u32 {
    post(Event::RadioMode);
    0
}

pub extern "C" fn maximum_links() -> u32 {
    1
}

pub unsafe extern "C" fn get_parameter(parameter: u32, value: *mut u8) -> u32 {
    let s = stack();
    unsafe {
        match parameter as u16 {
            0x200 => value.copy_from(s.address.as_ptr(), 6),
            0x220 => {
                let advertising = s.sets.contains(&Advertising::Active);
                *value = !s.events.is_null() as u8 | (advertising as u8) << 3;
            }
            0x233 => *value = CREDITS as u8,
            _ => {
                println!("rom: unknown GAP parameter {:#x}", parameter);
                return INVALID_PARAMETER;
            }
        }
    }
    0
}

pub unsafe extern "C" fn set_address(address: *const u8) -> u32 {
    unsafe { stack().address.as_mut_ptr().copy_from(address, 6) };
    0
}

// Extended advertising.

fn set(handle: u32) -> Option<&'static mut Advertising> {
    stack().sets.get_mut(handle as u8 as usize).filter(|set| **set != Advertising::Free)
}

pub extern "C" fn create_set() -> u32 {
    let sets = &mut stack().sets;
    match sets.iter().position(|set| *set == Advertising::Free) {
        Some(index) => {
            sets[index] = Advertising::Idle;
            index as u32
        }
        None => 0xff,
    }
}

pub extern "C" fn set_of_connection(connection: u32) -> u32 {
    let s = stack();
    if connection as u8 == CONNECTION_ID && s.connection != DISCONNECTED { s.set as u32 } else { 0xff }
}

pub unsafe extern "C" fn set_advertising_data(handle: u32, length: u32, data: *const u8) -> u32 {
    unsafe { set_data(to_host::ADVERTISING_DATA, handle, length, data) }
}

pub unsafe extern "C" fn set_scan_response(handle: u32, length: u32, data: *const u8) -> u32 {
    unsafe { set_data(to_host::SCAN_RESPONSE, handle, length, data) }
}

unsafe fn set_data(kind: u8, handle: u32, length: u32, data: *const u8) -> u32 {
    if set(handle).is_none() {
        return INVALID_PARAMETER;
    }
    let bytes: &[u8] = if data.is_null() {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(data, length as u16 as usize) }
    };
    send_frame(kind, &[&[handle as u8], bytes]);
    0
}

pub extern "C" fn configure_set(handle: u32, flags: u32) -> u32 {
    if set(handle).is_none() {
        return INVALID_PARAMETER;
    }
    post(Event::Configured { set: handle as u8, flags: flags as u8 });
    0
}

unsafe fn change_sets(count: u32, handles: *const u8, wanted: Advertising) -> u32 {
    for index in 0..count as u8 as usize {
        let handle = unsafe { *handles.add(index) };
        match set(handle as u32) {
            None => return INVALID_PARAMETER,
            Some(state) if *state == wanted => return INVALID_STATE,
            Some(state) => *state = wanted,
        }
        let active = wanted == Advertising::Active;
        // The start (1) or stop (3) step comes before the final state.
        message(0x0b, handle, if active { 1 } else { 3 }, 0);
        let cause = if active { 0 } else { TERMINATED_BY_HOST };
        message(0x0b, handle, if active { 2 } else { 0 }, cause);
        send_frame(to_host::ADVERTISING, &[&[handle, active as u8]]);
    }
    0
}

pub unsafe extern "C" fn enable_sets(count: u32, handles: *const u8) -> u32 {
    unsafe { change_sets(count, handles, Advertising::Active) }
}

pub unsafe extern "C" fn disable_sets(count: u32, handles: *const u8) -> u32 {
    unsafe { change_sets(count, handles, Advertising::Idle) }
}

// The connection.

fn linked(id: u32) -> bool {
    id as u8 == CONNECTION_ID && stack().connection != DISCONNECTED
}

pub unsafe extern "C" fn connection_by_handle(handle: u32, id: *mut u8) -> bool {
    let found = handle as u16 == CONNECTION_HANDLE && stack().connection != DISCONNECTED;
    unsafe { *id = if found { CONNECTION_ID } else { NO_CONNECTION } };
    found
}

pub extern "C" fn connection_handle(id: u32) -> u32 {
    if linked(id) { CONNECTION_HANDLE as u32 } else { 0xffff }
}

pub unsafe extern "C" fn connection_info(id: u32, info: *mut u8) -> bool {
    if !linked(id) {
        return false;
    }
    unsafe {
        *info = stack().connection;
        *info.add(1) = 2;
        info.add(2).copy_from(stack().peer.as_ptr(), 6);
        *info.add(8) = 0;
    }
    true
}

pub unsafe extern "C" fn connection_address(id: u32, address: *mut u8, kind: *mut u8) -> bool {
    if !linked(id) {
        return false;
    }
    unsafe {
        address.copy_from(stack().peer.as_ptr(), 6);
        *kind = 0;
    }
    true
}

pub unsafe extern "C" fn connection_parameter(parameter: u32, value: *mut u8, id: u32) -> u32 {
    if !linked(id) {
        return NOT_CONNECTED;
    }
    let s = stack();
    let half = |number: u16| unsafe { value.cast::<u16>().write_unaligned(number) };
    match parameter as u16 {
        0x270 => unsafe { value.copy_from(s.peer.as_ptr(), 6) },
        0x271 | 0x276 => unsafe { *value = 0 },
        0x272 => half(s.interval),
        0x273 => half(s.latency),
        0x274 => half(s.timeout),
        0x275 => half(s.mtu),
        0x277 | 0x278 => unsafe { *value = 2 },
        0x27b => half(CONNECTION_HANDLE),
        _ => {
            println!("rom: unknown connection parameter {:#x}", parameter);
            return INVALID_PARAMETER;
        }
    }
    0
}

pub extern "C" fn disconnect(id: u32) -> u32 {
    if !linked(id) {
        return NOT_CONNECTED;
    }
    message(2, CONNECTION_ID, DISCONNECTING, 0);
    disconnected(TERMINATED_BY_HOST);
    0
}

pub extern "C" fn update_connection(
    id: u32, _minimum: u32, maximum: u32, latency: u32, timeout: u32,
) -> u32 {
    if !linked(id) {
        return NOT_CONNECTED;
    }
    let s = stack();
    s.interval = maximum as u16;
    s.latency = latency as u16;
    s.timeout = timeout as u16;
    message(3, CONNECTION_ID, 0, 0);
    0
}

/// Accepts a request that has no effect on the simulated link.
pub extern "C" fn accept_link_request(id: u32) -> u32 {
    if linked(id) { 0 } else { NOT_CONNECTED }
}

const _: () = assert!(size_of::<Attribute>() == 28);

/// Kind 1 is a static address, whose two top bits are set.
pub unsafe extern "C" fn random_address(address: *mut u8, kind: u32) {
    unsafe {
        for index in 0..6 {
            address.add(index).write(crate::platform::random(255) as u8);
        }
        if kind == 1 {
            *address.add(5) |= 0xc0;
        }
    }
}

/// The fields of the ROM's link record that the application reads.
#[repr(C)]
pub struct Link {
    unknown: [u8; 0x13],
    peer: [u8; 6],
    peer_kind: u8,
    rest: [u8; 0x66],
}

pub extern "C" fn link_record(handle: u32) -> *const Link {
    static mut LINK: MaybeUninit<Link> = MaybeUninit::uninit();
    let s = stack();
    if handle as u16 != CONNECTION_HANDLE || s.connection == DISCONNECTED {
        return core::ptr::null();
    }
    let link = Link { unknown: [0; 0x13], peer: s.peer, peer_kind: 0, rest: [0; 0x66] };
    unsafe { (*(&raw mut LINK)).write(link) }
}

/// Peer address, address kind, bearer kind, state and MTU.
#[repr(C)]
pub struct Channel {
    peer: [u8; 6],
    peer_kind: u8,
    bearer: u8,
    state: u8,
    mtu: u16,
}

pub unsafe extern "C" fn channel_info(handle: u32, channel: u32, info: *mut Channel) -> bool {
    let s = stack();
    let state = s.connection;
    if handle as u16 != CONNECTION_HANDLE || channel as u16 != CHANNEL || state == DISCONNECTED {
        return false;
    }
    unsafe { info.write(Channel { peer: s.peer, peer_kind: 0, bearer: 0, state, mtu: s.mtu }) };
    true
}
