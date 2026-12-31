//! What every recorder has to do, whoever plays it.

#![allow(dead_code)] // Each test binary uses a part of it.
#![allow(clippy::unwrap_used)] // clippy.toml only covers functions with #[test].

pub(crate) mod gatt;
pub(crate) mod guest;
pub(crate) mod peer;

use std::{fs::File, future::Future, sync::Arc, time::Duration};

use futures_lite::future::or;
use genspark_firmware::Central;
use recorders_core::{
    Clock, DiscoveredRecorder, Event, IfUnregistered, Phase, Recorder, RecorderClient,
    RecorderError,
};
use recorders_genspark::{
    GensparkAudio, GensparkCredentials, GensparkRecorder, genspark_driver, genspark_recorder,
};
use tempfile::TempDir;

/// All limits count in board time.
const BOOT: Duration = Duration::from_secs(10);
const STEP: Duration = Duration::from_secs(20);
/// Opus packets of 20 ms. The firmware drops a recording that is shorter than two seconds.
const LONG_ENOUGH: usize = 110;

/// Someone next to the recorder.
pub(crate) trait Hands {
    /// Presses the button, which starts or stops a recording.
    fn press_button(&mut self);
    /// Stops or continues the firmware, but not the time.
    fn halt(&mut self, is_halted: bool);
}

/// A recorder that is running, and an application that is connected to it.
pub(crate) struct Bench<H> {
    // Fields drop in this order: the application leaves before the recorder ends.
    recorder: Arc<Recorder>,
    special: Arc<GensparkRecorder>,
    client: Arc<RecorderClient>,
    central: Arc<Central>,
    pub(crate) hands: H,
    found: DiscoveredRecorder,
    directory: TempDir,
}

pub(crate) fn client(
    central: &Arc<Central>,
    app_key: String,
    aes_key_hex: String,
) -> Arc<RecorderClient> {
    let credentials = GensparkCredentials::new("firmware-test".into(), app_key, aes_key_hex);
    RecorderClient::with_clock(
        central.clone(),
        None,
        vec![genspark_driver(credentials).unwrap()],
        central.clone(),
    )
}

async fn connect(
    client: &RecorderClient,
    found: &DiscoveredRecorder,
) -> (Arc<Recorder>, Arc<GensparkRecorder>) {
    let recorder = client.connect(found.clone(), IfUnregistered::Fail).await;
    let recorder = recorder.unwrap();
    let special = genspark_recorder(recorder.clone()).unwrap();
    (recorder, special)
}

impl<H: Hands> Bench<H> {
    pub(crate) async fn new(client: Arc<RecorderClient>, central: Arc<Central>, hands: H) -> Self {
        let found = client.discover(BOOT).await.unwrap().pop();
        let found = found.expect("the recorder advertises after it boots");
        assert_eq!(found.model, "SecondBrain Note");
        assert_eq!(found.registered, Some(true));
        let data = &found.advertisement.manufacturer_data[0];
        assert_eq!(data.company.to_le_bytes(), *b"60", "the start of the SKU");
        assert_eq!(data.data[18], 24, "the protocol");
        let (recorder, special) = connect(&client, &found).await;
        assert!(recorder.status().await.unwrap().battery.is_some());
        Self {
            recorder,
            special,
            client,
            central,
            hands,
            found,
            directory: tempfile::tempdir().unwrap(),
        }
    }

    async fn reconnect(&mut self) {
        (self.recorder, self.special) = connect(&self.client, &self.found).await;
    }

    async fn within<T>(&self, what: &str, future: impl Future<Output = T>) -> T {
        let deadline = self.central.now() + STEP;
        or(future, async {
            self.central.sleep_until(deadline).await;
            panic!("waited for {what}")
        })
        .await
    }

    async fn hear(&self, packets: usize) -> Vec<Vec<u8>> {
        self.within("live audio", async {
            let mut heard = Vec::new();
            while heard.len() < packets {
                if let GensparkAudio::Packets { packets } = self.special.next_audio().await.unwrap()
                {
                    heard.extend(packets);
                }
            }
            heard
        })
        .await
    }

    async fn phase(&self, wanted: impl Fn(&Phase) -> bool) {
        self.within("another phase", async {
            loop {
                match self.recorder.next_event().await.unwrap() {
                    Event::PhaseChanged { phase } if wanted(&phase) => return,
                    _ => (),
                }
            }
        })
        .await;
    }

    pub(crate) async fn a_recording_streams_and_copies_and_the_link_opens_again(mut self) {
        assert!(self.recorder.recordings().await.unwrap().is_empty());
        let started = self.recorder.start().await.unwrap();
        let streamed = self.hear(LONG_ENOUGH).await;
        assert_eq!(self.recorder.stop().await.unwrap(), Phase::Idle);

        let recordings = self.recorder.recordings().await.unwrap();
        let [recording] = &recordings[..] else {
            panic!("expected one recording: {recordings:?}")
        };
        let id = Some(recording.id.clone());
        assert_eq!(started, Phase::Recording { id });
        assert!(recording.crc32.is_some(), "the recorder lists the CRC-32");
        let directory = self.directory.path().to_str().unwrap().to_owned();
        let download = self.recorder.download(recording.clone(), directory).await;
        let copied = opus_packets(&download.unwrap().copy().path());
        assert!(copied.concat().starts_with(&streamed.concat()));

        self.recorder.disconnect().await;
        self.reconnect().await;
        assert_eq!(self.recorder.recordings().await.unwrap(), recordings);
    }

    pub(crate) async fn a_recording_goes_on_without_a_link(mut self) {
        let started = self.recorder.start().await.unwrap();
        self.hear(10).await;
        self.central.lose();
        let lost = async { while self.recorder.next_event().await.is_ok() {} };
        self.within("the end of the link", lost).await;

        self.reconnect().await;
        assert_eq!(self.recorder.status().await.unwrap().phase, started);
        self.hear(LONG_ENOUGH).await;
        assert_eq!(self.recorder.stop().await.unwrap(), Phase::Idle);
        assert_eq!(self.recorder.recordings().await.unwrap().len(), 1);
    }

    /// Everything above came from the firmware, and not from the model of the radio.
    pub(crate) async fn a_halted_recorder_is_silent(mut self) {
        assert!(self.recorder.recordings().await.is_ok());
        self.hands.halt(true);
        // A processor halts a moment after the command.
        let error = self.within("silence", async {
            loop {
                if let Err(error) = self.recorder.recordings().await {
                    return error;
                }
            }
        });
        let error = error.await;
        // Renode 1.17.1 aborts when it quits with a halted core.
        self.hands.halt(false);
        assert_eq!(error, RecorderError::NoReply);
    }

    pub(crate) async fn the_button_starts_and_stops_a_recording(mut self) {
        self.hands.press_button();
        self.phase(|phase| matches!(phase, Phase::Recording { .. }))
            .await;
        self.hear(1).await;
        self.hands.press_button();
        self.phase(|phase| *phase == Phase::Idle).await;
        assert_eq!(self.recorder.recordings().await.unwrap().len(), 1);
    }
}

/// The Opus packets of an Ogg file, as another implementation reads them.
fn opus_packets(path: &str) -> Vec<Vec<u8>> {
    let mut reader = ogg::PacketReader::new(File::open(path).unwrap());
    let packets = std::iter::from_fn(|| reader.read_packet().unwrap());
    packets.map(|packet| packet.data).skip(2).collect()
}
