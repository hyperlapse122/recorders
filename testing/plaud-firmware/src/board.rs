use std::{
    fs::OpenOptions,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use async_io::Timer;
use futures_lite::future::or;
use recorders_core::Clock;

use crate::{
    channel::{Channel, Reported, to_board, to_radio},
    note_pro,
    renode::Renode,
    sound,
};

/// In real time. A boot takes about ten seconds on a fast computer.
const BOOT_LIMIT: Duration = Duration::from_secs(180);
/// In the time of the board. Without an owner the opening animation leads to a
/// pairing screen that never stands still.
const ANIMATION_LIMIT: Duration = Duration::from_secs(8);
/// In the time of the board. The opening animation changes the picture several
/// times in this period.
const STILL: Duration = Duration::from_secs(1);
/// The application starts or stops a recording after half a second. A longer
/// press leaves a margin.
const LONG_PRESS: Duration = Duration::from_millis(1200);
const SHORT_PRESS: Duration = Duration::from_millis(100);

/// What a factory and an owner did to the recorder.
#[derive(Clone, Debug)]
pub struct Options {
    /// Keeps the storage in this file. Creates a missing one. It is sparse,
    /// with an apparent size of 62.5 GB. Without a path the storage is temporary.
    pub card: Option<PathBuf>,
    /// The serial number: 16 hexadecimal digits that start with 881.
    pub serial: String,
    /// Whether the recorder has an owner.
    pub bound: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            card: None,
            serial: "8810000000000001".into(),
            bound: true,
        }
    }
}

/// The picture that the application wrote to the display.
///
/// It has the orientation of the panel, so the text lies on its side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screen {
    /// Whether the display is on.
    pub visible: bool,
    /// The brightness that the application set.
    pub brightness: u8,
    /// Rows of RGB565 pixels from the top left corner.
    pub pixels: Vec<u16>,
}

impl Screen {
    /// Pixels in a row.
    pub const WIDTH: usize = 120;
    /// The number of rows.
    pub const HEIGHT: usize = 240;

    pub(crate) fn read(body: &[u8]) -> Option<Self> {
        let [visible, brightness, pixels @ ..] = body else {
            return None;
        };
        let pixels = pixels.as_chunks().0;
        (pixels.len() == Self::WIDTH * Self::HEIGHT).then(|| Self {
            visible: *visible != 0,
            brightness: *brightness,
            pixels: pixels
                .iter()
                .map(|pair| u16::from_be_bytes(*pair))
                .collect(),
        })
    }

    /// Encodes the picture as a 24-bit Windows bitmap.
    pub fn to_bmp(&self) -> Vec<u8> {
        const HEADER: usize = 54;
        let size = HEADER + 3 * Self::WIDTH * Self::HEIGHT;
        let mut file = b"BM".to_vec();
        // The negative height puts the first row at the top. Each row fills whole words.
        let (width, height) = (Self::WIDTH as u32, (Self::HEIGHT as u32).wrapping_neg());
        let header = [
            size as u32,
            0,
            HEADER as u32,
            40,
            width,
            height,
            24 << 16 | 1,
        ];
        for word in header.into_iter().chain([0; 6]) {
            file.extend_from_slice(&word.to_le_bytes());
        }
        for pixel in &self.pixels {
            let channel = |shift: u16, bits: u32| {
                let limit = (1 << bits) - 1;
                ((u32::from(pixel >> shift) & limit) * 255 / limit) as u8
            };
            file.extend_from_slice(&[channel(0, 5), channel(5, 6), channel(11, 5)]);
        }
        file
    }
}

// Fields drop in this order: the process first, so that nothing uses its files.
struct Shared {
    renode: Mutex<Renode>,
    channel: Channel,
}

/// A Note Pro whose unmodified application runs in Renode.
///
/// It is the Bluetooth of a client with one recorder in range. Clones share
/// the recorder, which stops with the last of them.
#[derive(Clone)]
pub struct Board(Arc<Shared>);

