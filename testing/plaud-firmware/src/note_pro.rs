//! Puts the application of the V67585 update on the board. The update contains
//! no ROM, so the board gets one from `rom/`.
//!
//! The offsets are those of this one file, which its hash identifies.

use std::{collections::BTreeSet, fmt::Write, fs, path::Path, time::Duration};

use sha2::{Digest, Sha256};

use crate::{channel::Channel, renode::Renode};

const IMAGE_BYTES: u64 = 7_641_888;
const IMAGE_SHA256: &str = "3edbafceb83f395bd202a13530b3ebbac2f41da7b03b58db1ac6377a01a6569c";

const BOARD: &str = include_str!("note_pro/board.repl");
const PERIPHERALS: &[&str] = &[
    include_str!("note_pro/audio.cs"),
    include_str!("note_pro/counter.cs"),
    include_str!("note_pro/display.cs"),
    include_str!("note_pro/dma.cs"),
    include_str!("note_pro/gpio.cs"),
    include_str!("note_pro/i2c.cs"),
    include_str!("note_pro/link.cs"),
    include_str!("note_pro/power.cs"),
    include_str!("note_pro/registers.cs"),
    include_str!("note_pro/storage.cs"),
    include_str!("note_pro/timer.cs"),
];
/// `rom/build.sh` builds it from `rom/`.
const ROM: &[u8] = include_bytes!("note_pro/rom.thumb");
const ROM_ADDRESS: u32 = 0x0080_0000;
/// The ROM reads the addresses of the vector table and of both bank headers here.
const BOOT_WORDS: u32 = 0x007f_fff0;
/// The size of the storage, in blocks of 512 bytes.
pub(crate) const CARD_BLOCKS: u64 = 122_142_720;
const COMPILE_LIMIT: Duration = Duration::from_secs(60);

/// The functions of the application that store the serial number and the owner state.
pub(crate) const PROVISIONING: [u32; 2] = [0x0210_f3f9, 0x0210_f707];

/// One record of 12 bytes for each component of the first bank: its address in
/// the flash, its length, and something unknown.
const TABLE: std::ops::Range<usize> = 0xa8..0x1a4;
const RECORD: usize = 12;
/// What comes before the contents of each component in the file.
const COMPONENT_HEADER: usize = 0x200;
const APPLICATION: usize = 3;
/// The header of the second bank.
const SPARE_HEADER: usize = 11;
/// The application ends with its vector table and what it copies to the RAM.
const VECTORS_FROM_END: usize = 0x370 + 0x2148 + 0x36fc;

struct Component {
    file: usize,
    address: usize,
    size: usize,
}

