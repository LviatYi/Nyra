mod execution;
mod host;

use execution::NativeOperation;

use super::{
    PROTOCOL_VERSION, RunState, SdkExecution, SdkInstruction, dispatch_sdk_instruction,
    process_job::ScriptSlot, storage, validate_sdk_instruction,
};
use crate::{
    controller::{
        JobManager,
        events::{Tasks, timestamp},
    },
    job::JobConfig,
    perception::ImpressionStore,
    sensation::tip_overlay::OverlayPresentation,
    strategy::{Hook, Operation, Project, StepAction, TipText, Trigger},
};
use bevy::{
    ecs::system::NonSendMarker,
    prelude::*,
    tasks::{IoTaskPool, Task, block_on},
};
use host::{Bun, RunnerMessage};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Default, Clone, Copy)]
pub struct DebugOptions {
    pub trace: bool,
    pub inspector: Option<&'static str>,
}

pub(crate) struct Loaded {
    runner: ReactionRunner,
    tasks: Tasks,
    manager: JobManager,
    jobs: JobConfig,
}

impl Loaded {
    pub fn open(
        entry: &Path,
        script: Option<PathBuf>,
        impressions: ImpressionStore,
        interactive: bool,
        debug: DebugOptions,
    ) -> Result<Self, String> {
        let cwd = entry.parent().ok_or("Expected a project file")?.to_owned();
        let project = Project::load(entry, script.as_deref())?;
        let startup = Instant::now();
        let mut storage = storage::Storage::default();
        if !project.standalone {
            storage.open(&cwd, &project.namespace)?;
            storage.refresh();
        }
        let bun = if project.bindings.is_empty() {
            None
        } else {
            let executable = std::env::current_exe().map_err(|e| e.to_string())?;
            let runtime_dir = executable.parent().unwrap().join("runtime");
            Some(Bun::start(&runtime_dir, &cwd, &project, debug)?)
        };
        let mut manager = JobManager::default();
        let mut tasks = Tasks::new(
            project.registry,
            &cwd,
            &impressions,
            interactive,
            debug.trace,
            &mut manager,
        )?;
        let mut jobs = JobConfig(project.jobs);
        let mut runner = ReactionRunner {
            cwd,
            impressions,
            debug,
            timeout: if debug.inspector.is_some() {
                Duration::MAX
            } else {
                Duration::from_millis(project.timeout_ms)
            },
            storage,
            bun,
            cancelled: Arc::new(AtomicBool::new(false)),
            status: RunState::Idle,
            tip_text: None,
            manual: None,
            active: None,
            invocation: None,
            action: None,
            flush: None,
            cleanup: None,
            sequence: 0,
            cursor: 0,
        };
        // Loading runs before the window opens or on the editor's reload thread.
        let mut frame = Frame {
            loading: true,
            tasks: &mut tasks,
            jobs: &mut jobs,
            manager: &mut manager,
            text_changed: false,
        };
        for i in 0..frame.jobs.0.jobs.len() {
            if frame.tasks.render[i] {
                runner.render(&mut frame, i)?;
                while runner.invocation.is_some() {
                    if debug.inspector.is_none() && startup.elapsed() >= STARTUP_TIMEOUT {
                        return Err("Strategy initialization timed out".into());
                    }
                    runner.receive(&mut frame, super::POLL_INTERVAL)?;
                }
            }
        }
        Ok(Self {
            runner,
            tasks,
            manager,
            jobs,
        })
    }

    pub fn install(self, world: &mut World) {
        world.insert_resource(self.runner);
        world.insert_resource(self.tasks);
        world.insert_resource(self.manager);
        world.insert_resource(self.jobs);
    }
}

struct Frame<'a> {
    loading: bool,
    text_changed: bool,
    tasks: &'a mut Tasks,
    jobs: &'a mut JobConfig,
    manager: &'a mut JobManager,
}

struct Invocation {
    id: u64,
    index: usize,
    hook: Hook,
    slot: usize,
    started: Instant,
}