impl Board {
    /// Boots the V67585 update from a local file, and waits until the recorder
    /// advertises its serial number and listens to its button.
    ///
    /// Dropping the future stops the board.
    pub async fn boot(path: &Path, options: Options) -> Result<Self, String> {
        let serial = options.serial.to_ascii_uppercase();
        if serial.len() != 16
            || !serial.starts_with("881")
            || !serial.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err("A serial number has 16 hexadecimal digits and starts with 881.".into());
        }
        if let Some(card) = &options.card {
            check_card(card)?;
        }
        let (renode, channel) = note_pro::boot(path, options.card.as_deref())?;
        let board = Self(Arc::new(Shared {
            renode: Mutex::new(renode),
            channel,
        }));
        board.await_start(0).await?;
        // The file does not contain this state. The first start stores it, and
        // the second one reads it.
        let [set_serial, set_bound] = note_pro::PROVISIONING.map(u32::to_le_bytes);
        let bound = [u8::from(options.bound)];
        let body = [&set_serial[..], &set_bound, &bound, serial.as_bytes()];
        board.channel().send_radio(to_radio::PROVISION, &body)?;
        board
            .await_boot("store its serial number", |reported| reported.provisioned)
            .await?;
        board.restart().await?;
        Ok(board)
    }

    pub(crate) fn channel(&self) -> &Channel {
        &self.0.channel
    }

    /// Resets the processor and waits until the recorder is ready again. The
    /// flash and the storage keep their contents.
    pub async fn restart(&self) -> Result<(), String> {
        let starts = self.channel().with(|reported| reported.starts);
        self.renode(note_pro::restart)?;
        self.await_start(starts).await
    }

    /// Stops the processor, or lets it go on. The rest of the board and its
    /// clock run in any case.
    pub fn set_halted(&self, halted: bool) -> Result<(), String> {
        self.renode(|renode| note_pro::set_halted(renode, halted))
    }

    fn renode<T>(&self, act: impl FnOnce(&mut Renode) -> T) -> T {
        act(&mut self.0.renode.lock().unwrap_or_else(PoisonError::into_inner))
    }

    async fn await_start(&self, starts: u32) -> Result<(), String> {
        self.await_boot("advertise", |reported| {
            (reported.starts > starts && reported.advertisement().is_some()).then_some(true)
        })
        .await?;
        // The application ignores its button until the opening animation ends.
        let started = self.channel().with(|reported| reported.time);
        self.await_boot("finish its opening animation", |reported| {
            let still = reported.time - reported.drawn.max(started);
            (still >= STILL || reported.time - started >= ANIMATION_LIMIT).then_some(true)
        })
        .await
    }

    async fn await_boot(
        &self,
        action: &str,
        check: impl FnMut(&mut Reported) -> Option<bool>,
    ) -> Result<(), String> {
        let overdue = async {
            Timer::after(BOOT_LIMIT).await;
            None
        };
        if or(self.channel().wait(check), overdue).await == Some(true) {
            return Ok(());
        }
        let log = self.log();
        let recent = log[log.len().saturating_sub(5)..].join(" | ");
        Err(format!(
            "The recorder did not {action}. Its last messages: {recent}"
        ))
    }

    /// The clock of the board. Give it to the client, so that the limits of the
    /// driver are in the time that the recorder lives in.
    ///
    /// It moves in steps of 100 ms. When the board does not report its time for
    /// 30 real seconds, or stopped, real time goes on instead, so that every
    /// wait ends.
    pub fn clock(&self) -> Arc<dyn Clock> {
        Arc::new(self.channel().clock())
    }

    /// Whether Renode still runs.
    pub fn is_running(&self) -> bool {
        !self.channel().with(|reported| reported.ended)
    }

    /// Holds the button long enough to start or stop a recording.
    ///
    /// This and the next methods return at once. The board acts later.
    pub fn press_record(&self) -> Result<(), String> {
        self.press(LONG_PRESS)
    }

    /// Presses the button for a moment, which turns the display on or marks a
    /// moment of a recording.
    pub fn tap_button(&self) -> Result<(), String> {
        self.press(SHORT_PRESS)
    }

    fn press(&self, time: Duration) -> Result<(), String> {
        let time = (time.as_millis() as u16).to_le_bytes();
        self.channel().send(to_board::BUTTON, &time)
    }

    /// Changes the reading of the battery gauge. The application reads it every
    /// 30 seconds.
    pub fn set_battery(&self, percent: u8) -> Result<(), String> {
        if percent > 100 {
            return Err("A battery has at most 100 percent.".into());
        }
        self.channel().send(to_board::BATTERY, &[percent])
    }

    /// Connects or removes the charger.
    pub fn set_charging(&self, charging: bool) -> Result<(), String> {
        self.channel().send(to_board::POWER, &[u8::from(charging)])
    }

    /// Plays an Ogg Opus file to the microphones while the recorder records.
    /// It needs one channel and 20 ms packets of 80 bytes.
    pub fn play(&self, file: &[u8]) -> Result<(), String> {
        self.channel().send(to_board::SOUND, &sound::records(file)?)
    }

    /// The last picture.
    pub fn screen(&self) -> Option<Screen> {
        self.channel().with(|reported| reported.screen.clone())
    }

    /// The number of times that the application ran the vibration motor.
    pub fn vibrations(&self) -> u64 {
        self.channel().with(|reported| reported.vibrations)
    }

    /// The last 1000 messages. Those of the application start with `app`, and
    /// those of the replacement ROM with `rom:`.
    pub fn log(&self) -> Vec<String> {
        self.channel()
            .with(|reported| reported.log.iter().cloned().collect())
    }
}

