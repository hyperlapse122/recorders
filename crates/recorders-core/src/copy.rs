use std::{
    fs::{self, File},
    io::{self, ErrorKind, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::UNIX_EPOCH,
};

use sha2::{Digest, Sha256};

use crate::{Context, Operation, Partial, RecorderError, Recording, Result, Session};

/// Proof that a checked copy of one recording is on disk.
///
/// Only [`Recorder::download`](crate::Recorder::download) creates one, and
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
}

impl VerifiedCopy {
    fn new(recording: Recording, serial: &str, path: &Path, digest: [u8; 32]) -> Result<Self> {
        let path = path.to_str().ok_or_else(|| RecorderError::InvalidInput {
            reason: "the path is not UTF-8".into(),
        })?;
        Ok(Self {
            path: path.to_owned(),
            recording,
            serial: serial.to_owned(),
            digest,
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

fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(storage(error)),
        _ => Ok(()),
    }
}

/// The names of the files that belong to one recording.
///
/// A partial file is `<id>-<identity>.partial`. A finished one is
/// `<id>-<identity>-<content>.<extension>`, where `identity` is a hash of the
/// recorder and every field of the recording, and `content` is a hash of the
/// file. A later process can therefore check the file without a second one
/// next to it.
struct Files {
    directory: PathBuf,
    stem: String,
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
            "{serial}\0{}\0{}\0{started_at}\0{:?}",
            recording.id, recording.bytes, recording.crc32,
        );
        let id: String = recording
            .id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .take(64)
            .collect();
        let hash = hex(&Sha256::digest(identity)[..8]);
        Ok(Self {
            directory: directory.to_owned(),
            stem: format!("{id}-{hash}"),
        })
    }

    fn temporary(&self, extension: &str) -> PathBuf {
        self.directory.join(format!("{}.{extension}", self.stem))
    }

    fn finished(&self, digest: &[u8; 32], extension: &str) -> PathBuf {
        let content = hex(&digest[..8]);
        self.directory
            .join(format!("{}-{content}.{extension}", self.stem))
    }

    /// Finds an intact finished file of an earlier download.
    fn existing(&self, operation: &Operation) -> Result<Option<(PathBuf, [u8; 32])>> {
        for entry in fs::read_dir(&self.directory).map_err(storage)? {
            let path = entry.map_err(storage)?.path();
            let content = path
                .file_stem()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix(&self.stem)?.strip_prefix('-'));
            let Some(content) = content else { continue };
            if let Some(digest) = digest(&path, operation)?
                && hex(&digest[..8]) == content
            {
                return Ok(Some((path, digest)));
            }
        }
        Ok(None)
    }
}

/// Copies one recording into `directory`. Any existing partial file is continued.
pub(crate) async fn download(
    session: &mut dyn Session,
    context: &Context,
    operation: &Operation,
    serial: &str,
    recording: Recording,
    directory: &Path,
) -> Result<VerifiedCopy> {
    let files = Files::new(directory, serial, &recording)?;
    // A listing cannot be interrupted: its late replies would confuse the next command.
    let listed = session.recordings(&operation.wind_down()).await?;
    if !listed.contains(&recording) {
        return Err(RecorderError::RecordingChanged);
    }
    if let Some((path, digest)) = files.existing(operation)? {
        return VerifiedCopy::new(recording, serial, &path, digest);
    }

    let partial_path = files.temporary("partial");
    let mut partial = Partial::open(context.clone(), &partial_path, &recording)?;
    let fetched = if partial.is_complete() {
        Ok(())
    } else {
        operation.check()?;
        session.fetch(&recording, &mut partial, operation).await
    };
    let is_complete = partial.is_complete();
    if !partial.close()? {
        remove(&partial_path)?;
    }
    fetched?;
    if !is_complete {
        return Err(RecorderError::InvalidData {
            reason: "the recorder sent less than the recording has".into(),
        });
    }

    let output = files.temporary("unverified");
    let finished = check(&partial_path, &recording, operation)
        .and_then(|()| session.finish(&recording, &partial_path, &output));
    let extension = match finished {
        Ok(extension) => extension,
        Err(error) => {
            if matches!(error, RecorderError::InvalidData { .. }) {
                // The next attempt has to start over.
                remove(&partial_path)?;
            }
            remove(&output)?;
            return Err(error);
        }
    };
    let digest = digest(&output, operation)?.ok_or_else(|| RecorderError::Storage {
        reason: "the finished file is gone".into(),
    })?;
    let path = files.finished(&digest, extension);
    File::options()
        .write(true)
        .open(&output)
        .and_then(|file| file.sync_all())
        .and_then(|()| fs::rename(&output, &path))
        .map_err(storage)?;
    #[cfg(unix)]
    File::open(directory)
        .and_then(|directory| directory.sync_all())
        .map_err(storage)?;
    remove(&partial_path)?;
    VerifiedCopy::new(recording, serial, &path, digest)
}

fn check(path: &Path, recording: &Recording, operation: &Operation) -> Result<()> {
    let Some(expected) = recording.crc32 else {
        return Ok(());
    };
    let mut hash = crc32fast::Hasher::new();
    let mut file = File::open(path).map_err(storage)?;
    read(&mut file, operation, |data| hash.update(data))?;
    if hash.finalize() == expected {
        Ok(())
    } else {
        Err(RecorderError::InvalidData {
            reason: "the CRC-32 of the recording is wrong".into(),
        })
    }
}

/// Deletes a recording that `copy` proves to be on disk. Returns false when it
/// was already gone.
pub(crate) async fn delete(
    session: &mut dyn Session,
    operation: &Operation,
    serial: &str,
    copy: &VerifiedCopy,
) -> Result<bool> {
    copy.check(serial, operation)?;
    let recording = &copy.recording;
    let listed = session.recordings(operation).await?;
    match listed.iter().find(|listed| listed.id == recording.id) {
        None => return Ok(false),
        Some(listed) if listed != recording => return Err(RecorderError::RecordingChanged),
        Some(_) => {}
    }
    operation.commit()?;
    match session.delete(recording, operation).await {
        Err(
            error @ (RecorderError::Refused { .. }
            | RecorderError::Busy
            | RecorderError::Unsupported { .. }),
        ) => return Err(error),
        Err(_) => return Err(RecorderError::UnknownOutcome),
        Ok(()) => {}
    }
    match session.recordings(operation).await {
        Ok(left) if left.iter().all(|left| left.id != recording.id) => Ok(true),
        _ => Err(RecorderError::UnknownOutcome),
    }
}
