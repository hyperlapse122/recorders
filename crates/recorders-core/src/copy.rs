use std::{
    fs::{self, File},
    io::{self, ErrorKind, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};

use sha2::{Digest, Sha256};

use crate::{Context, Event, FetchQueue, Operation, RecorderError, Recording, Result, Session};

/// A local SHA-256 digest of the complete source file transferred from a recorder.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SourceDigest {
    /// The serial number or hardware address of the source recorder.
    pub recorder_serial: String,
    /// The identity and source byte count from the recorder's listing.
    pub recording: Recording,
    /// The SHA-256 digest in lowercase hexadecimal.
    pub sha256_hex: String,
}

/// Proof that a checked copy of one recording is on disk.
///
/// Only [`Recorder::download`](crate::Recorder::download) and
/// [`Recorder::download_all`](crate::Recorder::download_all) create one, and
/// [`Recorder::delete`](crate::Recorder::delete) requires it and compares the
/// file with it again. It does not outlive the process: download again to get
/// a new one, which transfers nothing while the file is intact.
#[derive(Debug)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct VerifiedCopy {
    recording: Recording,
    serial: String,
    path: String,
    digest: [u8; 32],
    source_sha256: Option<String>,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl VerifiedCopy {
    /// The recording that was copied.
    pub fn recording(&self) -> Recording {
        self.recording.clone()
    }

    /// The local file.
    pub fn path(&self) -> String {
        self.path.clone()
    }

    /// The digest computed locally over the complete transfer, including bytes
    /// kept from earlier attempts, before the driver decrypts or converts it.
    ///
    /// For an encrypted Plaud recording this covers the 512-byte header and
    /// the encrypted payload. For a plain Ogg recording it covers the original
    /// stream before conversion. Earlier cached downloads may have no source
    /// digest.
    pub fn source_digest(&self) -> Option<SourceDigest> {
        self.source_sha256.as_ref().map(|sha256_hex| SourceDigest {
            recorder_serial: self.serial.clone(),
            recording: self.recording.clone(),
            sha256_hex: sha256_hex.clone(),
        })
    }
}

impl VerifiedCopy {
    fn new(recording: Recording, serial: &str, copy: FinishedCopy) -> Result<Self> {
        let path = copy
            .path
            .to_str()
            .ok_or_else(|| RecorderError::InvalidInput {
                reason: "the path is not UTF-8".into(),
            })?;
        Ok(Self {
            path: path.to_owned(),
            recording,
            serial: serial.to_owned(),
            digest: copy.digest,
            source_sha256: copy.source_sha256,
        })
    }

    pub(crate) fn check(&self, serial: &str, operation: &Operation) -> Result<()> {
        if self.serial != serial {
            return Err(RecorderError::InvalidInput {
                reason: "the copy belongs to another recorder".into(),
            });
        }
        match digest(self.path.as_ref(), operation)? {
            Some(digest) if digest == self.digest => Ok(()),
            _ => Err(RecorderError::CopyChanged),
        }
    }
}

/// A finished download.
// Not a record: UniFFI 0.33 generates invalid Swift for a renamed record that
// contains an object.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct Download {
    pub(crate) copy: Arc<VerifiedCopy>,
    pub(crate) network_not_restored: Option<String>,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl Download {
    /// The file, and the permission to delete the original.
    pub fn copy(&self) -> Arc<VerifiedCopy> {
        self.copy.clone()
    }

    /// Why the previous Wi-Fi network could not be restored. The download is
    /// good anyway, but this device may be offline.
    pub fn network_not_restored(&self) -> Option<String> {
        self.network_not_restored.clone()
    }
}

