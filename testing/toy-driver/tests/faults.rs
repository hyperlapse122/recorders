//! What `recorders-core` does when a platform, a driver, or the timing is bad.
//! The driver keeps its recordings in memory and never checks them.

#![allow(clippy::unwrap_used)] // clippy.toml only covers functions with #[test].

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, UNIX_EPOCH},
};

use async_io::block_on;
use futures_lite::future::{or, poll_once, zip};
use recorders_core::{
    Advertisement, Bluetooth, CancelToken, Context, DeviceDriver, DiscoveredRecorder, Driver,
    Event, GattProfile, Identity, IfUnregistered, Link, Operation, Partial, Peripheral, Phase,
    PlatformError, Recorder, RecorderClient, RecorderError, Recording, Result, Session, Status,
    VerifiedCopy, WriteKind, async_trait,
};

type Platform<T> = std::result::Result<T, PlatformError>;

/// A silent radio, and a driver whose recordings are in memory.
#[derive(Default)]
struct Fake {
    list: Mutex<Vec<Recording>>,
    data: Mutex<Vec<u8>>,
    /// Stop every `fetch` after this many bytes.
    stop_at: Mutex<Option<usize>>,
    /// Refuse to send the recording with this id.
    refuses: Mutex<Option<String>>,
    log: Mutex<Vec<String>>,
    listen_owes_a_reply: AtomicBool,
    listening: AtomicBool,
    lookup_blocks: AtomicBool,
    delete_is_lost: AtomicBool,
    listing_waits: AtomicBool,
    unlimited: AtomicBool,
    slow_disconnect: AtomicBool,
    panics: AtomicBool,
}

#[derive(Clone)]
struct Radio(Arc<Fake>);

#[async_trait]
impl Bluetooth for Radio {
    async fn scan(&self, _: Vec<String>, _: Duration) -> Platform<Vec<Advertisement>> {
        Ok(vec![Advertisement {
            peripheral: "fake".into(),
            name: None,
            manufacturer_data: vec![],
            rssi: None,
        }])
    }
    fn peripheral(&self, _: String) -> Platform<Arc<dyn Peripheral>> {
        while self.0.lookup_blocks.load(Ordering::SeqCst) {
            thread::park_timeout(Duration::from_millis(10));
        }
        Ok(Arc::new(self.clone()))
    }
}

#[async_trait]
impl Peripheral for Radio {
    async fn connect(&self, _: GattProfile) -> Platform<()> {
        Ok(())
    }
    async fn disconnect(&self) -> Platform<()> {
        if self.0.slow_disconnect.load(Ordering::SeqCst) {
            async_io::Timer::after(Duration::from_millis(300)).await;
        }
        Ok(())
    }
    async fn max_write(&self, _: WriteKind) -> Platform<u32> {
        Ok(20)
    }
    async fn write(&self, _: Vec<u8>, _: WriteKind) -> Platform<()> {
        Ok(())
    }
    async fn receive(&self) -> Platform<Vec<u8>> {
        std::future::pending().await
    }
    async fn read(&self, _: String, _: String) -> Platform<Vec<u8>> {
        Ok(vec![])
    }
}

struct FakeDriver(Arc<Fake>);

struct FakeSession {
    fake: Arc<Fake>,
    context: Context,
    link: Link,
}

#[async_trait(?Send)]
impl DeviceDriver for FakeDriver {
    fn identify(&self, _: &Advertisement) -> Option<Identity> {
        Some(Identity {
            model: "Fake".into(),
            serial: "1".into(),
            registered: None,
        })
    }
    async fn connect(
        &self,
        context: Context,
        recorder: DiscoveredRecorder,
        _: IfUnregistered,
        operation: &Operation,
    ) -> Result<Box<dyn Session>> {
        let profile = GattProfile {
            service: String::new(),
            notify: String::new(),
            write: String::new(),
        };
        let limit = Duration::from_secs(1);
        let link = context
            .open(
                operation,
                &recorder.advertisement.peripheral,
                &profile,
                limit,
            )
            .await?;
        Ok(Box::new(FakeSession {
            fake: self.0.clone(),
            context,
            link,
        }))
    }
}

