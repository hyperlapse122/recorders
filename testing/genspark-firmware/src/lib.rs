//! Runs a SecondBrain Note firmware image, unmodified, in Renode, and connects
//! `recorders-core` to it. The image, the mask ROM, and the chip key are not in
//! this repository. See `docs/genspark/firmware.md`.

mod advertiser;
mod air;
mod board;
mod central;
mod link_layer;

pub use board::Board;
pub use central::Central;

use std::{
    ffi::OsString,
    fmt, fs,
    io::{self, Read},
    path::{Component, Path, PathBuf, Prefix},
    process::{Command, ExitStatus, Stdio},
};

const CPU: &str = include_str!("../renode/cpu.cs");
const ISA_EXEC: &str = include_str!("../renode/isa-exec.txt");
const ISA_TABLE: &str = include_str!("../renode/isa-table.txt");
const PERIPHERALS: &str = include_str!("../renode/peripherals.cs");
const RADIO: &str = include_str!("../renode/radio.cs");
const PLATFORM: &str = include_str!("../renode/br28.repl");
/// Presses the button to boot, record and stop. Needs a card.
const RECORD: &str = include_str!("../renode/record.resc");
/// Presses the button to boot and leaves the recorder running.
const RADIO_ON: &str = include_str!("../renode/radio.resc");
/// A press for the monitor of a running recorder.
const PRESS: &str = include_str!("../renode/press.resc");

/// The transport header in front of the scrambled application: `<<`, SKU, vendor, hardware, version, `>>`.
const HEADER: u64 = 0x14;
const HEADER_START: &[u8] = b"<<602GSPK";
/// Flash between the application's offset and the settings area.
const APPLICATION: u64 = 0x1f_c000 - 0x1_0000;
const ROM: u64 = 0x2_0000;

/// A file that the user supplies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// The manufacturer's update image.
    Image,
    /// The mask ROM of the chip.
    Rom,
    /// The contents of the storage chip.
    Card,
    /// Commands for the Renode monitor.
    Script,
}

impl fmt::Display for Input {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Image => "firmware image",
            Self::Rom => "mask ROM",
            Self::Card => "card image",
            Self::Script => "Renode script",
        })
    }
}

/// Why the emulator did not run. No message shows a path.
#[derive(Debug, thiserror::Error)]
#[allow(missing_docs)] // The messages say it.
pub enum FirmwareError {
    #[error("The {0} path is empty. Pass a local file.")]
    PathRequired(Input),
    #[error("The {0} path is a URL or network path. Pass a file on local disk.")]
    NonLocalPath(Input),
    #[error("The {0} file was not found. Check the path.")]
    NotFound(Input),
    #[error("Cannot read the {0} file. Check the path and its permissions.")]
    Unreadable(Input, #[source] io::Error),
    #[error("The {0} path must point to a regular file.")]
    NotAFile(Input),
    #[error("The {0} file is empty. Check your local copy.")]
    Empty(Input),
    #[error("Renode cannot read the {0} path. Use a path without quotation marks.")]
    UnsupportedPath(Input),
    #[error(
        "The firmware image header does not name SKU 602. Pass an update image for the SecondBrain Note."
    )]
    ImageHeader,
    #[error("The firmware image has {0} bytes, which does not fit the application area.")]
    ImageSize(u64),
    #[error("The mask ROM file has {0} bytes. The JL701N mask ROM has {ROM} bytes.")]
    RomSize(u64),
    #[error("The card image has {0} bytes. Its size must be a multiple of 512.")]
    CardSize(u64),
    #[error("A recording needs a card. Add --card.")]
    CardRequired,
    #[error("Renode was not found. Install Renode and add it to PATH.")]
    RenodeNotFound,
    #[error("Cannot start Renode.")]
    Launch(#[source] io::Error),
    #[error("Renode stopped with {0}.")]
    Renode(ExitStatus),
    /// Holds what Renode printed.
    #[error("Renode did not open the radio. It printed:\n{0}")]
    NoRadio(String),
}

/// What to do after the board is ready.
#[derive(Clone, Debug, Default)]
pub enum Run {
    /// Leave the Renode monitor open with the board paused.
    #[default]
    Monitor,
    /// Boot, keep running, and let a [`Central`] connect through this loopback
    /// port. The monitor stays open.
    Radio(u16),
    /// Boot, record for a few seconds, stop, then exit.
    Record,
    /// Run the user's Renode script, then exit.
    Script(PathBuf),
}