/// What happened to one recording of
/// [`Recorder::download_all`](crate::Recorder::download_all).
#[derive(Clone, Debug)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct DownloadOutcome {
    pub(crate) recording: Recording,
    pub(crate) result: Result<Arc<Download>>,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl DownloadOutcome {
    /// The recording that was requested.
    pub fn recording(&self) -> Recording {
        self.recording.clone()
    }

    /// The finished download, or the error that stopped this recording.
    pub fn download(&self) -> Result<Arc<Download>> {
        self.result.clone()
    }
}

pub(crate) fn storage(error: io::Error) -> RecorderError {
    RecorderError::Storage {
        reason: error.to_string(),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The SHA-256 of a file, or `None` when it does not exist.
fn digest(path: &Path, operation: &Operation) -> Result<Option<[u8; 32]>> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(storage(error)),
    };
    let mut hash = Sha256::new();
    read(&mut file, operation, |data| hash.update(data))?;
    Ok(Some(hash.finalize().into()))
}

fn read(file: &mut File, operation: &Operation, mut each: impl FnMut(&[u8])) -> Result<()> {
    let mut buffer = vec![0; 64 * 1024];
    loop {
        operation.check()?;
        match file.read(&mut buffer).map_err(storage)? {
            0 => return Ok(()),
            read => each(&buffer[..read]),
        }
    }
}

pub(crate) fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(storage(error)),
        _ => Ok(()),
    }
}

/// The names of the files that belong to one recording.
///
/// A partial file is `<id>-<identity>.partial`. A finished one is
/// `<id>-<identity>-<source>-<content>.<extension>`, where `identity` binds
/// the recorder and the listing, and `content` binds that identity, the
/// finished file and the source digest. Earlier copies omit `<source>`.
struct Files {
    directory: PathBuf,
    identity: String,
    stem: String,
}

struct FinishedCopy {
    path: PathBuf,
    digest: [u8; 32],
    source_sha256: Option<String>,
}

impl Files {
    fn new(directory: &Path, serial: &str, recording: &Recording) -> Result<Self> {
        if !directory.is_dir() {
            return Err(RecorderError::InvalidInput {
                reason: "the directory does not exist".into(),
            });
        }
        let started_at = recording
            .started_at
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let identity = format!(
            "{serial}\0{}\0{}\0{started_at}\0{:?}\0{:?}",
            recording.id,
            recording.bytes,
            recording.duration.as_ref().map(Duration::as_millis),
            recording.crc32,
        );
        let id: String = recording
            .id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .take(64)
            .collect();
        let hash = hex(&Sha256::digest(&identity)[..8]);
        Ok(Self {
            directory: directory.to_owned(),
            stem: format!("{id}-{hash}"),
            identity,
        })
    }

    fn content(&self, digest: &[u8; 32], source_sha256: Option<&str>) -> String {
        let hash = Sha256::new()
            .chain_update(digest)
            .chain_update(&self.identity)
            .chain_update(source_sha256.unwrap_or_default())
            .finalize();
        hex(&hash[..8])
    }

    fn temporary(&self, extension: &str) -> PathBuf {
        self.directory.join(format!("{}.{extension}", self.stem))
    }

    fn finished(&self, digest: &[u8; 32], source_sha256: &str, extension: &str) -> PathBuf {
        let content = self.content(digest, Some(source_sha256));
        self.directory.join(format!(
            "{}-{source_sha256}-{content}.{extension}",
            self.stem
        ))
    }

    /// Finds an intact finished file of an earlier download.
    fn existing(&self, operation: &Operation) -> Result<Option<FinishedCopy>> {
        let mut legacy = None;
        for entry in fs::read_dir(&self.directory).map_err(storage)? {
            let entry = entry.map_err(storage)?;
            let path = entry.path();
            let Some(suffix) = path
                .file_stem()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix(&self.stem)?.strip_prefix('-'))
            else {
                continue;
            };
            let (source_sha256, content) = match suffix.split_once('-') {
                Some((source, content)) if is_hex(source, 64) => (Some(source), content),
                Some(_) => continue,
                None => (None, suffix),
            };
            if !is_hex(content, 16) || !entry.file_type().map_err(storage)?.is_file() {
                continue;
            }
            let Some(digest) = digest(&path, operation)? else {
                continue;
            };
            if self.content(&digest, source_sha256) == content {
                let copy = FinishedCopy {
                    source_sha256: source_sha256.map(str::to_owned),
                    path,
                    digest,
                };
                if copy.source_sha256.is_some() {
                    return Ok(Some(copy));
                }
                legacy = Some(copy);
            }
        }
        Ok(legacy)
    }
}

