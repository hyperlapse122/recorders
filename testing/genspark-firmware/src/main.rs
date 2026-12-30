//! Runs a SecondBrain Note firmware image in Renode from the command line.

use std::{path::PathBuf, process::ExitCode};

use clap::{Arg, ArgAction, Command, value_parser};
use genspark_firmware::{Firmware, Run};

const GUIDE: &str = "docs/genspark/firmware.md";

fn path(name: &'static str, help: &'static str) -> Arg {
    Arg::new(name)
        .long(name)
        .value_name("PATH")
        .value_parser(value_parser!(PathBuf))
        .help(help)
}

fn flag(name: &'static str, help: &'static str) -> Arg {
    Arg::new(name)
        .long(name)
        .action(ArgAction::SetTrue)
        .help(help)
}

fn key(text: &str) -> Result<u16, String> {
    let digits = text.strip_prefix("0x").unwrap_or(text);
    u16::from_str_radix(digits, 16).map_err(|_| "expected 1 to 4 hexadecimal digits".into())
}

fn main() -> ExitCode {
    let mut args = Command::new("genspark-firmware")
        .about("Run a local SecondBrain Note firmware image, unmodified, in Renode.")
        .after_help(format!(
            "Example: genspark-firmware --image note.bin --rom rom.bin --key <HEX> --card card.img --registered --record\n\
             See {GUIDE} for the required files and what the model covers."
        ))
        .arg_required_else_help(true)
        .arg(path("image", "Firmware update image. It is never changed").short('i').required(true))
        .arg(path("rom", "Mask ROM of the JL701N chip, 128 KiB").required(true))
        .arg(
            Arg::new("key")
                .long("key")
                .value_name("HEX")
                .value_parser(key)
                .help("Chip key of the flash scrambler, 16 bits")
                .required(true),
        )
        .arg(path("card", "Raw exFAT image for the storage chip. Recordings are written to it"))
        .arg(flag("registered", "Start as a recorder that has an owner. Recording needs it"))
        .arg(
            flag("record", "Boot, make a short recording of a test tone, then exit")
                .conflicts_with("script"),
        )
        .arg(
            Arg::new("radio")
                .long("radio")
                .value_name("PORT")
                .value_parser(value_parser!(u16).range(1..))
                .conflicts_with_all(["script", "record"])
                .help("Boot, then let a genspark_firmware::Central connect through this loopback port"),
        )
        .arg(path("script", "Run a Renode script after setup, then exit. Without it the monitor stays open"))
        .get_matches();

    let run = if let Some(script) = args.remove_one("script") {
        Run::Script(script)
    } else if let Some(port) = args.remove_one("radio") {
        Run::Radio(port)
    } else if args.get_flag("record") {
        Run::Record
    } else {
        Run::Monitor
    };
    let firmware = Firmware {
        image: args.remove_one("image").expect("required image"),
        rom: args.remove_one("rom").expect("required ROM"),
        key: args.remove_one("key").expect("required key"),
        card: args.remove_one("card"),
        registered: args.get_flag("registered"),
        renode: "renode".into(),
    };
    match firmware.run(&run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error} See {GUIDE}.");
            ExitCode::FAILURE
        }
    }
}
