//! Boots a local image and controls the board from standard input.

use std::{
    fs,
    io::{BufRead, stdin},
    path::PathBuf,
    process::ExitCode,
    time::Duration,
};

use async_signal::{Signal, Signals};
use futures_channel::mpsc;
use futures_lite::{
    StreamExt,
    future::{block_on, or},
};
use lexopt::prelude::*;
use plaud_firmware::{Board, Options};
use recorders_core::Bluetooth;

const HELP: &str = "\
Boots the application of a Plaud Note Pro in Renode. See docs/plaud/firmware.md.

Usage: plaud-firmware [options] <V67585 update file>

Example: printf 'tap\\nwait 1\\nscreen home.bmp\\n' | plaud-firmware update.bin

Options:
  --serial <digits>  serial number, 16 hexadecimal digits that start with 881
  --unbound          start without an owner
  --card <path>      keep the storage in this file
  --sound <path>     Ogg Opus file for the microphones
  -h, --help         show this text
";

const COMMANDS: &str = "\
press            hold the button: start or stop a recording
tap              press the button for a moment
charge on|off    connect or remove the charger
battery <0-100>  change the battery level
restart          reset the processor
wait <seconds>   let time pass on the clock of the board
screen <path>    write the picture of the display as a BMP file
log              show the last messages
quit             stop, as the end of the input does
";

struct Arguments {
    file: PathBuf,
    sound: Option<PathBuf>,
    options: Options,
}

/// Returns `None` when the user wants help.
fn arguments() -> Result<Option<Arguments>, lexopt::Error> {
    let mut parser = lexopt::Parser::from_env();
    let (mut file, mut sound, mut options) = (None, None, Options::default());
    while let Some(argument) = parser.next()? {
        match argument {
            Long("serial") => options.serial = parser.value()?.string()?,
            Long("unbound") => options.bound = false,
            Long("card") => options.card = Some(parser.value()?.into()),
            Long("sound") => sound = Some(parser.value()?.into()),
            Short('h') | Long("help") => return Ok(None),
            Value(path) if file.is_none() => file = Some(path.into()),
            _ => return Err(argument.unexpected()),
        }
    }
    let file = file.ok_or("name the update file, or see --help")?;
    Ok(Some(Arguments {
        file,
        sound,
        options,
    }))
}

fn main() -> ExitCode {
    let arguments = match arguments() {
        Ok(Some(arguments)) => arguments,
        Ok(None) => {
            print!("{HELP}\nCommands on standard input:\n{COMMANDS}");
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(2);
        }
    };
    // Returning from here stops Renode and removes its files, so the signals
    // need a handler before the board starts.
    match block_on(or(stopped(), run(arguments))) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn stopped() -> Result<(), String> {
    let signals = [
        Signal::Int,
        #[cfg(unix)]
        Signal::Term,
    ];
    let mut signals = Signals::new(signals).map_err(|error| error.to_string())?;
    signals.next().await;
    Ok(())
}

async fn run(arguments: Arguments) -> Result<(), String> {
    let read = |path: PathBuf| {
        fs::read(&path).map_err(|error| format!("Could not read {}. {error}", path.display()))
    };
    let sound = arguments.sound.map(read).transpose()?;
    eprintln!("Starting the board. This takes about 15 seconds.");
    let board = Board::boot(&arguments.file, arguments.options).await?;
    if let Some(sound) = sound {
        board.play(&sound)?;
    }
    eprintln!("The recorder is ready. Commands:\n{COMMANDS}");

    let (sender, mut lines) = mpsc::unbounded();
    std::thread::spawn(move || {
        for line in stdin().lock().lines().map_while(Result::ok) {
            if sender.unbounded_send(line).is_err() {
                break;
            }
        }
    });
    while let Some(line) = lines.next().await {
        if line.trim() == "quit" {
            break;
        }
        if let Err(error) = execute(&board, line.trim()).await {
            if !board.is_running() {
                return Err(error);
            }
            eprintln!("error: {error}");
        }
    }
    Ok(())
}

async fn execute(board: &Board, line: &str) -> Result<(), String> {
    let (command, value) = line.split_once(' ').unwrap_or((line, ""));
    match (command, value.trim()) {
        ("", _) => Ok(()),
        ("press", "") => board.press_record(),
        ("tap", "") => board.tap_button(),
        ("charge", "on") => board.set_charging(true),
        ("charge", "off") => board.set_charging(false),
        ("battery", percent) => {
            let percent = percent.parse();
            board.set_battery(percent.map_err(|_| "a battery level is a number up to 100")?)
        }
        ("restart", "") => board.restart().await,
        ("wait", seconds) => {
            let seconds = seconds.parse();
            let duration = Duration::from_secs(seconds.map_err(|_| "name a number of seconds")?);
            let clock = board.clock();
            clock.sleep_until(clock.now() + duration).await;
            Ok(())
        }
        ("screen", path) if !path.is_empty() => {
            let screen = board.screen().ok_or("the display showed nothing yet")?;
            fs::write(path, screen.to_bmp()).map_err(|error| error.to_string())
        }
        ("log", "") => {
            for line in board.log() {
                println!("{line}");
            }
            let phones = board.scan(Vec::new(), Duration::ZERO).await;
            let is_visible = phones.is_ok_and(|found| !found.is_empty());
            println!(
                "host: advertising: {is_visible}, vibrations: {}",
                board.vibrations()
            );
            Ok(())
        }
        _ => Err(format!("unknown command {line:?}, see --help")),
    }
}