/// The inputs of an emulator. Renode writes only to `card`.
#[derive(Clone, Debug)]
pub struct Firmware {
    /// The update image, as downloaded.
    pub image: PathBuf,
    /// The mask ROM of the JL701N chip.
    pub rom: PathBuf,
    /// The chip key of the flash scrambler.
    pub key: u16,
    /// The raw exFAT image of the storage chip.
    pub card: Option<PathBuf>,
    /// Start with the settings of a recorder in use: its name, and that it has an owner.
    pub registered: bool,
    /// The Renode command.
    pub renode: OsString,
}

impl Firmware {
    /// Checks the inputs and runs Renode in the foreground until it exits.
    pub fn run(&self, run: &Run) -> Result<(), FirmwareError> {
        let files = tempfile::tempdir().map_err(FirmwareError::Launch)?;
        let mut command = self.command(run, files.path())?;
        if matches!(run, Run::Record | Run::Script(_)) {
            command.stdin(Stdio::null());
        }
        let status = command.status().map_err(launch)?;
        if status.success() {
            Ok(())
        } else {
            Err(FirmwareError::Renode(status))
        }
    }

    /// Starts Renode in the background, boots the recorder, and connects a
    /// [`Central`] to it.
    pub fn start(&self) -> Result<Board, FirmwareError> {
        Board::start(self)
    }

    /// Writes the board into `files` and prepares the command that runs it there.
    fn command(&self, run: &Run, files: &Path) -> Result<Command, FirmwareError> {
        let write = |name: &str, content: &[u8]| {
            fs::write(files.join(name), content).map_err(FirmwareError::Launch)
        };
        let start = self.start_script(run, &files.join("settings.bin"))?;
        let commands = match run {
            Run::Monitor => "include @start.resc",
            Run::Radio(_) => {
                write("radio.resc", RADIO_ON.as_bytes())?;
                write("press.resc", PRESS.as_bytes())?;
                "include @start.resc; include @radio.resc"
            }
            Run::Record | Run::Script(_) => {
                let script = match run {
                    Run::Script(path) => {
                        check(Input::Script, path)?;
                        fs::read(path)
                            .map_err(|error| FirmwareError::Unreadable(Input::Script, error))?
                    }
                    _ => RECORD.into(),
                };
                write("script.resc", &script)?;
                "include @start.resc; include @script.resc; sysbus.cpu ExitIfStopped; quit"
            }
        };
        write("br28.cs", board_source().as_bytes())?;
        write("br28.repl", PLATFORM.as_bytes())?;
        write("start.resc", start.as_bytes())?;
        if self.registered {
            write("settings.bin", &registered_settings())?;
        }
        let mut command = Command::new(&self.renode);
        command
            .args(["--console", "--disable-gui", "--plain", "-e", commands])
            .current_dir(files);
        Ok(command)
    }

    fn start_script(&self, run: &Run, settings: &Path) -> Result<String, FirmwareError> {
        let size = check(Input::Image, &self.image)?;
        if !(HEADER + 0x100..=HEADER + APPLICATION).contains(&size) {
            return Err(FirmwareError::ImageSize(size));
        }
        let mut start = [0; HEADER_START.len()];
        fs::File::open(&self.image)
            .and_then(|mut image| image.read_exact(&mut start))
            .map_err(|error| FirmwareError::Unreadable(Input::Image, error))?;
        if start != HEADER_START {
            return Err(FirmwareError::ImageHeader);
        }
        let size = check(Input::Rom, &self.rom)?;
        if size != ROM {
            return Err(FirmwareError::RomSize(size));
        }
        let mut card = String::new();
        if let Some(path) = &self.card {
            let size = check(Input::Card, path)?;
            if size % 512 != 0 {
                return Err(FirmwareError::CardSize(size));
            }
            card = format!("sysbus.sfr CardFile {}\n", quoted(Input::Card, path)?);
        } else if matches!(run, Run::Record) {
            return Err(FirmwareError::CardRequired);
        }
        let settings = if self.registered {
            let path = settings.to_string_lossy().replace('\\', "/");
            format!("sysbus.sfr LoadSettings \"{path}\"\n")
        } else {
            String::new()
        };
        let radio = match run {
            Run::Radio(port) => format!("sysbus.radio Port {port}\n"),
            _ => String::new(),
        };
        // The encoder needs about this speed to keep up with the microphone. Pin PB1 low is a pressed button.
        Ok(format!(
            "include @br28.cs\n\
             mach create \"note\"\n\
             machine LoadPlatformDescription @br28.repl\n\
             sysbus.cpu LoadImages {} {} {:#x}\n\
             sysbus.cpu PC 0x6000100\n\
             sysbus.cpu PerformanceInMips 300\n\
             sysbus.cpu1 PerformanceInMips 300\n\
             emulation SetGlobalQuantum \"0.0005\"\n\
             emulation SetGlobalSerialExecution true\n\
             {settings}{card}{radio}",
            quoted(Input::Image, &self.image)?,
            quoted(Input::Rom, &self.rom)?,
            self.key,
        ))
    }
}

