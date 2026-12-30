//! Runs the board in Renode with a program of our own in place of the firmware.
//! Ignored by default, because it needs Renode.

#![allow(clippy::unwrap_used)] // clippy.toml only covers functions with #[test].

mod common;

use std::{fs, path::Path, sync::Arc, time::Duration};

use common::{client, guest, peer};
use futures_lite::future::block_on;
use genspark_firmware::{Central, Firmware, FirmwareError, Run};
use genspark_simulator::{Note, Options, Stored, TEST_AES_KEY_HEX, TEST_APP_KEY};
use recorders_core::{IfUnregistered, Recording, Status};

const KEY: u16 = 0x1234;

fn firmware(directory: &Path, image: &[u8]) -> Firmware {
    let write = |name: &str, content: &[u8]| {
        let path = directory.join(name);
        fs::write(&path, content).unwrap();
        path
    };
    Firmware {
        image: write("image", image),
        rom: write("rom", &[0; 0x2_0000]),
        key: KEY,
        card: Some(write("card", &[0; 0x1_0000])),
        registered: true,
        renode: "renode".into(),
    }
}

/// A wrong chip key has this effect too.
#[test]
#[ignore = "needs Renode"]
fn a_script_runs_on_the_board_and_a_stopped_core_fails_it() {
    let directory = tempfile::tempdir().unwrap();
    let script = directory.path().join("script");
    fs::write(&script, "emulation RunFor \"0.1\"\nsysbus.cpu Fault\n").unwrap();
    let run = Run::Script(script);
    firmware(directory.path(), &guest::idle(KEY))
        .run(&run)
        .unwrap();
    let result = firmware(directory.path(), &guest::broken(KEY)).run(&run);
    let Err(FirmwareError::Renode(status)) = result else {
        panic!("{result:?}")
    };
    assert_eq!(status.code(), Some(3));
}

fn options() -> Options {
    Options {
        recordings: vec![Stored::tone("one.raw", 100)],
        ..Options::default()
    }
}

/// The conversation that the program on the board has answers for.
async fn talk(central: Arc<Central>) -> (Status, Vec<Recording>) {
    let client = client(&central, TEST_APP_KEY.into(), TEST_AES_KEY_HEX.into());
    let found = client.discover(Duration::from_secs(10)).await.unwrap();
    let recorder = client.connect(found[0].clone(), IfUnregistered::Fail).await;
    let recorder = recorder.unwrap();
    let status = recorder.status().await.unwrap();
    let recordings = recorder.recordings().await.unwrap();
    recorder.disconnect().await;
    (status, recordings)
}

#[test]
#[ignore = "needs Renode"]
fn the_driver_talks_to_a_program_on_the_board() {
    let (peer, central) = peer::Peer::start(options(), 27);
    let expected = block_on(talk(central));
    assert_eq!(expected.1.len(), 1);

    let advertising = peer::advertising(&Note::new(options())).unwrap();
    let image = guest::recorder(&advertising, &peer.sent(), KEY);
    let directory = tempfile::tempdir().unwrap();
    let board = firmware(directory.path(), &image).start().unwrap();
    let talked = block_on(talk(board.central()));
    assert_eq!(talked, expected, "{}", board.log());
}
