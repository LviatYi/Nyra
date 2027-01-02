use super::*;
use crate::reaction::{MAX_LINE_BYTES, MAX_OUTPUT_BYTES, POLL_INTERVAL, process_job::ProcessJob};
use bevy::platform::cell::SyncCell;
use serde::Deserialize;
use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread::{self, JoinHandle},
};

enum WorkerEvent {
    Line {
        bytes: usize,
        message: Option<RunnerMessage>,
    },
    Closed,
    Error(String),
}

#[derive(Deserialize)]
#[serde(
    tag = "event",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(super) enum RunnerMessage {
    Ready {
        version: u32,
    },
    Returned {
        version: u32,
        invocation_id: u64,
        #[serde(default)]
        value: Value,
        error: Option<String>,
    },
    Stopped {
        version: u32,
    },
    Storage {
        version: u32,
        strategy_id: String,
        operation: storage::Operation,
    },
    StartupFailed {
        version: u32,
        error: String,
    },
    Call {
        version: u32,
        run_id: String,
        request_id: u64,
        instruction: SdkInstruction,
    },
}

struct ManagedProcess {
    child: Child,
    job: Option<ProcessJob>,
}

impl Drop for ManagedProcess {
    fn drop(&mut self) {
        self.child.stdin.take();
        self.job.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) struct Bun {
    input: Option<mpsc::SyncSender<Vec<u8>>>,
    events: SyncCell<Option<mpsc::Receiver<WorkerEvent>>>,
    process: Option<ManagedProcess>,
    threads: Vec<JoinHandle<()>>,
    streams: usize,
    output_bytes: usize,
}

impl Bun {
    pub fn start(
        runtime_dir: &Path,
        cwd: &Path,
        project: &Project,
        debug: DebugOptions,
    ) -> Result<Self, String> {
        for name in [
            "bun.exe",
            "runner.ts",
            "project.ts",
            "sdk.ts",
            "bun.json",
            "bunfig.toml",
        ] {
            let path = runtime_dir.join(name);
            if !path.is_file() {
                return Err(format!(
                    "Missing runtime file {} distributed with Nyra, please reinstall",
                    path.display()
                ));
            }
        }
        let (event_tx, event_rx) = mpsc::sync_channel(64);
        let mut bun_config = std::ffi::OsString::from("--config=");
        bun_config.push(runtime_dir.join("bunfig.toml"));
        let mut command = Command::new(runtime_dir.join("bun.exe"));
        if let Some(flag) = debug.inspector {
            eprintln!(
                "[Debug] Local Bun inspector enabled. Native steps and SDK actions are simulated and storage changes are discarded."
            );
            command.arg(format!("{flag}=127.0.0.1:6499"));
        }
        command
            .arg("--no-install")
            .arg("--no-env-file")
            .arg(bun_config)
            .arg("run")
            .arg(runtime_dir.join("runner.ts"))
            .current_dir(cwd)
            .env_remove("NODE_OPTIONS")
            .env_remove("BUN_OPTIONS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let child = command.spawn().map_err(|error| {
            format!("Unable to start Bun distributed with the program: {error}")
        })?;
        let mut process = ManagedProcess { child, job: None };
        process.job = Some(ProcessJob::attach(&process.child).map_err(|error| {
            format!("Unable to add Bun to the process management group: {error}")
        })?);
        let (input_tx, input_rx) = mpsc::sync_channel::<Vec<u8>>(1);
        let input_tx = Some(input_tx);
        let mut stdin = process.child.stdin.take().unwrap();
        let stdout = process.child.stdout.take().unwrap();
        let stderr = process.child.stderr.take().unwrap();
        let input_events = event_tx.clone();
        let input_writer = thread::Builder::new()
            .name("reaction-stdin".into())
            .spawn(move || {
                for bytes in input_rx {
                    if let Err(error) = stdin.write_all(&bytes) {
                        let _ = input_events.send(WorkerEvent::Error(format!(
                            "Failed to write to Bun stdin: {error}"
                        )));
                        break;
                    }
                }
            })
            .map_err(|error| format!("Unable to start Bun input thread: {error}"))?;
        let stdout_events = event_tx.clone();
        let stdout_reader = thread::Builder::new()
            .name("reaction-stdout".into())
            .spawn(move || read_output(stdout, false, stdout_events))
            .map_err(|error| format!("Unable to read Bun stdout: {error}"))?;
        let stderr_reader = thread::Builder::new()
            .name("reaction-stderr".into())
            .spawn(move || read_output(stderr, true, event_tx))
            .map_err(|error| format!("Unable to read Bun stderr: {error}"))?;

        send_json(
            &input_tx,
            json!({
                "version": PROTOCOL_VERSION,
                "event": "load",
                "bindings": project.bindings,
                "standalone": project.standalone,
                "pause": debug.inspector == Some("--inspect-brk"),
            }),
        )?;
        let mut bun = Self {
            input: input_tx,
            events: SyncCell::new(Some(event_rx)),
            process: Some(process),
            threads: vec![input_writer, stdout_reader, stderr_reader],
            streams: 2,
            output_bytes: 0,
        };
        let started = Instant::now();
        loop {
            if debug.inspector.is_none() && started.elapsed() >= STARTUP_TIMEOUT {
                return Err("Strategy initialization timed out".into());
            }
            match bun.read(POLL_INTERVAL)? {
                Some(RunnerMessage::Ready {
                    version: PROTOCOL_VERSION,
                }) => return Ok(bun),
                Some(RunnerMessage::StartupFailed {
                    version: PROTOCOL_VERSION,
                    error,
                }) => {
                    return Err(format!("Cannot load strategy scripts: {error}"));
                }
                None => {}
                _ => return Err("Expected Bun readiness receipt".into()),
            }
        }
    }