struct ActiveRun {
    index: usize,
    run_id: String,
    manual: bool,
    started_at: Instant,
    next_request_id: u64,
    step: usize,
    outputs: serde_json::Map<String, Value>,
    outcome: Option<RunState>,
    _slot: Option<ScriptSlot>,
}

enum Action {
    Ready(Result<(), String>),
    Running(Pin<Box<dyn Future<Output = Result<(), String>> + Send + Sync>>),
}

struct PendingAction {
    action: Action,
    sdk: Option<(Invocation, u64)>,
}

#[derive(Resource)]
pub struct ReactionRunner {
    cwd: PathBuf,
    impressions: ImpressionStore,
    debug: DebugOptions,
    timeout: Duration,
    storage: storage::Storage,
    bun: Option<Bun>,
    cancelled: Arc<AtomicBool>,
    status: RunState,
    tip_text: Option<String>,
    manual: Option<(String, String)>,
    active: Option<ActiveRun>,
    invocation: Option<Invocation>,
    action: Option<PendingAction>,
    flush: Option<Task<(storage::Storage, Result<Option<Value>, String>)>>,
    cleanup: Option<Task<()>>,
    sequence: u64,
    cursor: usize,
}

pub(crate) fn poll_action(mut runner: ResMut<ReactionRunner>) {
    if let Some(action) = &mut runner.action {
        action.poll();
    }
}

pub(crate) fn advance(
    _main_thread: NonSendMarker,
    mut runner: ResMut<ReactionRunner>,
    mut tasks: ResMut<Tasks>,
    mut manager: ResMut<JobManager>,
    mut jobs: ResMut<JobConfig>,
    mode: Res<OverlayPresentation>,
) {
    let mut frame = Frame {
        loading: false,
        tasks: &mut tasks,
        manager: &mut manager,
        jobs: jobs.bypass_change_detection(),
        text_changed: false,
    };
    if let Err(error) = runner.tick(&mut frame, *mode == OverlayPresentation::Editor) {
        frame.tasks.interactive = false;
        runner.fail(error);
    }
    if frame.text_changed {
        jobs.set_changed();
    }
}

impl ReactionRunner {
    pub fn start(&mut self, strategy_id: &str) -> Result<String, String> {
        if let RunState::Failed(error) = &self.status {
            return Err(error.clone());
        }
        if self.is_busy() {
            return Err("Another reaction is running or cleaning up".into());
        }
        self.sequence += 1;
        let id = format!("{}-{}", std::process::id(), self.sequence);
        self.manual = Some((strategy_id.to_owned(), id.clone()));
        self.tip_text = None;
        self.status = RunState::Running;
        Ok(id)
    }

    pub fn status(&self) -> &RunState {
        &self.status
    }

    pub fn tip_text(&self) -> Option<&str> {
        self.tip_text.as_deref()
    }

    pub fn is_busy(&self) -> bool {
        self.manual.is_some() || self.active.is_some() || self.cleanup.is_some()
    }