/// Renode creates a missing card and locks it, but it would write to any file that it gets.
fn check_card(path: &Path) -> Result<(), String> {
    let card = match OpenOptions::new().read(true).write(true).open(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        card => card.map_err(|error| format!("Could not open the card file. {error}"))?,
    };
    let length = card.metadata().map_err(|error| error.to_string())?.len();
    if length != 0 && length != note_pro::CARD_BLOCKS * 512 {
        return Err("The card file is not the storage of a recorder. Choose a new path.".into());
    }
    card.try_lock()
        .map_err(|_| "Another recorder uses the card file.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Windows does not make this file sparse, and its disks can be smaller.
    #[cfg(unix)]
    #[test]
    fn a_card_is_new_or_the_storage_of_one_recorder() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("card");
        check_card(&path).unwrap();
        let card = std::fs::File::create(&path).unwrap();
        card.set_len(note_pro::CARD_BLOCKS * 512).unwrap();
        card.lock().unwrap();
        assert!(check_card(&path).unwrap_err().contains("Another recorder"));
        drop(card);
        check_card(&path).unwrap();

        let document = directory.path().join("document");
        std::fs::write(&document, b"keep me").unwrap();
        let error = check_card(&document).unwrap_err();
        assert!(error.contains("not the storage"), "{error}");
        assert_eq!(std::fs::read(&document).unwrap(), b"keep me");
    }

    #[test]
    fn a_bitmap_starts_with_the_top_left_pixel() {
        let mut pixels = vec![0; Screen::WIDTH * Screen::HEIGHT];
        pixels[..3].copy_from_slice(&[0xf800, 0x07e0, 0x001f]);
        let file = Screen {
            visible: true,
            brightness: 100,
            pixels,
        }
        .to_bmp();
        assert_eq!(file.len(), 54 + 3 * 120 * 240);
        assert_eq!(file[2..6], (file.len() as u32).to_le_bytes());
        assert_eq!(file[18..26], [120, 0, 0, 0, 0x10, 0xff, 0xff, 0xff]);
        assert_eq!(file[54..63], [0, 0, 255, 0, 255, 0, 255, 0, 0]);
    }
}
