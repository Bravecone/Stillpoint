//! The tray host's side of a process that works for it, a recording or a scrolling capture:
//! starts it, passes on commands, and hands over its events. Loads no graphics or media components.

use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};

use serde::{Serialize, de::DeserializeOwned};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// What the reader thread reports.
#[derive(Debug, Clone)]
pub enum HostEvent<E> {
    Says(E),
    /// The process has ended, for whatever reason.
    Gone,
}

pub struct ProcessHost {
    child: Child,
    input: Option<ChildStdin>,
}

impl ProcessHost {
    /// Starts `exe` with one option; `deliver` is called on a separate thread for every event.
    pub fn start<E: DeserializeOwned>(exe: &Path, option: &str, deliver: impl Fn(HostEvent<E>) + Send + 'static) -> Result<Self, String> {
        let mut child = Command::new(exe)
            .arg(option)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("It could not be started: {e}"))?;
        let input = child.stdin.take();
        let output = child.stdout.take().ok_or("no output")?;
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if let Ok(event) = serde_json::from_str(&line) {
                    deliver(HostEvent::Says(event));
                }
            }
            deliver(HostEvent::Gone);
        });
        Ok(Self { child, input })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn send(&mut self, command: &impl Serialize) -> Result<(), String> {
        let line = serde_json::to_string(command).map_err(|e| e.to_string())?;
        let input = self.input.as_mut().ok_or("it is closing")?;
        writeln!(input, "{line}").and_then(|()| input.flush()).map_err(|e| format!("It does not answer: {e}"))
    }

    /// Lets the process finish and exit by itself. A recording in progress is saved.
    pub fn release(&mut self) {
        self.input = None;
    }
}