    pub fn snapshot(&self) -> std::collections::BTreeMap<String, Value> {
        self.storage.snapshot()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    fn tick(&mut self, frame: &mut Frame, paused: bool) -> Result<(), String> {
        if matches!(self.status, RunState::Failed(_)) {
            if self.flush.as_ref().is_some_and(Task::is_finished) {
                self.storage = block_on(self.flush.take().unwrap()).0;
            }
            if self.cleanup.as_ref().is_some_and(Task::is_finished) && self.flush.is_none() {
                block_on(self.cleanup.take().unwrap());
                self.active = None;
            }
            return Ok(());
        }
        if let Some(active) = &self.active
            && active.started_at.elapsed() >= self.timeout
        {
            return Err(format!(
                "Script execution timed out ({} ms)",
                self.timeout.as_millis()
            ));
        }
        if !self.receive(frame, Duration::ZERO)? {
            return Ok(());
        }
        if paused {
            return Ok(());
        }
        if self.storage.changed() {
            self.storage.refresh();
            for (i, render) in frame.tasks.render.iter_mut().enumerate() {
                *render |= frame.manager.eligible(i);
            }
        }

        if self.invocation.is_none() {
            self.advance_plan(frame)?;
        }

        // Static tips never wait behind a script, even when Bun is busy.
        for i in 0..frame.tasks.render.len() {
            if frame.tasks.render[i] && frame.tasks.registry.entries[i].callbacks.is_empty() {
                self.render(frame, i)?;
            }
        }
        if self.bun.is_some() && self.invocation.is_none() {
            self.next_callback(frame)?;
        }
        Ok(())
    }

    fn next_callback(&mut self, frame: &mut Frame) -> Result<(), String> {
        let count = frame.tasks.render.len();
        // Rotate through script detectors and tips so a fast poll cannot starve another task.
        for _ in 0..2 * count {
            let cursor = self.cursor;
            self.cursor = (cursor + 1) % (2 * count);
            let i = cursor / 2;
            if cursor % 2 == 0 {
                if let Some((slot, binding)) = frame.tasks.script_detector(i) {
                    return self.invoke(
                        frame,
                        i,
                        Hook::Detect,
                        binding,
                        slot,
                        json!({"index": slot}),
                    );
                }
            } else if frame.tasks.render[i] {
                return self.render(frame, i);
            }
        }
        Ok(())
    }

    fn fail(&mut self, error: String) {
        eprintln!("[Reaction] {error}");
        self.status = RunState::Failed(error);
        self.cancel();
        self.manual = None;
        self.invocation = None;
        let bun = self.bun.take();
        let action = self.action.take();
        self.cleanup = Some(IoTaskPool::get().spawn(async move {
            drop(bun);
            if let Some(PendingAction {
                action: Action::Running(task),
                ..
            }) = action
            {
                let _ = task.await;
            }
        }));
    }

    pub fn shutdown(&mut self) -> Result<(), String> {
        self.cancel();
        if let Some(task) = self.cleanup.take() {
            block_on(task);
        }
        if let Some(PendingAction {
            action: Action::Running(task),
            ..
        }) = self.action.take()
        {
            let _ = block_on(task);
        }
        if let Some(task) = self.flush.take() {
            self.storage = block_on(task).0;
        }
        let mut result = Ok(());
        if let Some(mut bun) = self.bun.take()
            && self.active.is_none()
            && self.invocation.is_none()
        {
            result = bun.shutdown();
        }
        self.active = None;
        if self.debug.inspector.is_none() {
            self.storage.flush()?;
        }
        result
    }
}

impl Drop for ReactionRunner {
    fn drop(&mut self) {
        if !self.cancelled.load(Ordering::Acquire)
            || self.active.is_some()
            || self.bun.is_some()
            || self.cleanup.is_some()
            || self.flush.is_some()
        {
            if let Err(error) = self.shutdown() {
                eprintln!("[Reaction] {error}");
            }
        }
    }
}

impl ReactionRunner {
    fn invoke(
        &mut self,
        frame: &Frame,
        index: usize,
        hook: Hook,
        binding: usize,
        slot: usize,
        payload: Value,
    ) -> Result<(), String> {
        debug_assert!(self.invocation.is_none());
        self.sequence += 1;
        let command = json!({
            "activation": frame.tasks.activations[index],
            "version": PROTOCOL_VERSION, "event": "invoke", "invocationId": self.sequence,
            "binding": binding, "callback": hook, "payload": payload,
            "nextRequestId": self.active.as_ref().map(|run| run.next_request_id),
            "runId": self.active.as_ref().map(|run| &run.run_id),
        });
        if self.debug.trace {
            eprintln!(
                "[Strategy {}] {command}",
                frame.tasks.registry.entries[index].id
            );
        }
        let bun = self.bun.as_mut().ok_or("Script runtime is unavailable")?;
        if self.active.is_none() {
            bun.reset_output();
        }
        bun.send(command)?;
        self.invocation = Some(Invocation {
            id: self.sequence,
            index,
            hook,
            slot,
            started: Instant::now(),
        });
        Ok(())
    }

