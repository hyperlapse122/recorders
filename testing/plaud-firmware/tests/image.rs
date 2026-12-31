//! What happens before Renode starts.

use std::{fs, path::Path};

use futures_lite::future::block_on;
use plaud_firmware::{Board, Options};

fn rejected(path: &Path, options: Options) -> String {
    block_on(Board::boot(path, options))
        .err()
        .expect("a rejection")
}

#[test]
fn only_the_known_update_runs() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("update.bin");
    let error = |path: &Path| rejected(path, Options::default());
    assert!(error(&path).contains("update.bin"));
    assert!(error(directory.path()).contains("not a regular file"));
    fs::write(&path, b"abc").unwrap();
    assert!(error(&path).contains("3 bytes"));

    let file = fs::File::create(&path).unwrap();
    file.set_len(7_641_888).unwrap();
    let zeros = error(&path);
    assert!(zeros.contains("SHA-256"), "{zeros}");
    assert!(zeros.contains("docs/plaud/firmware.md"), "{zeros}");
}

#[test]
fn a_serial_number_is_one_of_a_note_pro() {
    for serial in [
        "",
        "8800000000000001",
        "881000000000001",
        "881000000000000g",
    ] {
        let options = Options {
            serial: serial.into(),
            ..Options::default()
        };
        let error = rejected(Path::new("missing"), options);
        assert!(error.contains("starts with 881"), "{error}");
    }
}