#[async_trait(?Send)]
impl Session for FakeSession {
    async fn listen(&mut self, operation: &Operation) -> Result<()> {
        self.fake.listening.store(true, Ordering::SeqCst);
        if !self.fake.listen_owes_a_reply.load(Ordering::SeqCst) {
            return Err(operation.stopped().await);
        }
        // `listen` sent a keep-alive. As documented, finish it with `wind_down` first.
        operation.stopped().await;
        let deadline = self.context.now() + Duration::from_millis(50);
        self.link
            .receive(&operation.wind_down(), Some(deadline))
            .await?
            .ok_or(RecorderError::NoReply)?;
        Ok(())
    }
    async fn status(&mut self, operation: &Operation) -> Result<Status> {
        assert!(!self.fake.panics.load(Ordering::SeqCst), "requested panic");
        self.fake.log.lock().unwrap().push("status".into());
        if self.fake.unlimited.load(Ordering::SeqCst) {
            let ready = async { Ok(()) };
            self.context
                .limited(operation, Duration::MAX, ready)
                .await?;
        }
        self.link.max_write(WriteKind::WithResponse).await?;
        Ok(Status {
            name: None,
            firmware: None,
            battery: None,
            storage: None,
            phase: Phase::Idle,
        })
    }
    async fn start(&mut self, _: &Operation) -> Result<Phase> {
        self.fake.log.lock().unwrap().push("start".into());
        // Two events of one command.
        for phase in [Phase::Recording { id: None }, Phase::Idle] {
            self.context.emit(Event::PhaseChanged { phase });
        }
        Ok(Phase::Idle)
    }
    async fn pause(&mut self, _: &Operation) -> Result<Phase> {
        Ok(Phase::Idle)
    }
    async fn resume(&mut self, _: &Operation) -> Result<Phase> {
        Ok(Phase::Idle)
    }
    async fn stop(&mut self, _: &Operation) -> Result<Phase> {
        Ok(Phase::Idle)
    }
    async fn recordings(&mut self, _: &Operation) -> Result<Vec<Recording>> {
        self.fake.log.lock().unwrap().push("list".into());
        while self.fake.listing_waits.load(Ordering::SeqCst) {
            async_io::Timer::after(Duration::from_millis(1)).await;
        }
        Ok(self.fake.list.lock().unwrap().clone())
    }
    async fn fetch(
        &mut self,
        recording: &Recording,
        partial: &mut Partial,
        _: &Operation,
    ) -> Result<()> {
        let from = partial.offset() as usize;
        self.fake.log.lock().unwrap().push(format!("fetch {from}"));
        if self.fake.refuses.lock().unwrap().as_ref() == Some(&recording.id) {
            return Err(RecorderError::Busy);
        }
        let data = self.fake.data.lock().unwrap();
        let end = self.fake.stop_at.lock().unwrap().take();
        partial.write(from as u64, &data[from..end.unwrap_or(data.len())])?;
        match end {
            Some(_) => Err(RecorderError::Cancelled),
            None => Ok(()),
        }
    }
    fn finish(&mut self, _: &Recording, partial: &Path, output: &Path) -> Result<&'static str> {
        fs::copy(partial, output).unwrap();
        Ok("bin")
    }
    async fn delete(&mut self, recording: &Recording, _: &Operation) -> Result<()> {
        self.fake.log.lock().unwrap().push("delete".into());
        let list = &self.fake.list;
        list.lock()
            .unwrap()
            .retain(|listed| listed.id != recording.id);
        if self.fake.delete_is_lost.load(Ordering::SeqCst) {
            // Long enough for a caller to leave.
            async_io::Timer::after(Duration::from_millis(100)).await;
            return Err(RecorderError::NoReply);
        }
        Ok(())
    }
}