fn is_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Lists the recordings with rounded times.
pub(crate) async fn recordings(
    session: &mut dyn Session,
    operation: &Operation,
) -> Result<Vec<Recording>> {
    let listed = session.recordings(operation).await?;
    Ok(listed.into_iter().map(Recording::rounded).collect())
}

/// Copies recordings into `directory`. Existing partial files are continued.
///
/// Returns one result for each, in order, and none for a repeated one. Fails
/// only with an error that concerns all of them.
pub(crate) async fn download_all(
    session: &mut dyn Session,
    context: &Context,
    operation: &Operation,
    serial: &str,
    recordings: Vec<Recording>,
    directory: &Path,
) -> Result<Vec<(Recording, Result<VerifiedCopy>)>> {
    let mut wanted = Vec::new();
    for recording in recordings.into_iter().map(Recording::rounded) {
        if !wanted.iter().any(|(known, _)| *known == recording) {
            let files = Files::new(directory, serial, &recording)?;
            wanted.push((recording, files));
        }
    }
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    // A listing cannot be interrupted: its late replies would confuse the next command.
    let listed = self::recordings(session, &operation.wind_down()).await?;

    let mut results = Vec::new();
    let mut queue = FetchQueue::new(context.clone());
    for (index, (recording, files)) in wanted.iter().enumerate() {
        let existing = if listed.contains(recording) {
            files.existing(operation)
        } else {
            Err(RecorderError::RecordingChanged)
        };
        results.push(match existing {
            Ok(None) => {
                queue.push(index, recording.clone(), files.temporary("partial"));
                None
            }
            Ok(Some(copy)) => Some(VerifiedCopy::new(recording.clone(), serial, copy)),
            Err(error) if error.stops_download() => return Err(error),
            Err(error) => Some(Err(error)),
        });
    }
    let fetched = if queue.current().is_some() {
        match operation.check() {
            Ok(()) => session.fetch_all(&mut queue, operation).await,
            stopped => stopped,
        }
    } else {
        Ok(())
    };
    let failed = queue.close();
    fetched?;
    for (index, error) in failed? {
        results[index] = Some(Err(error));
    }
    // Checking the files needs no recorder, and this device may be offline until then.
    context.leave().await;

    let mut finished = Vec::new();
    for ((recording, files), result) in wanted.into_iter().zip(results) {
        let result = match result {
            Some(result) => result,
            None => finish(session, operation, serial, &recording, &files),
        };
        match result {
            Err(error) if error.stops_download() => return Err(error),
            result => finished.push((recording, result)),
        }
    }
    Ok(finished)
}

/// Turns a complete partial file into a checked copy.
fn finish(
    session: &mut dyn Session,
    operation: &Operation,
    serial: &str,
    recording: &Recording,
    files: &Files,
) -> Result<VerifiedCopy> {
    let partial_path = files.temporary("partial");
    let output = files.temporary("unverified");
    let finished = source_digest(&partial_path, recording, operation).and_then(|source| {
        let extension = session.finish(recording, &partial_path, &output)?;
        let digest = digest(&output, operation)?.ok_or_else(|| RecorderError::Storage {
            reason: "the finished file is gone".into(),
        })?;
        Ok((digest, source, extension))
    });
    let (digest, source_sha256, extension) = match finished {
        Ok(finished) => finished,
        Err(error) => {
            if matches!(error, RecorderError::InvalidData { .. }) {
                // The next attempt has to start over.
                remove(&partial_path)?;
            }
            remove(&output)?;
            return Err(error);
        }
    };
    let path = files.finished(&digest, &source_sha256, extension);
    File::options()
        .write(true)
        .open(&output)
        .and_then(|file| file.sync_all())
        .and_then(|()| fs::rename(&output, &path))
        .map_err(storage)?;
    #[cfg(unix)]
    if let Some(directory) = path.parent() {
        File::open(directory)
            .and_then(|directory| directory.sync_all())
            .map_err(storage)?;
    }
    remove(&partial_path)?;
    VerifiedCopy::new(
        recording.clone(),
        serial,
        FinishedCopy {
            path,
            digest,
            source_sha256: Some(source_sha256),
        },
    )
}

