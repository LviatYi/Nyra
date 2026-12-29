use std::{
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::controller::events::{EventSource, Subscription, Updates};
use crate::job::{Job, Jobs};
use bevy::prelude::Resource;
use serde::Deserialize;

use super::{
    MAX_LINE_BYTES, MAX_OUTPUT_BYTES, POLL_INTERVAL, PROTOCOL_VERSION, RunState, RunStatus,
    SdkExecution, SdkInstruction, dispatch_sdk_instruction,
    process_job::{ProcessJob, ScriptSlot},
    respond, storage, validate_sdk_instruction,
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

enum WorkerCommand {
    Run { run_id: String, strategy_id: String },
    Shutdown,
}

enum WorkerEvent {
    Command(WorkerCommand),
    Line { diagnostic: bool, text: String },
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
enum RunnerMessage {
    Ready {
        version: u32,
        jobs: Vec<Job>,
        timeout_ms: u64,
        subscriptions: Vec<Subscription>,
    },
    Handled {
        version: u32,
        index: usize,
        tip_text: Option<String>,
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
    Completed {
        version: u32,
        run_id: String,
        tip_text: Option<String>,
    },
    Skipped {
        version: u32,
        run_id: String,
        tip_text: Option<String>,
    },
    Failed {
        version: u32,
        run_id: String,
        tip_text: Option<String>,
        error: String,
    },
    Call {
        version: u32,
        run_id: String,
        request_id: u64,
        instruction: SdkInstruction,
    },
}

struct ActiveRun {
    run_id: String,
    strategy_id: String,
    started_at: Instant,
    next_request_id: u64,
    _slot: ScriptSlot,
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

/// A Bun process preloaded with every configured macro and kept for the Bevy app lifetime.
#[derive(Resource)]
pub struct ReactionRunner {
    pub(crate) updates: Arc<Mutex<Updates>>,
    sequence: u64,
    status: Arc<Mutex<RunStatus>>,
    cancelled: Arc<AtomicBool>,
    events: Option<mpsc::SyncSender<WorkerEvent>>,
    worker: Option<JoinHandle<()>>,
}

impl ReactionRunner {
    pub fn new(
        entry: &Path,
        script: Option<PathBuf>,
        impressions: crate::perception::ImpressionStore,
        interactive: bool,
    ) -> Result<(Self, Jobs), String> {
        let executable = std::env::current_exe()
            .map_err(|error| format!("Unable to locate Nyra installation directory: {error}"))?;
        let runtime_dir = executable.parent().unwrap().join("runtime");
        let entry = entry.to_path_buf();
        let cwd = entry
            .parent()
            .ok_or("Expected a project file")?
            .to_path_buf();
        let status = Arc::new(Mutex::new(RunStatus {
            run_id: None,
            state: RunState::Idle,
            tip_text: None,
        }));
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
        let (startup_tx, startup_rx) = mpsc::sync_channel(1);
        let updates = Arc::new(Mutex::new(Updates::default()));
        let worker_updates = updates.clone();
        let worker_status = status.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = cancelled.clone();
        let worker_events = event_tx.clone();
        let worker = thread::Builder::new()
            .name("reaction-runner".into())
            .spawn(move || {
                let result = run_worker(
                    &runtime_dir,
                    &cwd,
                    &entry,
                    script.as_deref(),
                    event_rx,
                    worker_events,
                    &worker_status,
                    &worker_cancelled,
                    interactive,
                    worker_updates,
                    &impressions,
                    &startup_tx,
                );
                if let Err(error) = result {
                    let _ = startup_tx.try_send(Err(error.clone()));
                    worker_status.lock().unwrap().state = RunState::Failed(error);
                }
            })
            .map_err(|error| {
                format!("Unable to start resident script management thread: {error}")
            })?;

        match startup_rx.recv_timeout(STARTUP_TIMEOUT) {
            Ok(Ok(jobs)) => Ok((
                Self {
                    updates,
                    sequence: 0,
                    status,
                    cancelled,
                    events: Some(event_tx),
                    worker: Some(worker),
                },
                jobs,
            )),
            Ok(Err(error)) => {
                let _ = worker.join();
                Err(error)
            }
            Err(_) => {
                let _ = event_tx.try_send(WorkerEvent::Command(WorkerCommand::Shutdown));
                let _ = worker.join();
                Err("Waiting for resident Bun initialization timed out".into())
            }
        }
    }

    pub fn take_tip_text(&self) -> Option<(String, String)> {
        self.status.lock().unwrap().tip_text.take()
    }

    pub fn start(&mut self, strategy_id: &str) -> Result<String, String> {
        self.poll();
        if self.is_busy() {
            return Err(
                "A TS script is already running or cleaning up, this trigger is rejected".into(),
            );
        }
        let events = self
            .events
            .as_ref()
            .ok_or("The strategy runtime is unavailable")?;
        self.sequence += 1;
        self.cancelled.store(false, Ordering::Release);
        let run_id = format!("{}-{}", std::process::id(), self.sequence);
        {
            let mut status = self.status.lock().unwrap();
            status.run_id = Some(run_id.clone());
            status.state = RunState::Running;
        }
        if let Err(error) = events.try_send(WorkerEvent::Command(WorkerCommand::Run {
            run_id: run_id.clone(),
            strategy_id: strategy_id.to_owned(),
        })) {
            self.status.lock().unwrap().state =
                RunState::Failed(format!("Unable to trigger resident Bun: {error}"));
            return Err(format!("Unable to trigger resident Bun: {error}"));
        }
        Ok(run_id)
    }

    pub fn status(&self) -> RunStatus {
        self.status.lock().unwrap().clone()
    }

    pub fn is_busy(&self) -> bool {
        matches!(
            self.status().state,
            RunState::Running | RunState::CleaningUp
        )
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn poll(&mut self) {
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            let worker = self.worker.take().unwrap();
            if worker.join().is_err() {
                self.status.lock().unwrap().state = RunState::Failed(
                    "Resident script management thread exited unexpectedly".into(),
                );
            }
            self.events.take();
        }
    }

    pub fn shutdown(&mut self) -> Result<(), String> {
        self.cancel();
        if let Some(events) = self.events.take() {
            let _ = events.send(WorkerEvent::Command(WorkerCommand::Shutdown));
        }
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| "Resident script management thread exited unexpectedly")?;
        }
        match self.status().state {
            RunState::Failed(error) => Err(error),
            _ => Ok(()),
        }
    }
}

impl Drop for ReactionRunner {
    fn drop(&mut self) {
        if self.worker.is_some()
            && let Err(error) = self.shutdown()
        {
            eprintln!("[Reaction] {error}");
        }
    }
}

fn run_worker(
    runtime_dir: &Path,
    cwd: &Path,
    entry: &Path,
    script: Option<&Path>,
    event_rx: mpsc::Receiver<WorkerEvent>,
    event_tx: mpsc::SyncSender<WorkerEvent>,
    status: &Mutex<RunStatus>,
    cancelled: &Arc<AtomicBool>,
    interactive: bool,
    updates: Arc<Mutex<Updates>>,
    impressions: &crate::perception::ImpressionStore,
    startup: &mpsc::SyncSender<Result<Jobs, String>>,
) -> Result<(), String> {
    let mut bun_config = std::ffi::OsString::from("--config=");
    bun_config.push(runtime_dir.join("bunfig.toml"));
    let mut command = Command::new(runtime_dir.join("bun.exe"));
    command
        .arg("--no-install")
        .arg("--no-env-file")
        .arg(bun_config)
        .arg("run")
        .arg(runtime_dir.join("runner.ts"))
        .arg(entry)
        .args(script)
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
    let child = command
        .spawn()
        .map_err(|error| format!("Unable to start Bun distributed with the program: {error}"))?;
    let mut process = ManagedProcess { child, job: None };
    process.job =
        Some(ProcessJob::attach(&process.child).map_err(|error| {
            format!("Unable to add Bun to the process management group: {error}")
        })?);
    let (input_tx, input_rx) = mpsc::sync_channel::<Vec<u8>>(1);
    let mut input_tx = Some(input_tx);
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

    input_tx
        .as_ref()
        .unwrap()
        .try_send(b"start\n".to_vec())
        .map_err(|error| format!("Unable to initialize Bun channel: {error}"))?;

    let mut storage = storage::Storage::default();
    let mut active = None::<ActiveRun>;
    let mut ready = false;
    let mut source = EventSource::default();
    let mut dispatch = None::<(usize, Instant)>;
    let mut pending_run = None;
    let mut shutdown = None::<Instant>;
    let mut stopping = false;
    let actions = NativeActions::new(cwd, cancelled, impressions)?;
    let mut waiting = None::<u64>;
    let mut indices = std::collections::HashMap::new();
    let mut timeout = Duration::ZERO;
    let mut output_bytes = 0usize;
    let mut open_output_streams = 2usize;
    let loop_result = loop {
        if let Some(run) = &active {
            let execution = SdkExecution {
                cancelled,
                started_at: run.started_at,
                timeout,
                base_dir: cwd,
                impressions,
            };
            if let Err(error) = execution.check() {
                break Err(error);
            }
        }
        if shutdown.is_some_and(|start| start.elapsed() > Duration::from_secs(2)) {
            break Err("Strategy shutdown timed out".into());
        }
        if let Some((index, started)) = dispatch {
            if started.elapsed() >= timeout {
                break Err(format!("Strategy {index} event handler timed out"));
            }
        } else if ready && !stopping {
            if shutdown.is_some() {
                send_json(
                    &input_tx,
                    serde_json::json!({"version": PROTOCOL_VERSION, "event": "shutdown"}),
                )?;
                stopping = true;
            } else {
                if let Some(request_id) = waiting {
                    match actions.results.try_recv() {
                        Ok(result) => {
                            let run = active.as_ref().ok_or("Missing SDK execution")?;
                            respond(&input_tx, &run.run_id, request_id, result)?;
                            waiting = None;
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            break Err("SDK worker exited".into());
                        }
                        Err(mpsc::TryRecvError::Empty) => {}
                    }
                }
                if pending_run.is_none()
                    && (active.is_none() || waiting.is_some())
                    && let Some((index, signal)) = source.next(&updates)
                {
                    send_json(
                        &input_tx,
                        serde_json::json!({
                            "version": PROTOCOL_VERSION, "event": "dispatch", "index": index, "signal": signal,
                        }),
                    )?;
                    dispatch = Some((index, Instant::now()));
                }
            }
        }
        let incoming = if dispatch.is_none() && !stopping && pending_run.is_some() {
            Ok(WorkerEvent::Command(pending_run.take().unwrap()))
        } else {
            event_rx.recv_timeout(POLL_INTERVAL)
        };
        match incoming {
            Ok(WorkerEvent::Command(WorkerCommand::Shutdown)) => {
                if !ready || active.is_some() {
                    break Ok(());
                }
                shutdown = Some(Instant::now());
            }
            Ok(WorkerEvent::Command(command @ WorkerCommand::Run { .. })) if dispatch.is_some() => {
                pending_run = Some(command);
            }
            Ok(WorkerEvent::Command(WorkerCommand::Run {
                run_id,
                strategy_id,
            })) => {
                if !ready || active.is_some() {
                    status.lock().unwrap().state = RunState::Failed(
                        "Resident Bun is not ready or a script is already running".into(),
                    );
                    continue;
                }
                let slot = match ScriptSlot::acquire() {
                    Ok(slot) => slot,
                    Err(error) => {
                        status.lock().unwrap().state = RunState::Failed(error);
                        continue;
                    }
                };
                let command = serde_json::json!({
                    "version": PROTOCOL_VERSION,
                    "event": "run",
                    "runId": &run_id,
                    "strategyId": &strategy_id,
                });
                send_json(&input_tx, command)?;
                output_bytes = 0;
                active = Some(ActiveRun {
                    run_id,
                    strategy_id,
                    started_at: Instant::now(),
                    next_request_id: 1,
                    _slot: slot,
                });
            }
            Ok(WorkerEvent::Error(error)) => break Err(error),
            Ok(WorkerEvent::Closed) => {
                open_output_streams = open_output_streams.saturating_sub(1);
                if open_output_streams == 0 {
                    break Err("Resident Bun output channel has been disconnected".into());
                }
            }
            Ok(WorkerEvent::Line { diagnostic, text }) => {
                output_bytes += text.len();
                if output_bytes > MAX_OUTPUT_BYTES {
                    break Err("Script cumulative output exceeds 1 MiB".into());
                }
                if diagnostic {
                    let run_id = active.as_ref().map_or("runner", |run| run.run_id.as_str());
                    eprint!("[Reaction {run_id}] {text}");
                    continue;
                }
                let message: RunnerMessage = serde_json::from_str(&text)
                    .map_err(|error| format!("Script stdout protocol error: {error}"))?;
                match message {
                    RunnerMessage::Ready {
                        version: PROTOCOL_VERSION,
                        jobs,
                        timeout_ms,
                        subscriptions,
                    } if !ready => {
                        if interactive {
                            source = EventSource::start(
                                &jobs,
                                subscriptions,
                                cwd,
                                impressions,
                                updates.clone(),
                            )?;
                            for (index, job) in jobs.iter().enumerate() {
                                if let Some(reaction) = &job.tip().reaction {
                                    indices.insert(reaction.id.clone(), index);
                                }
                            }
                        }
                        if timeout_ms == 0 {
                            break Err("timeoutMs must be positive".into());
                        }
                        timeout = Duration::from_millis(timeout_ms);
                        ready = true;
                        startup
                            .send(Ok(Jobs { jobs }))
                            .map_err(|_| "Nyra startup process was interrupted".to_string())?;
                    }
                    RunnerMessage::Stopped {
                        version: PROTOCOL_VERSION,
                    } if stopping => break Ok(()),
                    RunnerMessage::Handled {
                        version: PROTOCOL_VERSION,
                        index,
                        tip_text,
                        error,
                    } => {
                        if dispatch.take().map(|(id, _)| id) != Some(index) {
                            break Err("Unexpected strategy event receipt".into());
                        }
                        if let Some(error) = error {
                            eprintln!("[Strategy {index}] {error}");
                        } else if let Some(text) = tip_text {
                            updates.lock().unwrap().tip_text.insert(index, text);
                        }
                        if active.is_none() {
                            output_bytes = 0;
                        }
                    }
                    RunnerMessage::Storage {
                        version: PROTOCOL_VERSION,
                        strategy_id,
                        operation,
                    } => {
                        let result = storage.access(cwd, &strategy_id, operation);
                        let mut reply = serde_json::json!({
                            "version": PROTOCOL_VERSION,
                            "event": "storageResult",
                            "ok": result.is_ok(),
                        });
                        match result {
                            Ok(Some(data)) => reply["value"] = data,
                            Ok(None) => {}
                            Err(error) => reply["error"] = error.into(),
                        }
                        send_json(&input_tx, reply)?;
                    }
                    RunnerMessage::StartupFailed {
                        version: PROTOCOL_VERSION,
                        error,
                    } if !ready => {
                        break Err(format!("Resident Bun failed to load script: {error}"));
                    }
                    RunnerMessage::Call {
                        version: PROTOCOL_VERSION,
                        run_id,
                        request_id,
                        instruction,
                    } => {
                        let run = active
                            .as_mut()
                            .ok_or("Idle resident Bun sent an SDK call")?;
                        if run.run_id != run_id
                            || request_id != run.next_request_id
                            || request_id > 9_007_199_254_740_991
                        {
                            break Err("SDK call run ID or request ID does not match".into());
                        }
                        run.next_request_id += 1;
                        if waiting.is_some() || dispatch.is_some() {
                            break Err("Overlapping SDK calls".into());
                        }
                        actions.send(NativeCall {
                            run_id,
                            instruction,
                            timeout,
                            started_at: run.started_at,
                        })?;
                        waiting = Some(request_id);
                    }
                    message @ (RunnerMessage::Completed {
                        version: PROTOCOL_VERSION,
                        ..
                    }
                    | RunnerMessage::Skipped {
                        version: PROTOCOL_VERSION,
                        ..
                    }
                    | RunnerMessage::Failed {
                        version: PROTOCOL_VERSION,
                        ..
                    }) => {
                        let (run_id, tip_text, outcome) = match message {
                            RunnerMessage::Completed {
                                run_id, tip_text, ..
                            } => (run_id, tip_text, RunState::Completed),
                            RunnerMessage::Skipped {
                                run_id, tip_text, ..
                            } => (run_id, tip_text, RunState::Skipped),
                            RunnerMessage::Failed {
                                run_id,
                                tip_text,
                                error,
                                ..
                            } => {
                                eprintln!("[Reaction {run_id}] {error}");
                                (run_id, tip_text, RunState::ScriptFailed(error))
                            }
                            _ => unreachable!(),
                        };
                        let run = active.take().ok_or("Idle Bun reported macro completion")?;
                        if run.run_id != run_id || waiting.is_some() || dispatch.is_some() {
                            break Err("Invalid macro completion".into());
                        }
                        let mut status = status.lock().unwrap();
                        if let Some(index) = indices.get(&run.strategy_id) {
                            if let Some(text) = tip_text {
                                updates.lock().unwrap().tip_text.insert(*index, text);
                            }
                        } else {
                            status.tip_text = tip_text.map(|text| (run.strategy_id, text));
                        }
                        status.state = outcome;
                        output_bytes = 0;
                    }
                    _ => {
                        break Err(
                            "Resident Bun lifecycle message does not match or is duplicated".into(),
                        );
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break Err("Resident Bun management channel has been disconnected".into());
            }
        }
    };

    if active.is_some() {
        status.lock().unwrap().state = RunState::CleaningUp;
    }
    drop(event_rx);
    drop(input_tx.take());
    let kill_result = match process.child.try_wait() {
        Ok(Some(_)) => Ok(()),
        _ => process.child.kill(),
    };
    process.job.take();
    let wait_result = process.child.wait();
    let input_result = input_writer.join();
    let stdout_result = stdout_reader.join();
    let stderr_result = stderr_reader.join();
    if ready {
        storage.flush()?;
    }
    if let Err(error) = wait_result {
        return Err(format!(
            "Failed to reclaim Bun: {error}; kill result: {kill_result:?}; loop result: {loop_result:?}"
        ));
    }
    if input_result.is_err() || stdout_result.is_err() || stderr_result.is_err() {
        return Err("Bun standard stream thread exited unexpectedly".into());
    }
    loop_result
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

struct NativeCall {
    run_id: String,
    instruction: SdkInstruction,
    started_at: Instant,
    timeout: Duration,
}

struct NativeActions {
    sender: Option<mpsc::SyncSender<NativeCall>>,
    results: mpsc::Receiver<Result<(), String>>,
    cancelled: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl NativeActions {
    fn new(
        cwd: &Path,
        cancelled: &Arc<AtomicBool>,
        impressions: &crate::perception::ImpressionStore,
    ) -> Result<Self, String> {
        let (sender, calls) = mpsc::sync_channel::<NativeCall>(1);
        let (reply, results) = mpsc::sync_channel(1);
        let flag = cancelled.clone();
        let base_dir = cwd.to_path_buf();
        let store = impressions.clone();
        let worker = thread::Builder::new()
            .name("nyra-input".into())
            .spawn(move || {
                for call in calls {
                    let execution = SdkExecution {
                        cancelled: &flag,
                        started_at: call.started_at,
                        timeout: call.timeout,
                        base_dir: &base_dir,
                        impressions: &store,
                    };
                    let result = execute_instruction(&execution, &call.run_id, call.instruction);
                    if reply.send(result).is_err() {
                        break;
                    }
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(Self {
            sender: Some(sender),
            results,
            cancelled: cancelled.clone(),
            worker: Some(worker),
        })
    }

    fn send(&self, call: NativeCall) -> Result<(), String> {
        self.sender
            .as_ref()
            .unwrap()
            .try_send(call)
            .map_err(|error| format!("Cannot dispatch SDK call: {error}"))
    }
}

impl Drop for NativeActions {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn execute_instruction(
    execution: &SdkExecution<'_>,
    run_id: &str,
    instruction: SdkInstruction,
) -> Result<(), String> {
    if instruction.line == 0 {
        return Err("SDK call has an invalid source line".into());
    }
    validate_sdk_instruction(&instruction)
        .map_err(|error| format!("SDK call at line {} is invalid: {error}", instruction.line))?;
    let line = instruction.line;
    dispatch_sdk_instruction(execution, run_id, instruction)
        .map_err(|error| format!("SDK call at line {line} failed: {error}"))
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
                    if events.send(WorkerEvent::Line { diagnostic, text }).is_err() {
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