    pub fn send(&self, value: Value) -> Result<(), String> {
        send_json(&self.input, value)
    }

    pub fn respond(
        &self,
        run_id: &str,
        request_id: u64,
        result: Result<(), String>,
    ) -> Result<(), String> {
        let mut response = json!({
            "version": PROTOCOL_VERSION, "event": "response",
            "runId": run_id, "requestId": request_id, "ok": result.is_ok(),
        });
        if let Err(error) = result {
            response["error"] = error.into();
        }
        self.send(response)
    }

    pub fn reset_output(&mut self) {
        self.output_bytes = 0;
    }

    // Only startup and shutdown may wait. Update always passes Duration::ZERO.
    pub fn read(&mut self, wait: Duration) -> Result<Option<RunnerMessage>, String> {
        let events = self.events.get().as_ref().unwrap();
        for _ in 0..64 {
            match events.recv_timeout(wait) {
                Ok(WorkerEvent::Error(error)) => return Err(error),
                Ok(WorkerEvent::Closed) => {
                    self.streams -= 1;
                    if self.streams == 0 {
                        return Err("Resident Bun output channel has been disconnected".into());
                    }
                }
                Ok(WorkerEvent::Line { bytes, message }) => {
                    self.output_bytes += bytes;
                    if self.output_bytes > MAX_OUTPUT_BYTES {
                        return Err("Script cumulative output exceeds 1 MiB".into());
                    }
                    if message.is_some() {
                        return Ok(message);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("Runner disconnected".into());
                }
            }
            if !wait.is_zero() {
                break;
            }
        }
        Ok(None)
    }

    pub fn shutdown(&mut self) -> Result<(), String> {
        self.send(json!({"version": PROTOCOL_VERSION, "event": "shutdown"}))?;
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(2) {
            match self.read(POLL_INTERVAL)? {
                Some(RunnerMessage::Stopped {
                    version: PROTOCOL_VERSION,
                }) => return Ok(()),
                None => {}
                Some(_) => return Err("Expected Bun shutdown receipt".into()),
            }
        }
        Err("Strategy shutdown timed out".into())
    }
}

impl Drop for Bun {
    fn drop(&mut self) {
        // Unblock producers before killing the process tree and joining pipe readers.
        self.events.get().take();
        self.input.take();
        self.process.take();
        for thread in self.threads.drain(..) {
            if thread.join().is_err() {
                eprintln!("[Reaction] Bun standard stream thread exited unexpectedly");
            }
        }
    }
}

fn send_json(
    input: &Option<mpsc::SyncSender<Vec<u8>>>,
    value: serde_json::Value,
) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(&value).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    input
        .as_ref()
        .ok_or("Bun input channel has been closed")?
        .try_send(bytes)
        .map_err(|error| format!("Failed to send resident Bun command: {error}"))
}

fn read_output(pipe: impl Read, diagnostic: bool, events: mpsc::SyncSender<WorkerEvent>) {
    let mut reader = BufReader::new(pipe);
    let max_line_bytes = if diagnostic {
        MAX_LINE_BYTES
    } else {
        MAX_OUTPUT_BYTES
    };
    loop {
        let mut bytes = Vec::new();
        match reader
            .by_ref()
            .take((max_line_bytes + 1) as u64)
            .read_until(b'\n', &mut bytes)
        {
            Ok(0) => {
                let _ = events.send(WorkerEvent::Closed);
                break;
            }
            Ok(_) if bytes.len() > max_line_bytes => {
                let _ = events.send(WorkerEvent::Error(
                    if diagnostic {
                        "Script diagnostic line exceeds 16 KiB"
                    } else {
                        "Script protocol message exceeds 1 MiB"
                    }
                    .into(),
                ));
                break;
            }
            Ok(_) => match String::from_utf8(bytes) {
                Ok(text) => {
                    let message = if diagnostic {
                        eprint!("[Reaction] {text}");
                        None
                    } else {
                        match serde_json::from_str(&text) {
                            Ok(message) => Some(message),
                            Err(error) => {
                                let _ = events.send(WorkerEvent::Error(format!(
                                    "Bun protocol error: {error}"
                                )));
                                break;
                            }
                        }
                    };
                    if events
                        .send(WorkerEvent::Line {
                            bytes: text.len(),
                            message,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                Err(_) => {
                    let _ = events.send(WorkerEvent::Error(
                        "Script output is not valid UTF-8".into(),
                    ));
                    break;
                }
            },
            Err(error) => {
                let _ = events.send(WorkerEvent::Error(format!(
                    "Failed to read script output: {error}"
                )));
                break;
            }
        }
    }
}
