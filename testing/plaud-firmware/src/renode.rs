//! The Renode process and its monitor.

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;

const STOP_LIMIT: Duration = Duration::from_secs(10);
const COMMAND_LIMIT: Duration = Duration::from_secs(15);
const FAILURES: [&str; 3] = ["There was an error", "[ERROR]", "No such command or device"];

/// Dropping it stops the process and removes its files.
pub(crate) struct Renode {
    process: Child,
    /// Taken when it stops.
    input: Option<ChildStdin>,
    output: Receiver<String>,
    commands: u64,
    /// Private to this user. The monitor finds files here by their names.
    pub(crate) directory: TempDir,
}

impl Renode {
    /// Starts Renode without a machine.
    pub(crate) fn start() -> Result<Self, String> {
        let directory = tempfile::Builder::new()
            .prefix("plaud-firmware-")
            .tempdir()
            .map_err(|error| format!("Could not create a temporary directory. {error}"))?;
        let mut process = Command::new("renode")
            .args(["--console", "--disable-gui", "--plain"])
            .current_dir(&directory)
            // Renode leaves files behind when it stops, so they go away with the directory.
            .env("TMPDIR", directory.path())
            .env("TEMP", directory.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("Could not start Renode. {error}"))?;
        let (Some(input), Some(stdout), Some(stderr)) = (
            process.stdin.take(),
            process.stdout.take(),
            process.stderr.take(),
        ) else {
            return Err("Renode has no console.".into());
        };
        let (sender, output) = mpsc::channel();
        for reader in [Box::new(stdout) as Box<dyn Read + Send>, Box::new(stderr)] {
            let sender = sender.clone();
            thread::spawn(move || {
                for line in BufReader::new(reader).lines().map_while(Result::ok) {
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            });
        }
        Ok(Self {
            process,
            input: Some(input),
            output,
            commands: 0,
            directory,
        })
    }

    /// Writes a file that the monitor can load by its name.
    pub(crate) fn stage(&self, name: &str, contents: &[u8]) -> Result<(), String> {
        fs::write(self.directory.path().join(name), contents)
            .map_err(|error| format!("Could not prepare {name}. {error}"))
    }

    pub(crate) fn command(&mut self, command: &str) -> Result<(), String> {
        self.command_within(command, COMMAND_LIMIT)
    }

    pub(crate) fn command_within(&mut self, command: &str, limit: Duration) -> Result<(), String> {
        self.commands += 1;
        let marker = format!("plaud-command-{}", self.commands);
        let mut input = self.input.as_ref().ok_or("Renode stopped.")?;
        writeln!(input, "{command}\necho \"{marker}\"")
            .map_err(|error| format!("Could not send a command to Renode. {error}"))?;
        let deadline = Instant::now() + limit;
        let mut lines = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.output.recv_timeout(remaining) {
                Ok(line) if line.trim() == marker => break,
                Ok(line) => lines.push(line),
                Err(RecvTimeoutError::Timeout) => {
                    return Err(format!("Renode did not finish `{command}` in {limit:?}."));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(format!("Renode stopped. {}", lines.join(" ")));
                }
            }
        }
        let failed = |line: &String| FAILURES.iter().any(|failure| line.contains(failure));
        if lines.iter().any(failed) {
            return Err(format!("Renode rejected `{command}`. {}", lines.join(" ")));
        }
        Ok(())
    }
}

impl Drop for Renode {
    fn drop(&mut self) {
        // `renode` can be a script. Its child ends with its input, and has to end
        // before its files go away. Then nobody holds the output any more.
        self.input = None;
        let _ = self.process.kill();
        let _ = self.process.wait();
        let deadline = Instant::now() + STOP_LIMIT;
        while let Ok(_) | Err(RecvTimeoutError::Timeout) = self
            .output
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            if Instant::now() >= deadline {
                break;
            }
        }
    }
}