    fn storage_reply(&self, result: Result<Option<Value>, String>) -> Result<(), String> {
        let mut reply = json!({
            "version": PROTOCOL_VERSION, "event": "storageResult", "ok": result.is_ok(),
        });
        match result {
            Ok(Some(data)) => reply["value"] = data,
            Ok(None) => {}
            Err(error) => reply["error"] = error.into(),
        }
        self.bun.as_ref().unwrap().send(reply)
    }

    fn receive(&mut self, frame: &mut Frame, wait: Duration) -> Result<bool, String> {
        if let Some(call) = &self.invocation
            && call.started.elapsed() >= self.timeout
        {
            return Err(format!("Strategy {}.{:?} timed out", call.index, call.hook));
        }
        if self.flush.as_ref().is_some_and(|task| task.is_finished()) {
            let (storage, result) = block_on(self.flush.take().unwrap());
            self.storage = storage;
            self.storage_reply(result)?;
        }
        if self.flush.is_some() {
            return Ok(false);
        }
        let Some(bun) = &mut self.bun else {
            return Ok(true);
        };
        let Some(message) = bun.read(wait)? else {
            return Ok(true);
        };
        let call = self
            .invocation
            .as_ref()
            .ok_or("Unexpected idle Bun message")?;
        let index = call.index;
        match message {
            RunnerMessage::Returned {
                version: PROTOCOL_VERSION,
                invocation_id,
                value,
                error,
            } if invocation_id == call.id => {
                let call = self.invocation.take().unwrap();
                if self.debug.trace {
                    eprintln!(
                        "[Strategy {index}] #{} {:?} {:?} result={value} error={error:?}",
                        call.id,
                        call.hook,
                        call.started.elapsed()
                    );
                }
                let result = match error {
                    Some(error) => Err(format!(
                        "{}.{:?}: {error}",
                        frame.tasks.registry.entries[index].id, call.hook
                    )),
                    None => Ok(value),
                };
                match call.hook {
                    Hook::Execute => self.step_result(frame, result),
                    Hook::Detect => {
                        let matched = match result {
                            Ok(Value::Bool(value)) => Some(value),
                            Ok(Value::Null) => None,
                            Ok(_) => {
                                eprintln!("[Task {index}] detector must return boolean or null");
                                None
                            }
                            Err(error) => {
                                eprintln!("[Task {index}] {error}");
                                None
                            }
                        };
                        frame
                            .tasks
                            .detected(frame.manager, index, call.slot, matched);
                    }
                    Hook::Visible => match result {
                        Ok(Value::Bool(true)) => self.render_text(frame, index)?,
                        Ok(Value::Bool(false)) => self.present(frame, index, Ok(None))?,
                        Ok(_) => self.present(
                            frame,
                            index,
                            Err("tip.visible must return a boolean".into()),
                        )?,
                        Err(error) => self.present(frame, index, Err(error))?,
                    },
                    Hook::TipText => {
                        let text = result.and_then(|value| match value {
                            Value::String(text) if !text.trim().is_empty() => Ok(Some(text)),
                            _ => Err("tip.text must return non-empty text".into()),
                        });
                        self.present(frame, index, text)?;
                    }
                }
            }
            RunnerMessage::Storage {
                version: PROTOCOL_VERSION,
                strategy_id,
                operation,
            } if strategy_id == frame.tasks.registry.entries[index].id => {
                let result = if self.debug.inspector.is_some()
                    && matches!(operation, storage::Operation::Flush)
                {
                    Err("Storage cannot be flushed in inspector mode".into())
                } else if matches!(call.hook, Hook::TipText | Hook::Visible)
                    && !matches!(operation, storage::Operation::Get { .. })
                {
                    Err("Tip callbacks can only read state".into())
                } else if matches!(operation, storage::Operation::Flush) {
                    let mut storage = std::mem::take(&mut self.storage);
                    self.flush = Some(IoTaskPool::get().spawn(async move {
                        let result = storage.access(operation);
                        (storage, result)
                    }));
                    return Ok(false);
                } else {
                    self.storage.access(operation)
                };
                self.storage_reply(result)?;
            }
            RunnerMessage::Call {
                version: PROTOCOL_VERSION,
                run_id,
                request_id,
                instruction,
            } if call.hook == Hook::Execute => {
                let run = self.active.as_mut().ok_or("SDK call without a reaction")?;
                if run.run_id != run_id
                    || request_id != run.next_request_id
                    || request_id > 9_007_199_254_740_991
                {
                    return Err("SDK call run ID or request ID does not match".into());
                }
                run.next_request_id += 1;
                let parent = self.invocation.take().unwrap();
                self.native(
                    NativeOperation::Sdk(instruction),
                    Some((parent, request_id)),
                )?;
            }
            _ => return Err(format!("Unexpected response for strategy {index}")),
        }
        Ok(true)
    }