fn recording(bytes: usize, duration: u64) -> Recording {
    Recording {
        id: "a".into(),
        bytes: bytes as u64,
        started_at: UNIX_EPOCH + Duration::from_secs(1_790_000_000),
        duration: Some(Duration::from_secs(duration)),
        crc32: None,
    }
}

struct Setup {
    fake: Arc<Fake>,
    client: Arc<RecorderClient>,
    directory: tempfile::TempDir,
}

impl Setup {
    fn new(data: Vec<u8>, list: Vec<Recording>) -> Self {
        let fake = Arc::new(Fake::default());
        *fake.data.lock().unwrap() = data;
        *fake.list.lock().unwrap() = list;
        let driver = Driver::new(FakeDriver(fake.clone()));
        Self {
            client: RecorderClient::new(Arc::new(Radio(fake.clone())), None, vec![driver]),
            fake,
            directory: tempfile::tempdir().unwrap(),
        }
    }
    async fn connect(&self) -> Result<Arc<Recorder>> {
        let found = self.client.discover(Duration::ZERO).await?;
        self.client
            .connect(found[0].clone(), IfUnregistered::Fail)
            .await
    }
    fn path(&self) -> String {
        self.directory.path().to_str().unwrap().into()
    }
    fn file(&self, extension: &str) -> Option<PathBuf> {
        fs::read_dir(self.directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|found| found == extension))
    }
    async fn copy(&self, recorder: &Recorder, recording: Recording) -> Arc<VerifiedCopy> {
        let download = recorder.download(recording, self.path()).await;
        download.unwrap().copy()
    }
    /// The calls that the driver got, without the listings.
    fn log(&self) -> Vec<String> {
        let mut log = self.fake.log.lock().unwrap().clone();
        log.retain(|call| call != "list");
        log
    }
    /// Waits until the driver got `call`.
    async fn called(&self, call: &str) {
        while !self.fake.log.lock().unwrap().iter().any(|got| got == call) {
            async_io::Timer::after(Duration::from_millis(1)).await;
        }
    }
    /// Forgets earlier calls, and makes the next listing wait.
    fn hold_listing(&self) {
        self.fake.log.lock().unwrap().clear();
        self.fake.listing_waits.store(true, Ordering::SeqCst);
    }
    fn release_listing(&self) {
        self.fake.listing_waits.store(false, Ordering::SeqCst);
    }
}

#[test]
fn a_download_cancelled_during_the_final_hash_resumes() {
    let size = 64 << 20;
    let setup = Setup::new(vec![7; size], vec![recording(size, 1)]);
    block_on(async {
        let recorder = setup.connect().await.unwrap();
        let token = CancelToken::new();
        let cancellable = recorder.with_cancel(token.clone());
        let (result, ()) = zip(
            cancellable.download(recording(size, 1), setup.path()),
            async {
                while setup.file("unverified").is_none() {
                    async_io::Timer::after(Duration::from_millis(1)).await;
                }
                token.cancel();
            },
        )
        .await;
        assert_eq!(result.unwrap_err(), RecorderError::Cancelled);
        let partial = setup.file("partial");
        // Stops the second download early; only its offset matters.
        *setup.fake.stop_at.lock().unwrap() = Some(size);
        let _ = recorder.download(recording(size, 1), setup.path()).await;
        assert_eq!(
            setup.log(),
            ["fetch 0"],
            "partial after the cancellation: {partial:?}"
        );
    });
}

#[test]
fn a_changed_recording_does_not_get_the_old_file() {
    let setup = Setup::new(b"old old old".into(), vec![recording(11, 1)]);
    block_on(async {
        let recorder = setup.connect().await.unwrap();
        recorder
            .download(recording(11, 1), setup.path())
            .await
            .unwrap();
        *setup.fake.data.lock().unwrap() = b"new new new".into();
        *setup.fake.list.lock().unwrap() = vec![recording(11, 2)];
        let copy = recorder
            .download(recording(11, 2), setup.path())
            .await
            .unwrap()
            .copy();
        let file = fs::read_to_string(copy.path()).unwrap();
        let deleted = recorder.delete(copy).await;
        assert_eq!(
            file,
            "new new new",
            "delete returned {deleted:?}; log {:?}",
            setup.log()
        );
    });
}

