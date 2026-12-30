use std::{
    fs, io,
    io::Write,
    net::{Ipv4Addr, TcpListener},
    path::PathBuf,
    process::{Child, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;

use crate::{Central, Firmware, FirmwareError, Run, launch};

/// Renode compiles the board in this time, also on a slow computer.
const START_LIMIT: Duration = Duration::from_secs(180);
const QUIT_LIMIT: Duration = Duration::from_secs(20);

/// A running recorder with its radio. Dropping it ends Renode.
pub struct Board {
    central: Arc<Central>,
    renode: Renode,
}

impl Board {
    pub(crate) fn start(firmware: &Firmware) -> Result<Self, FirmwareError> {
        let files = tempfile::tempdir().map_err(FirmwareError::Launch)?;
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .and_then(|free| free.local_addr())
            .map_err(FirmwareError::Launch)?
            .port();
        let mut command = firmware.command(&Run::Radio(port), files.path())?;
        let log = files.path().join("renode.log");
        let output = fs::File::create(&log).map_err(FirmwareError::Launch)?;
        let errors = output.try_clone().map_err(FirmwareError::Launch)?;
        let process = command
            .stdin(Stdio::piped())
            .stdout(output)
            .stderr(errors)
            .spawn()
            .map_err(launch)?;
        let mut renode = Renode {
            process,
            log,
            _files: files,
        };
        let limit = Instant::now() + START_LIMIT;
        let central = loop {
            if let Ok(central) = Central::new(port) {
                break Arc::new(central);
            }
            let has_ended = !matches!(renode.process.try_wait(), Ok(None));
            if has_ended || Instant::now() > limit {
                return Err(FirmwareError::NoRadio(renode.log()));
            }
            thread::sleep(Duration::from_millis(100));
        };
        Ok(Self { central, renode })
    }

    /// The Bluetooth adapter next to the recorder, which is also the clock.
    pub fn central(&self) -> Arc<Central> {
        self.central.clone()
    }

    /// Presses the button for 2.2 seconds of board time. That starts or stops a
    /// recording. Does not wait for it.
    pub fn press_button(&mut self) -> io::Result<()> {
        self.monitor("include @press.resc")
    }

    /// Sends a command to the Renode monitor. Does not wait for it.
    pub fn monitor(&mut self, command: &str) -> io::Result<()> {
        self.renode.monitor(command)
    }

    /// What Renode printed until now.
    pub fn log(&self) -> String {
        self.renode.log()
    }
}

struct Renode {
    process: Child,
    log: PathBuf,
    _files: TempDir,
}

impl Renode {
    fn monitor(&mut self, command: &str) -> io::Result<()> {
        let input = self.process.stdin.as_mut();
        writeln!(input.ok_or(io::ErrorKind::BrokenPipe)?, "{command}")
    }

    fn kill(&mut self) {
        // The command can be a script that starts the real program.
        #[cfg(unix)]
        let _ = std::process::Command::new("pkill")
            .args(["-KILL", "-P", &self.process.id().to_string()])
            .status();
        let _ = self.process.kill();
        let _ = self.process.wait();
    }

    fn log(&self) -> String {
        let log = fs::read(&self.log).unwrap_or_default();
        String::from_utf8_lossy(&log).into_owned()
    }
}

impl Drop for Renode {
    fn drop(&mut self) {
        let _ = self.monitor("quit");
        let limit = Instant::now() + QUIT_LIMIT;
        while matches!(self.process.try_wait(), Ok(None)) {
            if Instant::now() > limit {
                self.kill();
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}
