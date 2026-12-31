//! One simulated recorder and one application.

#![allow(dead_code)] // Each test binary uses a part of it.
#![allow(clippy::unwrap_used)] // clippy.toml only covers functions with #[test].

use std::{path::Path, sync::Arc, time::Duration};

use genspark_simulator::{Faults, Options, Simulator, TEST_AES_KEY_HEX, TEST_APP_KEY};
use recorders_core::{
    Clock, Download, Event, Hotspot, IfUnregistered, ManualClock, Recorder, RecorderClient,
    Recording, Result, SystemClock,
};
use recorders_genspark::{
    GensparkCredentials, GensparkRecorder, genspark_driver, genspark_recorder,
};
use tempfile::TempDir;

pub(crate) struct Bench {
    pub(crate) note: Simulator,
    pub(crate) client: Arc<RecorderClient>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) directory: TempDir,
}

impl Bench {
    /// Bluetooth only, in simulated time.
    pub(crate) fn new(options: Options) -> Self {
        Self::build(options, false, Arc::new(ManualClock::default()))
    }

    /// The access point's socket needs real time.
    pub(crate) fn with_wifi(options: Options) -> Self {
        Self::build(options, true, Arc::new(SystemClock::default()))
    }

    pub(crate) fn build(options: Options, wifi: bool, clock: Arc<dyn Clock>) -> Self {
        let note = Simulator::new(options, clock.clone());
        let hotspot = wifi.then(|| Arc::new(note.clone()) as Arc<dyn Hotspot>);
        let credentials =
            GensparkCredentials::new("owner".into(), TEST_APP_KEY.into(), TEST_AES_KEY_HEX.into());
        let client = RecorderClient::with_clock(
            Arc::new(note.clone()),
            hotspot,
            vec![genspark_driver(credentials).unwrap()],
            clock.clone(),
        );
        Self {
            note,
            client,
            clock,
            directory: tempfile::tempdir().unwrap(),
        }
    }

    pub(crate) async fn connect(&self, policy: IfUnregistered) -> Result<Arc<Recorder>> {
        let found = self.client.discover(Duration::from_millis(1)).await?;
        self.client.connect(found[0].clone(), policy).await
    }

    pub(crate) async fn connected(&self) -> Arc<Recorder> {
        self.connect(IfUnregistered::Fail).await.unwrap()
    }

    /// Connects, and forgets the commands of the handshake.
    pub(crate) async fn ready(&self) -> (Arc<Recorder>, Arc<GensparkRecorder>) {
        let recorder = self.connected().await;
        self.note.note(|note| note.clear_log());
        let special = genspark_recorder(recorder.clone()).unwrap();
        (recorder, special)
    }

    pub(crate) fn fault(&self, set: impl FnOnce(&mut Faults)) {
        self.note.note(|note| set(&mut note.faults));
    }

    pub(crate) async fn download(
        &self,
        recorder: &Recorder,
        recording: &Recording,
    ) -> Result<Arc<Download>> {
        let directory = self.directory.path().to_str().unwrap();
        recorder.download(recording.clone(), directory.into()).await
    }

    /// The number of files with this extension.
    pub(crate) fn files(&self, extension: &str) -> usize {
        let files = std::fs::read_dir(self.directory.path()).unwrap();
        files
            .filter(|file| {
                let path = file.as_ref().unwrap().path();
                path.extension().is_some_and(|found| found == extension)
            })
            .count()
    }

    /// The file packets that were asked for over one radio: status and number.
    pub(crate) fn requests(&self, kind: &str) -> Vec<(u32, u32)> {
        let commands = self.note.commands(&format!("{kind}#"));
        let requests = commands.iter().map(|command| {
            let fields: Vec<u32> = command
                .split('#')
                .skip(1)
                .map(|field| field.parse().unwrap())
                .collect();
            (fields[0], fields[2])
        });
        requests.filter(|(_, packet)| *packet != 0).collect()
    }
}

/// The Opus packets of an Ogg file, as another implementation reads them.
pub(crate) fn opus_packets(path: &str) -> Vec<u8> {
    let file = std::fs::File::open(path).unwrap();
    let mut reader = ogg::PacketReader::new(file);
    assert!(
        reader
            .read_packet_expected()
            .unwrap()
            .data
            .starts_with(b"OpusHead")
    );
    assert!(
        reader
            .read_packet_expected()
            .unwrap()
            .data
            .starts_with(b"OpusTags")
    );
    let mut bytes = Vec::new();
    while let Some(packet) = reader.read_packet().unwrap() {
        bytes.extend(packet.data);
    }
    bytes
}

pub(crate) fn opus_packets_of(download: &Download) -> Vec<u8> {
    let path = download.copy().path();
    assert_eq!(Path::new(&path).extension().unwrap(), "opus");
    opus_packets(&path)
}

/// Skips events until one matches.
pub(crate) async fn event(recorder: &Recorder, wanted: impl Fn(&Event) -> bool) -> Event {
    loop {
        let event = recorder.next_event().await.unwrap();
        if wanted(&event) {
            return event;
        }
    }
}