#[test]
fn no_reply_in_listen_ends_the_connection() {
    let setup = Setup::new(vec![], vec![]);
    setup.fake.listen_owes_a_reply.store(true, Ordering::SeqCst);
    block_on(async {
        let recorder = setup.connect().await.unwrap();
        while !setup.fake.listening.load(Ordering::SeqCst) {
            async_io::Timer::after(Duration::from_millis(1)).await;
        }
        let status = recorder.status().await;
        assert!(
            matches!(status, Err(RecorderError::Disconnected { .. })),
            "the command ran on the session that missed a reply: {status:?}"
        );
    });
}

#[test]
fn two_waiting_callers_get_two_events() {
    let setup = Setup::new(vec![], vec![]);
    let recorder = block_on(setup.connect()).unwrap();
    for _ in 0..200 {
        let (sender, receiver) = mpsc::channel();
        for _ in 0..2 {
            let (recorder, sender) = (recorder.clone(), sender.clone());
            thread::spawn(move || sender.send(block_on(recorder.next_event())));
        }
        thread::sleep(Duration::from_millis(2));
        block_on(recorder.start()).unwrap();
        let got = (0..2)
            .filter(|_| receiver.recv_timeout(Duration::from_millis(200)).is_ok())
            .count();
        if got < 2 {
            // A third caller proves that the event is there.
            let left = block_on(or(async { Some(recorder.next_event().await) }, async {
                async_io::Timer::after(Duration::from_millis(100)).await;
                None
            }));
            panic!("{got} of 2 waiting callers woke up; a new caller at once got {left:?}");
        }
    }
}

#[test]
fn a_delete_needs_the_copy_until_the_command_is_sent() {
    let setup = Setup::new(b"audio".into(), vec![recording(5, 1)]);
    block_on(async {
        let recorder = setup.connect().await.unwrap();
        let copy = setup.copy(&recorder, recording(5, 1)).await;
        setup.hold_listing();
        let (deleted, ()) = zip(recorder.delete(copy.clone()), async {
            setup.called("list").await;
            fs::remove_file(copy.path()).unwrap();
            setup.release_listing();
        })
        .await;
        assert_eq!(deleted, Err(RecorderError::CopyChanged));
        assert!(setup.log().is_empty());
    });
}

#[test]
fn a_token_stops_a_delete_while_its_caller_is_busy() {
    let setup = Setup::new(b"audio".into(), vec![recording(5, 1)]);
    block_on(async {
        let recorder = setup.connect().await.unwrap();
        let copy = setup.copy(&recorder, recording(5, 1)).await;
        setup.hold_listing();
        let token = CancelToken::new();
        let cancellable = recorder.with_cancel(token.clone());
        let mut delete = std::pin::pin!(cancellable.delete(copy));
        assert!(poll_once(delete.as_mut()).await.is_none());
        setup.called("list").await;
        token.cancel();
        setup.release_listing();
        // Nobody polls `delete` until the connection finished with it.
        recorder.status().await.unwrap();
        assert_eq!(delete.await, Err(RecorderError::Cancelled));
        assert_eq!(setup.log(), ["status"]);
    });
}

#[test]
fn a_call_with_a_cancelled_token_sends_nothing() {
    let setup = Setup::new(vec![], vec![]);
    block_on(async {
        let recorder = setup.connect().await.unwrap();
        let token = CancelToken::new();
        token.cancel();
        let cancelled = recorder.with_cancel(token);
        for _ in 0..5_000 {
            assert_eq!(cancelled.start().await, Err(RecorderError::Cancelled));
        }
        assert!(setup.log().is_empty());
    });
}