fn sha256(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .fold(String::new(), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

/// Reads the file if it is the one that the board can run.
fn read_image(path: &Path) -> Result<Vec<u8>, String> {
    let unusable = |reason: String| {
        format!(
            "{} is not the V67585 update: {reason}. See docs/plaud/firmware.md.",
            path.display()
        )
    };
    let metadata = fs::metadata(path).map_err(|error| unusable(error.to_string()))?;
    if !metadata.is_file() {
        return Err(unusable("it is not a regular file".into()));
    }
    if metadata.len() != IMAGE_BYTES {
        let length = metadata.len();
        return Err(unusable(format!(
            "it has {length} bytes instead of {IMAGE_BYTES}"
        )));
    }
    let image = fs::read(path).map_err(|error| unusable(error.to_string()))?;
    let hash = sha256(&image);
    if hash != IMAGE_SHA256 {
        return Err(unusable(format!("its SHA-256 is {hash}")));
    }
    Ok(image)
}

fn components(image: &[u8]) -> Vec<Component> {
    let mut start = TABLE.end;
    let records = image[TABLE].as_chunks::<RECORD>().0;
    records
        .iter()
        .map(|record| {
            let [a, b, c, d, e, f, g, h, ..] = *record;
            let length = u32::from_le_bytes([e, f, g, h]) as usize;
            let component = Component {
                file: start + COMPONENT_HEADER,
                address: u32::from_le_bytes([a, b, c, d]) as usize,
                size: length - COMPONENT_HEADER,
            };
            start += length;
            component
        })
        .collect()
}

/// Prepares the board, starts its processor, and connects it to this process.
/// Without a `card`, the storage goes away with the board.
pub(crate) fn boot(path: &Path, card: Option<&Path>) -> Result<(Renode, Channel), String> {
    let image = read_image(path)?;
    let mut renode = Renode::start()?;
    let card = match card {
        Some(card) => std::path::absolute(card),
        None => Ok(renode.directory.path().join("card")),
    };
    let card = card.map_err(|error| format!("Could not use the card file. {error}"))?;
    let card = card
        .to_str()
        .filter(|path| !path.contains(['"', '\\']))
        .ok_or("The path of the card file has characters that Renode cannot read.")?;

    renode.stage("peripherals.cs", merge(PERIPHERALS).as_bytes())?;
    renode.command_within("include @peripherals.cs", COMPILE_LIMIT)?;
    let board = BOARD
        .replace("CARD_PATH", card)
        .replace("CARD_BLOCKS", &CARD_BLOCKS.to_string());
    renode.stage("board.repl", board.as_bytes())?;
    renode.command("mach create")?;
    renode.command("machine LoadPlatformDescription @board.repl")?;

    let components = components(&image);
    renode.stage("image", &image)?;
    for Component {
        file,
        address,
        size,
    } in &components
    {
        renode.command(&format!(
            "sysbus LoadBinary @image {address:#x} sysbus.cpu {file:#x} {size:#x}"
        ))?;
    }
    // A killed process cannot clean up, so the copy goes away as soon as the board holds it.
    fs::remove_file(renode.directory.path().join("image"))
        .map_err(|error| format!("Could not remove the staged copy. {error}"))?;
    renode.stage("rom", ROM)?;
    renode.command(&format!("sysbus LoadBinary @rom {ROM_ADDRESS:#x}"))?;
    let application = &components[APPLICATION];
    let words = [
        application.address + application.size - VECTORS_FROM_END,
        components[0].address,
        components[SPARE_HEADER].address,
    ];
    for (word, address) in words.into_iter().zip((BOOT_WORDS..).step_by(4)) {
        renode.command(&format!("sysbus WriteDoubleWord {address:#x} {word:#x}"))?;
    }

    let channel =
        Channel::open(|port, token| renode.command(&format!("link Connect {port} \"{token}\"")))?;
    // The application probes registers that no peripheral answers, which only warns.
    renode.command("logLevel 3")?;
    start(&mut renode)?;
    Ok((renode, channel))
}

fn start(renode: &mut Renode) -> Result<(), String> {
    renode.command(&format!("cpu VectorTableOffset {ROM_ADDRESS:#x}"))?;
    renode.command("start")
}

/// Resets the processor. The flash and the storage keep their contents.
pub(crate) fn restart(renode: &mut Renode) -> Result<(), String> {
    renode.command("pause")?;
    renode.command("machine Reset")?;
    start(renode)
}

/// Stops the processor or lets it go on, while the rest of the board runs.
pub(crate) fn set_halted(renode: &mut Renode, halted: bool) -> Result<(), String> {
    renode.command("pause")?;
    renode.command(&format!("cpu IsHalted {halted}"))?;
    renode.command("start")
}

/// Joins C# files into one, because Renode compiles each file on its own.
fn merge(files: &[&str]) -> String {
    let lines = || files.iter().flat_map(|file| file.lines());
    let is_import = |line: &&str| line.starts_with("using ");
    let imports: BTreeSet<_> = lines().filter(is_import).collect();
    let code = lines().filter(|line| !is_import(line));
    imports
        .into_iter()
        .chain(code)
        .flat_map(|line| [line, "\n"])
        .collect()
}