    fn render(&mut self, frame: &mut Frame, i: usize) -> Result<(), String> {
        frame.tasks.render[i] = false;
        let task = &frame.tasks.registry.entries[i];
        if let Some(&binding) = task.callbacks.get(&Hook::Visible) {
            self.invoke(frame, i, Hook::Visible, binding, 0, Value::Null)
        } else {
            self.render_text(frame, i)
        }
    }

    fn render_text(&mut self, frame: &mut Frame, i: usize) -> Result<(), String> {
        let task = &frame.tasks.registry.entries[i];
        if let Some(&binding) = task.callbacks.get(&Hook::TipText) {
            return self.invoke(frame, i, Hook::TipText, binding, 0, Value::Null);
        }
        let text = match &task.presentation {
            None => None,
            Some(tip) => {
                if let Some(TipText::Static(template)) = &tip.text {
                    let mut parts = template.split("${");
                    let mut text = parts.next().unwrap_or_default().to_owned();
                    for part in parts {
                        let Some((key, suffix)) = part.split_once('}') else {
                            return self.present(
                                frame,
                                i,
                                Err("Missing closing brace in tip text".into()),
                            );
                        };
                        match self
                            .storage
                            .access(storage::Operation::Get { key: key.into() })?
                        {
                            Some(Value::String(value)) => text.push_str(&value),
                            Some(value) => text.push_str(&value.to_string()),
                            None => text.push('—'),
                        }
                        text.push_str(suffix);
                    }
                    Some(text)
                } else {
                    Some(frame.jobs.0.jobs[i].tip().text.clone())
                }
            }
        };
        self.present(frame, i, Ok(text))
    }

    fn present(
        &mut self,
        frame: &mut Frame,
        i: usize,
        text: Result<Option<String>, String>,
    ) -> Result<(), String> {
        let finishing = self
            .active
            .as_ref()
            .is_some_and(|run| run.index == i && run.outcome.is_some());
        let visible = match text {
            Ok(text) => text,
            Err(error) => {
                if finishing {
                    let outcome = &mut self.active.as_mut().unwrap().outcome;
                    if !matches!(outcome, Some(RunState::ScriptFailed(_))) {
                        *outcome = Some(RunState::ScriptFailed(error));
                    }
                } else if frame.loading {
                    return Err(error);
                } else {
                    eprintln!("[Task {i}] {error}");
                }
                None
            }
        };
        frame.manager.set_hidden(i, visible.is_none());
        if let Some(text) = &visible
            && let Some(job) = frame.jobs.0.jobs.get_mut(i)
            && job.tip().text != *text
        {
            job.tip_mut().text.clone_from(text);
            frame.text_changed = true;
        }
        if finishing {
            let run = self.active.take().unwrap();
            let outcome = run.outcome.unwrap();
            let task = &frame.tasks.registry.entries[i];
            if matches!(task.trigger, Trigger::Hotkey { .. }) && outcome == RunState::Completed {
                frame.manager.show(i, task);
            }
            if self.debug.trace {
                eprintln!("[Strategy {}] {} {outcome:?}", task.id, run.run_id);
            }
            if let RunState::ScriptFailed(error) = &outcome {
                eprintln!("[Reaction {}] {error}", run.run_id);
            }
            if run.manual {
                self.status = outcome;
                if !frame.tasks.interactive {
                    self.tip_text = visible;
                }
            }
        }
        Ok(())
    }
}