#[test]
fn a_legacy_copy_is_reused_without_a_source_digest() {
    let recording = recording(5, 1);
    let setup = Setup::new(b"audio".into(), vec![recording.clone()]);
    // The 0.1.0 cache filename for this recorder and file.
    let path = setup
        .directory
        .path()
        .join("a-ba46ca48d8ca9ed4-ce080df4d9daa3fb.bin");
    fs::write(&path, b"audio").unwrap();
    block_on(async {
        let recorder = setup.connect().await.unwrap();
        let copy = setup.copy(&recorder, recording).await;
        assert_eq!(Path::new(&copy.path()), path);
        assert_eq!(copy.source_digest(), None);
        assert!(setup.log().is_empty());
        recorder.delete(copy).await.unwrap();
        assert!(recorder.recordings().await.unwrap().is_empty());
    });
}

#[test]
fn a_renamed_file_does_not_pass_for_another_recording() {
    let other = Recording {
        id: "b".into(),
        ..recording(5, 1)
    };
    let setup = Setup::new(b"first".into(), vec![recording(5, 1), other.clone()]);
    block_on(async {
        let recorder = setup.connect().await.unwrap();
        let first = setup.copy(&recorder, recording(5, 1)).await;
        *setup.fake.data.lock().unwrap() = b"other".into();
        let second = setup.copy(&recorder, other).await;
        let first_path = first.path();
        let first_source = first.source_digest().unwrap().sha256_hex;
        let (prefix, _) = first_path.split_once(&first_source).unwrap();
        let second_path = second.path();
        let second_source = second.source_digest().unwrap().sha256_hex;
        let (_, content) = second_path.split_once(&second_source).unwrap();
        fs::remove_file(first.path()).unwrap();
        fs::rename(second.path(), format!("{prefix}{second_source}{content}")).unwrap();

        *setup.fake.data.lock().unwrap() = b"first".into();
        let copy = setup.copy(&recorder, recording(5, 1)).await;
        assert_eq!(fs::read_to_string(copy.path()).unwrap(), "first");
    });
}

#[test]
fn a_recording_equals_itself_after_a_detour_through_swift() {
    let precise = Recording {
        started_at: UNIX_EPOCH + Duration::from_nanos(1_790_000_000_123_000_000),
        duration: Some(Duration::from_millis(61_040)),
        ..recording(5, 1)
    };
    let setup = Setup::new(b"audio".into(), vec![precise.clone()]);
    block_on(async {
        let recorder = setup.connect().await.unwrap();
        assert_eq!(recorder.recordings().await.unwrap()[0], precise);
        // Swift's conversion to and from `Double` cuts off a little.
        let truncated = Recording {
            started_at: precise.started_at - Duration::from_nanos(94),
            duration: Some(Duration::from_nanos(61_039_999_999)),
            ..precise.clone()
        };
        let copy = setup.copy(&recorder, truncated).await;
        assert_eq!(copy.recording(), precise);
        recorder.delete(copy).await.unwrap();
    });
}

#[test]
fn a_dropped_delete_without_a_reply_is_reported_as_unconfirmed() {
    let setup = Setup::new(b"audio".into(), vec![recording(5, 1)]);
    setup.fake.delete_is_lost.store(true, Ordering::SeqCst);
    block_on(async {
        let recorder = setup.connect().await.unwrap();
        let copy = setup.copy(&recorder, recording(5, 1)).await;
        let finished = or(async { Some(recorder.delete(copy).await) }, async {
            setup.called("delete").await;
            None
        })
        .await;
        assert!(finished.is_none());
        let queued = recorder.status().await;
        let Err(RecorderError::Disconnected { reason }) = queued else {
            panic!("{queued:?}");
        };
        assert!(reason.contains("outcome is unknown"), "{reason}");
        let unconfirmed = Event::DeleteUnconfirmed { id: "a".into() };
        while recorder.next_event().await.unwrap() != unconfirmed {}
    });
}

#[test]
fn a_panic_is_named_and_leaves_the_recorder_free() {
    let setup = Setup::new(vec![], vec![]);
    setup.fake.slow_disconnect.store(true, Ordering::SeqCst);
    block_on(async {
        let recorder = setup.connect().await.unwrap();
        setup.fake.panics.store(true, Ordering::SeqCst);
        let reason = "the driver panicked".into();
        assert_eq!(
            recorder.status().await,
            Err(RecorderError::Disconnected { reason })
        );
        setup.connect().await.unwrap();
    });
}

