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

use crate::controller::events::{EventSource, Signal, Updates};
use crate::job::Jobs;
use crate::strategy::{Hook, Operation, Project, Registry, StepAction};
use bevy::prelude::Resource;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    MAX_LINE_BYTES, MAX_OUTPUT_BYTES, POLL_INTERVAL, PROTOCOL_VERSION, RunState, RunStatus,
    SdkExecution, SdkInstruction, dispatch_sdk_instruction,
    process_job::{ProcessJob, ScriptSlot},
    respond, storage, validate_sdk_instruction,
};

mod host;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Default, Clone, Copy)]
pub struct DebugOptions {
    pub trace: bool,
    pub inspector: Option<&'static str>,
}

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
    Variable {
        version: u32,
        strategy_id: String,
        key: String,
        value: Value,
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

struct ActiveRun {
    run_id: String,
    started_at: Instant,
    next_request_id: u64,
    _slot: Option<ScriptSlot>,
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
        debug: DebugOptions,
    ) -> Result<(Self, Jobs), String> {
        let executable = std::env::current_exe()
            .map_err(|error| format!("Unable to locate Nyra installation directory: {error}"))?;
        let runtime_dir = executable.parent().unwrap().join("runtime");
        let project = Project::load(entry, script.as_deref())?;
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
            if !project.bindings.is_empty() && !path.is_file() {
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
                    project,
                    event_rx,
                    worker_events,
                    &worker_status,
                    &worker_cancelled,
                    interactive,
                    debug,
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

        let registration = if debug.inspector.is_some() {
            startup_rx
                .recv()
                .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        } else {
            startup_rx.recv_timeout(STARTUP_TIMEOUT)
        };
        match registration {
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
                let _ = event_tx.send(WorkerEvent::Command(WorkerCommand::Shutdown));
                let _ = worker.join();
                Err("Strategy initialization timed out".into())
            }
        }
    }

    pub fn take_tip_text(&self) -> Option<(String, String)> {
        self.status.lock().unwrap().tip_text.take()
    }

    pub fn start(&mut self, strategy_id: &str) -> Result<String, String> {
        self.poll();
        if self.is_busy() {
            return Err("Another reaction is running or cleaning up".into());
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
                RunState::Failed(format!("Unable to start reaction: {error}"));
            return Err(format!("Unable to start reaction: {error}"));
        }
        Ok(run_id)
    }

    pub fn status(&self) -> RunStatus {
        self.status.lock().unwrap().clone()
    }

    pub fn is_busy(&self) -> bool {
        self.updates.lock().unwrap().executing_flow
            || matches!(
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
    project: Project,
    event_rx: mpsc::Receiver<WorkerEvent>,
    event_tx: mpsc::SyncSender<WorkerEvent>,
    status: &Mutex<RunStatus>,
    cancelled: &Arc<AtomicBool>,
    interactive: bool,
    debug: DebugOptions,
    updates: Arc<Mutex<Updates>>,
    impressions: &crate::perception::ImpressionStore,
    startup: &mpsc::SyncSender<Result<Jobs, String>>,
) -> Result<(), String> {
    if project.bindings.is_empty() {
        return host::Host {
            input: &None,
            events: &event_rx,
            status,
            cancelled,
            cwd,
            impressions,
            updates,
            debug,
        }
        .run(project, interactive, startup);
    }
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

    let loop_result = host::Host {
        input: &input_tx,
        events: &event_rx,
        status,
        cancelled,
        cwd,
        impressions,
        updates,
        debug,
    }
    .run(project, interactive, startup);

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

enum NativeOperation {
    Sdk(SdkInstruction),
    Step { id: String, action: StepAction },
}

struct NativeCall {
    run_id: String,
    operation: NativeOperation,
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
                    let result = match call.operation {
                        NativeOperation::Sdk(instruction) => {
                            execute_instruction(&execution, &call.run_id, instruction)
                        }
                        NativeOperation::Step { id, action } => {
                            execute_step(&execution, &call.run_id, &id, action)
                        }
                    };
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

fn execute_step(
    execution: &SdkExecution<'_>,
    run_id: &str,
    id: &str,
    action: StepAction,
) -> Result<(), String> {
    use super::sdk_types::{ActionStep, ClickInput, DragInput, InputAction, LogInput};
    execution.check()?;
    let action = match action {
        StepAction::Delay { duration_ms } => {
            return execution.delay(Duration::from_millis(duration_ms));
        }
        StepAction::Wait { condition } => {
            return super::action::wait_condition(execution, condition);
        }
        StepAction::Click { position, repeat } => InputAction::Click(ClickInput {
            point: position,
            repeat,
        }),
        StepAction::Drag {
            from,
            to,
            duration_ms,
        } => InputAction::Drag(DragInput {
            from,
            to,
            duration_ms,
        }),
        StepAction::Log { message } => InputAction::Log(LogInput { message }),
        StepAction::Script { .. } | StepAction::Branch { .. } | StepAction::Set { .. } => {
            return Err("Unexpected control operation on native worker".into());
        }
    };
    let step = ActionStep {
        before: None,
        action,
        after: None,
        message: None,
    };
    super::execute_action(execution, run_id, &format!("Step {id}"), step)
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
