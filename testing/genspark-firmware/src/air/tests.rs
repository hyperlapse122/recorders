use std::net::TcpListener;

use futures_lite::future::block_on;

use super::*;

/// The emulator's end of the socket.
struct Emulator(TcpStream);

impl Emulator {
    fn send(&mut self, kind: u8, payload: &[u8]) {
        self.0.write_all(&frame(kind, payload)).unwrap();
    }

    fn time(&mut self, ms: u64) {
        self.send(TIME, &(ms * 1000).to_le_bytes());
    }

    fn next(&mut self) -> Vec<u8> {
        frame_from(&mut self.0).unwrap()
    }
}

fn pair() -> (Air, Emulator) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let air = Air::open(listener.local_addr().unwrap().port()).unwrap();
    (air, Emulator(listener.accept().unwrap().0))
}

fn connected() -> (Link, Emulator) {
    let (air, mut emulator) = pair();
    emulator.send(ADVERTISEMENT, &[0x40, 6, 6, 5, 4, 3, 2, 1]);
    block_on(air.until(|state| state.heard.address().map(drop)));
    let link = air.connect().unwrap();
    let request = emulator.next();
    assert_eq!(request[..3], [CONNECT_REQUEST, 0xc5, 34]);
    assert_eq!(request[9..15], [6, 5, 4, 3, 2, 1]);
    (link, emulator)
}

#[test]
fn board_time_is_never_faster_than_real_time() {
    let (air, mut emulator) = pair();
    let started = Instant::now();
    let emulated = thread::spawn(move || {
        for tick in 1..=20 {
            emulator.time(tick * 10);
            assert_eq!(emulator.next(), [TIME]);
        }
        emulator
    });
    block_on(air.sleep_until(Duration::from_millis(195)));
    assert_eq!(air.now(), Duration::from_millis(200));
    // The first tick needs no wait, and the last one is still on its way.
    assert!(started.elapsed() >= Duration::from_millis(180));
    emulated.join().unwrap();
}

#[test]
fn the_board_stands_still_until_a_message_is_read() {
    let (link, mut emulator) = connected();
    emulator.send(DATA, &[START, 5, 1, 0, 4, 0, 9]);
    emulator.time(10);
    let limit = Some(Duration::from_millis(100));
    emulator.0.set_read_timeout(limit).unwrap();
    assert!(frame_from(&mut emulator.0).is_err());
    assert_eq!(block_on(link.receive()), Ok(vec![9]));
    emulator.0.set_read_timeout(None).unwrap();
    assert_eq!(emulator.next(), [TIME]);
}

#[test]
fn an_unread_message_of_a_closed_link_does_not_stop_the_board() {
    let (link, mut emulator) = connected();
    emulator.send(DATA, &[START, 5, 1, 0, 4, 0, 9]);
    emulator.time(10);
    drop(link);
    assert_eq!(emulator.next(), [DATA, CONTROL, 2, TERMINATE, 0x13]);
    assert_eq!(emulator.next(), [TIME]);
}

#[test]
fn messages_are_split_and_joined_at_the_agreed_length() {
    let (link, mut emulator) = connected();
    let long = [7; 60];
    link.send(&long).unwrap();
    for (kind, size) in [(START, 27), (CONTINUATION, 27), (CONTINUATION, 10)] {
        assert_eq!(emulator.next()[..3], [DATA, kind, size]);
    }

    let update = [0x14, 60, 0, 0, 1, 60, 0, 0, 1];
    emulator.send(DATA, &[&[CONTROL, 9][..], &update].concat());
    assert_eq!(emulator.next()[..5], [DATA, CONTROL, 9, 0x15, 251]);
    link.send(&long).unwrap();
    assert_eq!(emulator.next()[..3], [DATA, START, 60]);
    assert_eq!(emulator.next()[..3], [DATA, CONTINUATION, 4]);

    emulator.send(DATA, &[START, 5, 3, 0, 4, 0, 1]);
    emulator.send(DATA, &[CONTINUATION, 2, 2, 3]);
    // What arrived before the end can still be read.
    emulator.send(OVER, &[]);
    assert_eq!(block_on(link.receive()), Ok(vec![1, 2, 3]));
    assert_eq!(block_on(link.receive()), Err(PlatformError::Disconnected));
    assert_eq!(link.send(&[1]), Err(PlatformError::Disconnected));
}

#[test]
fn a_firmware_that_hangs_up_or_vanishes_ends_every_wait() {
    let (link, mut emulator) = connected();
    emulator.send(DATA, &[CONTROL, 2, TERMINATE, 0x13]);
    assert_eq!(block_on(link.receive()), Err(PlatformError::Disconnected));
    drop(emulator);
    let deadline = link.air.now() + Duration::from_millis(20);
    block_on(link.air.sleep_until(deadline));
    assert!(link.air.now() >= deadline);
}

#[test]
fn requests_for_pairing_and_unknown_features_are_refused() {
    let (_link, mut emulator) = connected();
    emulator.send(DATA, &[START, 6, 2, 0, 6, 0, 0x0b, 0x01]);
    assert_eq!(emulator.next(), [DATA, START, 6, 2, 0, 6, 0, 5, 5]);
    emulator.send(DATA, &[CONTROL, 1, 0x7e]);
    assert_eq!(emulator.next(), [DATA, CONTROL, 2, 0x07, 0x7e]);
}