#[test]
fn a_lookup_that_blocks_its_thread_cannot_hold_connect() {
    let setup = Setup::new(vec![], vec![]);
    setup.fake.lookup_blocks.store(true, Ordering::SeqCst);
    block_on(async {
        let result = setup.connect().await;
        assert_eq!(result.unwrap_err(), RecorderError::NoReply);
        setup.fake.lookup_blocks.store(false, Ordering::SeqCst);
        setup.connect().await.unwrap();
    });
}

#[test]
fn the_longest_limit_is_no_limit() {
    let setup = Setup::new(vec![], vec![]);
    setup.fake.unlimited.store(true, Ordering::SeqCst);
    block_on(async {
        let recorder = setup.connect().await.unwrap();
        recorder.status().await.unwrap();
    });
}

/// Three recordings of eleven bytes.
fn several() -> Vec<Recording> {
    let named = |id: &str| Recording {
        id: id.into(),
        ..recording(11, 1)
    };
    ["a", "b", "c"].map(named).into()
}

#[test]
fn a_recording_that_fails_does_not_stop_the_others() {
    let setup = Setup::new(b"hello world".into(), several());
    block_on(async {
        let recorder = setup.connect().await.unwrap();
        *setup.fake.refuses.lock().unwrap() = Some("b".into());
        let gone = Recording {
            id: "gone".into(),
            ..recording(11, 1)
        };
        let [a, b, c] = several().try_into().unwrap();
        let wanted = vec![c.clone(), gone.clone(), b.clone(), c.clone(), a.clone()];
        let outcomes = recorder.download_all(wanted, setup.path()).await.unwrap();

        let order: Vec<_> = outcomes.iter().map(|outcome| outcome.recording()).collect();
        assert_eq!(order, [c, gone, b, a], "in order, and each only once");
        let errors: Vec<_> = outcomes
            .iter()
            .map(|outcome| outcome.download().err())
            .collect();
        let changed = Some(RecorderError::RecordingChanged);
        assert_eq!(errors, [None, changed, Some(RecorderError::Busy), None]);
        for outcome in [&outcomes[0], &outcomes[3]] {
            let copy = outcome.download().unwrap().copy();
            assert_eq!(fs::read_to_string(copy.path()).unwrap(), "hello world");
        }

        // The next call transfers only what is missing.
        setup.fake.log.lock().unwrap().clear();
        *setup.fake.refuses.lock().unwrap() = None;
        let outcomes = recorder.download_all(several(), setup.path()).await;
        assert!(outcomes.unwrap().iter().all(|one| one.download().is_ok()));
        assert_eq!(setup.log(), ["fetch 0"]);
    });
}

#[test]
fn cancelling_several_downloads_keeps_the_finished_bytes() {
    let setup = Setup::new(b"hello world".into(), several());
    block_on(async {
        let recorder = setup.connect().await.unwrap();
        setup.copy(&recorder, several().remove(0)).await;
        // Cancels the transfer of the second one.
        *setup.fake.stop_at.lock().unwrap() = Some(4);
        let error = recorder.download_all(several(), setup.path()).await;
        assert_eq!(error.unwrap_err(), RecorderError::Cancelled);
        let outcomes = recorder.download_all(several(), setup.path()).await;
        assert_eq!(outcomes.unwrap().len(), 3);
        assert_eq!(setup.log(), ["fetch 0", "fetch 0", "fetch 4", "fetch 0"]);
    });
}

#[test]
fn downloading_nothing_asks_the_recorder_nothing() {
    let setup = Setup::new(Vec::new(), several());
    block_on(async {
        let recorder = setup.connect().await.unwrap();
        setup.fake.log.lock().unwrap().clear();
        let outcomes = recorder.download_all(Vec::new(), setup.path()).await;
        assert!(outcomes.unwrap().is_empty());
        assert!(setup.fake.log.lock().unwrap().is_empty());
    });
}