fn source_digest(path: &Path, recording: &Recording, operation: &Operation) -> Result<String> {
    let mut checksum = recording.crc32.map(|_| crc32fast::Hasher::new());
    let mut hash = Sha256::new();
    let mut bytes = 0_u64;
    let mut file = File::open(path).map_err(storage)?;
    read(&mut file, operation, |data| {
        bytes += data.len() as u64;
        hash.update(data);
        if let Some(checksum) = &mut checksum {
            checksum.update(data);
        }
    })?;
    if bytes != recording.bytes {
        return Err(RecorderError::InvalidData {
            reason: "the source file size differs from the recording list".into(),
        });
    }
    if checksum.map(crc32fast::Hasher::finalize) != recording.crc32 {
        return Err(RecorderError::InvalidData {
            reason: "the CRC-32 of the recording is wrong".into(),
        });
    }
    Ok(hex(&hash.finalize()))
}

/// A deletion that was sent. Reports it as unconfirmed unless something better
/// is known, also when the driver panics or takes too long.
struct Sent<'a> {
    context: &'a Context,
    id: &'a str,
    outcome: Option<Event>,
}

impl Drop for Sent<'_> {
    fn drop(&mut self) {
        if let Some(outcome) = self.outcome.take() {
            self.context.emit(outcome);
        }
    }
}

impl<'a> Sent<'a> {
    fn new(context: &'a Context, id: &'a str) -> Self {
        let outcome = Some(Event::DeleteUnconfirmed { id: id.to_owned() });
        Self {
            context,
            id,
            outcome,
        }
    }

    fn refused(mut self) {
        self.outcome = None;
    }

    fn confirmed(mut self) {
        let id = self.id.to_owned();
        self.outcome = Some(Event::Deleted { id });
    }
}

/// Deletes a recording that `copy` proves to be on disk. Succeeds when it is
/// already gone.
pub(crate) async fn delete(
    session: &mut dyn Session,
    context: &Context,
    operation: &Operation,
    serial: &str,
    copy: &VerifiedCopy,
) -> Result<()> {
    let recording = &copy.recording;
    let listed = recordings(session, operation).await?;
    let listed = listed.iter().find(|listed| listed.id == recording.id);
    if listed.is_some_and(|listed| listed != recording) {
        return Err(RecorderError::RecordingChanged);
    }
    // Last, so that nothing waits between this check and the command.
    copy.check(serial, operation)?;
    if listed.is_none() {
        return Ok(());
    }
    operation.commit()?;
    let sent = Sent::new(context, &recording.id);
    match session.delete(recording, operation).await {
        Err(
            error @ (RecorderError::Refused { .. }
            | RecorderError::Busy
            | RecorderError::Unsupported { .. }),
        ) => {
            sent.refused();
            return Err(error);
        }
        Err(_) => return Err(RecorderError::UnknownOutcome),
        Ok(()) => {}
    }
    match recordings(session, operation).await {
        Ok(left) if left.iter().all(|left| left.id != recording.id) => {
            sent.confirmed();
            Ok(())
        }
        _ => Err(RecorderError::UnknownOutcome),
    }
}