fn launch(error: io::Error) -> FirmwareError {
    match error.kind() {
        io::ErrorKind::NotFound => FirmwareError::RenodeNotFound,
        _ => FirmwareError::Launch(error),
    }
}

fn board_source() -> String {
    CPU.replace("//EXEC\n", ISA_EXEC)
        .replace("//TABLE\n", ISA_TABLE)
        .replace("//SFR\n", PERIPHERALS)
        .replace("//RADIO\n", RADIO)
}

/// A settings area with the two records that a recorder in use has. Item 0x95 marks it as
/// registered. Item 0x96 is the Bluetooth name, which the firmware itself writes on a factory reset.
fn registered_settings() -> Vec<u8> {
    let mut area = vec![0x5a, 0x5a, 0x5a, 0xff];
    for (item, value) in [(0x95u16, &[1u8][..]), (0x96, b"SecondBrain Note\0\0")] {
        area.extend([
            crc16(value) as u8,
            item as u8,
            (value.len() as u8 & 0xf) << 4 | (item >> 8) as u8,
            (value.len() >> 4) as u8,
        ]);
        area.extend(value);
    }
    area.resize(0x2000, 0xff);
    area
}

fn crc16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0, |crc, byte| {
        (0..8).fold(crc ^ u16::from(*byte) << 8, |crc, _| {
            crc << 1 ^ if crc & 0x8000 != 0 { 0x1021 } else { 0 }
        })
    })
}

/// Checks that `path` is a nonempty local file and returns its size.
fn check(input: Input, path: &Path) -> Result<u64, FirmwareError> {
    if path.as_os_str().is_empty() {
        return Err(FirmwareError::PathRequired(input));
    }
    if is_non_local_path(path) {
        return Err(FirmwareError::NonLocalPath(input));
    }
    let metadata = fs::metadata(path).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => FirmwareError::NotFound(input),
        _ => FirmwareError::Unreadable(input, error),
    })?;
    if !metadata.is_file() {
        return Err(FirmwareError::NotAFile(input));
    }
    if metadata.len() == 0 {
        return Err(FirmwareError::Empty(input));
    }
    Ok(metadata.len())
}

/// The absolute path as a Renode monitor string.
fn quoted(input: Input, path: &Path) -> Result<String, FirmwareError> {
    let path =
        std::path::absolute(path).map_err(|error| FirmwareError::Unreadable(input, error))?;
    match path.to_str() {
        Some(text) if !text.contains(['"', '\'', '\n']) => {
            Ok(format!("\"{}\"", text.replace('\\', "/")))
        }
        _ => Err(FirmwareError::UnsupportedPath(input)),
    }
}

fn is_non_local_path(path: &Path) -> bool {
    if let Some(Component::Prefix(prefix)) = path.components().next() {
        return !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_));
    }
    let text = path.as_os_str().to_string_lossy();
    text.starts_with("//")
        || text.starts_with(r"\\")
        || text.split_once("://").is_some_and(|(scheme, _)| {
            scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_board_source_contains_every_generated_part() {
        let source = board_source();
        for (file, marker) in [
            (CPU, "//EXEC\n"),
            (CPU, "//TABLE\n"),
            (CPU, "//SFR\n"),
            (PERIPHERALS, "//RADIO\n"),
        ] {
            assert_eq!(file.matches(marker).count(), 1, "{marker}");
            assert!(!source.contains(marker), "{marker}");
        }
        for part in [ISA_EXEC, ISA_TABLE, RADIO] {
            assert!(source.contains(part));
        }
    }

    #[test]
    fn the_settings_are_two_records_in_an_erased_area() {
        let area = registered_settings();
        assert_eq!(area.len(), 0x2000);
        assert_eq!(
            area[..9],
            [0x5a, 0x5a, 0x5a, 0xff, 0x21, 0x95, 0x10, 0x00, 0x01]
        );
        assert_eq!(area[10..13], [0x96, 0x20, 0x01]);
        assert_eq!(area[13..31], *b"SecondBrain Note\0\0");
        assert!(area[31..].iter().all(|byte| *byte == 0xff));
    }
}
