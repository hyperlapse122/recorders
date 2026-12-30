//! What an emulator relies on, without the driver.

#![allow(clippy::unwrap_used)] // clippy.toml only covers functions with #[test].

use std::{io, time::Duration};

use genspark_simulator::{AccessPoint, Action, Entry, Note, Options, Stored, tone};

/// The IV 10 11 .. 1f and the test app key, encrypted by OpenSSL with the test
/// AES key.
const KEY: &[u8] = b"*APP#appkey#\x10\x11\x12\x13\x14\x15\x16\x17\x18\x19\x1a\x1b\x1c\x1d\x1e\x1f\
    \xeb\x9e\x5b\xa4\x1b\x90\x2d\xb8\x25\x29\x82\xaa\x1a\x23\xf4\xbe#";

fn no_wifi() -> io::Result<AccessPoint> {
    Err(io::ErrorKind::Unsupported.into())
}

fn ask(note: &mut Note, command: &[u8]) -> Vec<Vec<u8>> {
    note.write(command, no_wifi);
    std::iter::from_fn(|| note.next_notification()).collect()
}

fn approved(options: Options) -> Note {
    let mut note = Note::new(options);
    assert!(note.connect());
    assert_eq!(ask(&mut note, KEY), [b"*DEV#appkey#0#"]);
    note
}

const fn seconds(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

#[test]
fn a_link_without_the_right_key_ends_after_twenty_seconds() {
    let mut note = Note::new(Options::default());
    assert!(note.connect());
    assert!(!note.connect());
    assert!(ask(&mut note, b"*APP#getlist#").is_empty());
    let mut wrong = KEY.to_vec();
    wrong[20] ^= 1;
    assert_eq!(ask(&mut note, &wrong), [b"*DEV#appkey#1#"]);
    note.advance(seconds(19));
    assert!(note.is_connected());
    note.advance(seconds(20));
    assert!(!note.is_connected());

    let mut note = approved(Options::default());
    note.advance(seconds(100));
    assert!(note.is_connected());
}

#[test]
fn a_button_press_that_nobody_repeats_counts_after_a_second() {
    let mut note = approved(Options::default());
    note.press(Action::Start);
    assert_eq!(note.next_notification().unwrap(), b"*DEV#devrec#1#0#0#");
    note.advance(Duration::from_millis(999));
    assert_eq!(note.active_file(), None);
    note.advance(seconds(1));
    assert_eq!(note.active_file(), Some("REC00001.raw"));

    // Every 40 ms, two packets of 20 ms arrive, and the file has the same.
    note.advance(Duration::from_millis(1080));
    let live = [b"*DEV#stream#80#40#", &tone(2)[..]].concat();
    assert_eq!(note.next_notification().unwrap(), live);
    assert_ne!(note.next_notification().unwrap(), live);
    note.disconnect();
    note.press(Action::Stop);
    assert_eq!(note.files()[0].bytes[..], tone(4)[..]);
}

#[test]
fn without_an_owner_it_does_not_record() {
    let mut note = approved(Options {
        registered: false,
        ..Options::default()
    });
    assert!(ask(&mut note, b"*APP#record#1#0#1#").is_empty());
    assert_eq!(ask(&mut note, b"*APP#bound#1#"), [b"*DEV#bound#0#1#"]);
    assert_eq!(ask(&mut note, b"*APP#record#1#0#1#").len(), 1);
    assert_eq!(note.advertisement(), None);
    note.disconnect();
    assert_eq!(note.advertisement().unwrap()[15], 0x40);
}

#[test]
fn a_file_number_belongs_to_the_last_listing() {
    let mut note = approved(Options {
        recordings: vec![Stored::tone("one", 1), Stored::tone("two", 2)],
        ..Options::default()
    });
    let request = b"*APP#opusfile#0#0#1#0#0#";
    assert!(ask(&mut note, request).is_empty());
    ask(&mut note, b"*APP#getlist#");
    note.files_mut().remove(0);
    let answer = ask(&mut note, request).concat();
    assert!(answer.starts_with(b"*DEV#opusfile#0#1#1#40#"), "{answer:?}");
    ask(&mut note, b"*APP#getlist#");
    let answer = ask(&mut note, request).concat();
    assert!(answer.starts_with(b"*DEV#opusfile#0#1#1#80#"), "{answer:?}");
    assert!(
        note.log()
            .any(|entry| *entry == Entry::Command("getlist".into()))
    );
}
