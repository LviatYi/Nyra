use super::*;

mod flow;

pub(super) struct Host<'a> {
    pub input: &'a Option<mpsc::SyncSender<Vec<u8>>>,
    pub events: &'a mpsc::Receiver<WorkerEvent>,
    pub status: &'a Mutex<RunStatus>,
    pub cancelled: &'a Arc<AtomicBool>,
    pub cwd: &'a Path,
    pub impressions: &'a crate::perception::ImpressionStore,
    pub updates: Arc<Mutex<Updates>>,
    pub debug: DebugOptions,
}

type CallbackResult<T> = Result<Result<T, String>, String>;

struct Runtime<'a> {
    host: Host<'a>,
    registry: Registry,
    storage: storage::Storage,
    source: EventSource,
    actions: Option<NativeActions>,
    active: Option<ActiveRun>,
    pending: Option<WorkerCommand>,
    stopping: Option<Instant>,
    timeout: Duration,
    sequence: u64,
    output_bytes: usize,
    streams: usize,
    interactive: bool,
    ready: bool,
}

impl Host<'_> {
    pub(super) fn run(
        self,
        project: Project,
        interactive: bool,
        startup: &mpsc::SyncSender<Result<Jobs, String>>,
    ) -> Result<(), String> {
        let Project {
            registry,
            jobs,
            standalone,
            timeout_ms,
            ..
        } = project;
        let mut runtime = Runtime {
            host: self,
            registry,
            storage: storage::Storage::default(),
            source: EventSource::default(),
            actions: None,
            active: None,
            pending: None,
            stopping: None,
            timeout: STARTUP_TIMEOUT,
            sequence: 0,
            output_bytes: 0,
            streams: 2,
            interactive,
            ready: false,
        };
        let result = runtime.serve(jobs, standalone, timeout_ms, startup);
        if runtime.active.is_some() {
            runtime.host.status.lock().unwrap().state = RunState::CleaningUp;
        }
        runtime.actions.take();
        if runtime.ready && !runtime.inspecting() {
            runtime.storage.flush()?;
        }
        result
    }
}

impl Runtime<'_> {
    fn inspecting(&self) -> bool {
        self.host.debug.inspector.is_some()
    }

    fn serve(
        &mut self,
        mut jobs: Jobs,
        standalone: bool,
        timeout_ms: u64,
        startup: &mpsc::SyncSender<Result<Jobs, String>>,
    ) -> Result<(), String> {
        if self.host.input.is_some() {
            loop {
                match self.poll()? {
                    Some(RunnerMessage::Ready {
                        version: PROTOCOL_VERSION,
                    }) => break,
                    Some(RunnerMessage::StartupFailed {
                        version: PROTOCOL_VERSION,
                        error,
                    }) => {
                        return Err(format!("Cannot load strategy scripts: {error}"));
                    }
                    None if self.stopping.is_none() => {}
                    _ => return Err("Expected Bun readiness receipt".into()),
                }
            }
        }
        self.timeout = if self.inspecting() {
            Duration::MAX
        } else {
            Duration::from_millis(timeout_ms)
        };
        for (index, strategy) in self.registry.entries.iter().enumerate() {
            if self.host.debug.trace {
                eprintln!(
                    "[Strategy {index}] {} callbacks={:?} observations={:?} timerMs={:?} tip.refreshMs={:?}",
                    strategy.id,
                    strategy.callbacks,
                    strategy.observations.keys(),
                    strategy.timer_ms,
                    strategy.tip_refresh_ms
                );
            }
            if !standalone && strategy.uses_storage {
                self.storage.open(self.host.cwd, &strategy.id)?;
            }
        }
        if !self.inspecting() {
            self.actions = Some(NativeActions::new(
                self.host.cwd,
                self.host.cancelled,
                self.host.impressions,
            )?);
        }
        for (index, job) in jobs.jobs.iter_mut().enumerate() {
            self.initialize(index)?;
            self.invoke(index, Hook::OnStart, Value::Null)??;
            self.flows(index, None)?;
            self.render(index)??;
            job.tip_mut()
                .text
                .clone_from(&self.registry.entries[index].text);
        }
        if self.interactive {
            self.source = EventSource::start(
                &jobs.jobs,
                &self.registry,
                self.host.cwd,
                self.host.impressions,
                self.host.updates.clone(),
            )?;
        }
        startup
            .send(Ok(jobs))
            .map_err(|_| "Nyra startup was interrupted")?;
        self.ready = true;
        self.output_bytes = 0;

        while self.stopping.is_none() {
            if let Some(WorkerCommand::Run {
                run_id,
                strategy_id,
            }) = self.pending.take()
            {
                let outcome = self.run_reaction(&strategy_id, &run_id)?;
                if self.host.debug.trace {
                    eprintln!("[Strategy {strategy_id}] {run_id} {outcome:?}");
                }
                self.host.status.lock().unwrap().state = outcome;
                self.output_bytes = 0;
            }
            let signal = self.source.next(&self.host.updates, |_, _| true);
            let wait = if let Some((index, signal)) = signal {
                self.dispatch(index, signal)?;
                self.output_bytes = 0;
                Duration::ZERO
            } else {
                POLL_INTERVAL
            };
            if self.poll_for(wait)?.is_some() {
                return Err("Unexpected idle Bun message".into());
            }
        }

        self.source = EventSource::default();
        self.stopping = Some(Instant::now());
        for index in 0..self.registry.entries.len() {
            if let Err(error) = self.invoke(index, Hook::OnStop, Value::Null)? {
                eprintln!("[Strategy {index}] {error}");
            }
        }
        if self.host.input.is_none() {
            return Ok(());
        }
        send_json(
            self.host.input,
            json!({"version": PROTOCOL_VERSION, "event": "shutdown"}),
        )?;
        loop {
            match self.poll()? {
                Some(RunnerMessage::Stopped {
                    version: PROTOCOL_VERSION,
                }) => return Ok(()),
                Some(_) => return Err("Expected Bun shutdown receipt".into()),
                None => {}
            }
        }
    }

    fn poll(&mut self) -> Result<Option<RunnerMessage>, String> {
        self.poll_for(POLL_INTERVAL)
    }

    fn poll_for(&mut self, wait: Duration) -> Result<Option<RunnerMessage>, String> {
        if self
            .stopping
            .is_some_and(|start| start.elapsed() > Duration::from_secs(2))
        {
            return Err("Strategy shutdown timed out".into());
        }
        if let Some(run) = &self.active {
            SdkExecution {
                cancelled: self.host.cancelled,
                started_at: run.started_at,
                timeout: self.timeout,
                base_dir: self.host.cwd,
                impressions: self.host.impressions,
            }
            .check()?;
        }
        match self.host.events.recv_timeout(wait) {
            Ok(WorkerEvent::Command(WorkerCommand::Shutdown)) => {
                self.stopping = Some(Instant::now());
            }
            Ok(WorkerEvent::Command(command @ WorkerCommand::Run { .. })) => {
                if self.pending.is_some() {
                    return Err("Overlapping reaction requests".into());
                }
                self.pending = Some(command);
            }
            Ok(WorkerEvent::Error(error)) => return Err(error),
            Ok(WorkerEvent::Closed) => {
                self.streams -= 1;
                if self.streams == 0 {
                    return Err("Resident Bun output channel has been disconnected".into());
                }
            }
            Ok(WorkerEvent::Line { diagnostic, text }) => {
                self.output_bytes += text.len();
                if self.output_bytes > MAX_OUTPUT_BYTES {
                    return Err("Script cumulative output exceeds 1 MiB".into());
                }
                if diagnostic {
                    let id = self.active.as_ref().map_or("runner", |r| r.run_id.as_str());
                    eprint!("[Reaction {id}] {text}");
                } else {
                    return serde_json::from_str(&text)
                        .map(Some)
                        .map_err(|e| format!("Bun protocol error: {e}"));
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err("Runner disconnected".into()),
        }
        Ok(None)
    }

    fn dispatch(&mut self, index: usize, signal: Signal) -> Result<(), String> {
        self.registry.entries[index].observe(&signal);
        self.flows(index, Some(&signal))?;
        let hook = match signal {
            Signal::Refresh | Signal::FlowTimer { .. } => None,
            Signal::Timer { .. } => Some(Hook::OnTimer),
            _ => Some(Hook::OnObservation),
        };
        if let Some(hook) = hook {
            if let Err(error) = self.invoke(index, hook, json!(signal))? {
                eprintln!("[Strategy {index}] {error}");
                return Ok(());
            }
            let strategy = &self.registry.entries[index];
            if strategy.tip_refresh_ms.is_some()
                && strategy.when.is_none()
                && strategy.bindings.is_empty()
            {
                return Ok(());
            }
        }
        if let Err(error) = self.render(index)? {
            eprintln!("[Strategy {index}] {error}");
        }
        Ok(())
    }

    fn render(&mut self, index: usize) -> CallbackResult<()> {
        let strategy = &self.registry.entries[index];
        let dynamic = strategy.has(Hook::TipText);
        let conditional = strategy.has(Hook::Visible);
        if !dynamic && !conditional && strategy.when.is_none() && strategy.bindings.is_empty() {
            return Ok(Ok(()));
        }
        let presentation = match strategy.presentation() {
            Ok(Some(text)) => text,
            other => {
                self.host.updates.lock().unwrap().hidden.insert(index);
                return Ok(other.map(|_| ()));
            }
        };
        if conditional {
            match self.invoke(index, Hook::Visible, Value::Null)? {
                Ok(Value::Bool(false)) => {
                    self.host.updates.lock().unwrap().hidden.insert(index);
                    return Ok(Ok(()));
                }
                Ok(Value::Bool(true)) => {}
                Ok(_) => return Ok(Err("tip.visible must return a boolean".into())),
                Err(error) => return Ok(Err(error)),
            }
        }
        let text = if dynamic {
            match self.invoke(index, Hook::TipText, Value::Null)? {
                Ok(Value::String(text)) if !text.trim().is_empty() => text,
                Ok(_) => return Ok(Err("tip.text must return non-empty text".into())),
                Err(error) => return Ok(Err(error)),
            }
        } else {
            presentation
        };
        let mut updates = self.host.updates.lock().unwrap();
        updates.hidden.remove(&index);
        let strategy = &mut self.registry.entries[index];
        if strategy.text != text {
            strategy.text = text.clone();
            if self.ready && self.interactive {
                updates.tip_text.insert(index, text);
            }
        }
        Ok(Ok(()))
    }

    fn run_reaction(&mut self, id: &str, run_id: &str) -> Result<RunState, String> {
        let Some(index) = self.registry.executable(id) else {
            return Ok(RunState::ScriptFailed(format!(
                "No executable reaction for strategy '{id}'"
            )));
        };
        let slot = if self.inspecting() {
            None
        } else {
            match ScriptSlot::acquire() {
                Ok(slot) => Some(slot),
                Err(error) => return Ok(RunState::ScriptFailed(error)),
            }
        };
        self.active = Some(ActiveRun {
            run_id: run_id.to_owned(),
            started_at: Instant::now(),
            next_request_id: 1,
            _slot: slot,
        });
        let event = json!({"runId": run_id});
        let selection = self.invoke(index, Hook::OnSelected, event.clone())?;
        let mut state = match selection {
            Ok(Value::Bool(false)) => RunState::Skipped,
            Err(error) => RunState::ScriptFailed(error),
            Ok(_) => {
                let plan = self.registry.entries[index].steps.clone();
                self.execute_plan(index, run_id, &plan, &mut Default::default())?
            }
        };
        match &state {
            RunState::Completed => {
                if let Err(error) = self.invoke(index, Hook::OnCompleted, event)? {
                    state = RunState::ScriptFailed(error);
                }
            }
            RunState::ScriptFailed(error) => {
                let failure = json!({"runId": run_id, "error": error});
                if let Err(hook_error) = self.invoke(index, Hook::OnFailed, failure)? {
                    eprintln!("[Reaction {run_id}] {hook_error}");
                }
            }
            _ => {}
        }
        if let Err(error) = self.render(index)? {
            if matches!(state, RunState::ScriptFailed(_)) {
                eprintln!("[Reaction {run_id}] {error}");
            } else {
                state = RunState::ScriptFailed(error);
            }
        }
        if let RunState::ScriptFailed(error) = &state {
            eprintln!("[Reaction {run_id}] {error}");
        }
        if !self.interactive
            && !self.host.updates.lock().unwrap().hidden.contains(&index)
            && !self.registry.entries[index].text.is_empty()
        {
            self.host.status.lock().unwrap().tip_text =
                Some((id.to_owned(), self.registry.entries[index].text.clone()));
        }
        self.active.take();
        Ok(state)
    }

    fn invoke(&mut self, index: usize, hook: Hook, payload: Value) -> CallbackResult<Value> {
        let Some(&binding) = self.registry.entries[index].callbacks.get(&hook) else {
            return Ok(Ok(Value::Null));
        };
        self.call(index, hook, binding, payload)
    }

    fn call(
        &mut self,
        index: usize,
        hook: Hook,
        binding: usize,
        payload: Value,
    ) -> CallbackResult<Value> {
        let strategy = &self.registry.entries[index];
        self.sequence += 1;
        let invocation_id = self.sequence;
        let started = Instant::now();
        let variables: serde_json::Map<_, _> = strategy
            .state
            .iter()
            .filter_map(|(key, value)| {
                key.strip_prefix("var.")
                    .map(|name| (name.into(), value.clone()))
            })
            .collect();
        let command = json!({
            "variables": variables,
            "version": PROTOCOL_VERSION, "event": "invoke", "invocationId": invocation_id,
            "binding": binding, "callback": hook, "payload": payload,
            "nextRequestId": self.active.as_ref().map(|run| run.next_request_id),
            "runId": self.active.as_ref().map(|run| &run.run_id),
        });
        if self.host.debug.trace {
            eprintln!("[Strategy {}] {command}", strategy.id);
        }
        send_json(self.host.input, command)?;
        loop {
            if started.elapsed() >= self.timeout {
                return Err(format!("Strategy {index}.{hook:?} timed out"));
            }
            match self.poll()? {
                None => continue,
                Some(RunnerMessage::Returned {
                    version: PROTOCOL_VERSION,
                    invocation_id: received,
                    value,
                    error,
                }) if received == invocation_id => {
                    if self.host.debug.trace {
                        eprintln!(
                            "[Strategy {index}] #{received} {hook:?} {:?} result={value} error={error:?}",
                            started.elapsed()
                        );
                    }
                    return Ok(match error {
                        Some(error) => Err(format!(
                            "{}.{hook:?}: {error}",
                            self.registry.entries[index].id
                        )),
                        None => Ok(value),
                    });
                }
                Some(RunnerMessage::Variable {
                    version: PROTOCOL_VERSION,
                    strategy_id,
                    key,
                    value,
                }) if strategy_id == self.registry.entries[index].id => {
                    let result = self.assign(index, &format!("var.{key}"), value);
                    send_json(
                        self.host.input,
                        json!({
                            "version": PROTOCOL_VERSION, "event": "storageResult",
                            "ok": result.is_ok(), "error": result.err(),
                        }),
                    )?;
                }
                Some(RunnerMessage::Storage {
                    version: PROTOCOL_VERSION,
                    strategy_id,
                    operation,
                }) if strategy_id == self.registry.entries[index].id => {
                    let result =
                        if self.inspecting() && matches!(operation, storage::Operation::Flush) {
                            Err("Storage cannot be flushed in inspector mode".to_owned())
                        } else {
                            self.storage.access(&strategy_id, operation)
                        };
                    let mut reply = json!({
                        "version": PROTOCOL_VERSION, "event": "storageResult", "ok": result.is_ok(),
                    });
                    match result {
                        Ok(Some(data)) => reply["value"] = data,
                        Ok(None) => {}
                        Err(error) => reply["error"] = error.into(),
                    }
                    send_json(self.host.input, reply)?;
                }
                Some(RunnerMessage::Call {
                    version: PROTOCOL_VERSION,
                    run_id,
                    request_id,
                    instruction,
                }) if hook == Hook::Execute => {
                    self.call_sdk(run_id, request_id, instruction)?;
                }
                _ => {
                    return Err(format!(
                        "Unexpected response for strategy {index}.{hook:?} #{invocation_id}"
                    ));
                }
            }
        }
    }

    fn call_sdk(
        &mut self,
        run_id: String,
        request_id: u64,
        instruction: SdkInstruction,
    ) -> Result<(), String> {
        let run = self.active.as_mut().ok_or("SDK call without a reaction")?;
        if run.run_id != run_id
            || request_id != run.next_request_id
            || request_id > 9_007_199_254_740_991
        {
            return Err("SDK call run ID or request ID does not match".into());
        }
        run.next_request_id += 1;
        let result = self.native(&run_id, NativeOperation::Sdk(instruction))?;
        respond(self.host.input, &run_id, request_id, result)
    }

    fn native(&mut self, run_id: &str, operation: NativeOperation) -> CallbackResult<()> {
        let run = self
            .active
            .as_ref()
            .ok_or("Native action without a reaction")?;
        let Some(actions) = &self.actions else {
            return Ok(match operation {
                NativeOperation::Sdk(instruction) => {
                    eprintln!(
                        "[Preview {run_id}:{}] {} {}",
                        instruction.line, instruction.method, instruction.args
                    );
                    validate_sdk_instruction(&instruction)
                }
                NativeOperation::Step { id, action } => {
                    eprintln!("[Preview {run_id}:{id}] {}", json!(action));
                    Ok(())
                }
            });
        };
        actions.send(NativeCall {
            run_id: run_id.to_owned(),
            operation,
            timeout: self.timeout,
            started_at: run.started_at,
        })?;
        loop {
            match self.actions.as_ref().unwrap().results.try_recv() {
                Ok(result) => return Ok(result),
                Err(mpsc::TryRecvError::Disconnected) => return Err("SDK worker exited".into()),
                Err(mpsc::TryRecvError::Empty) => {}
            }
            if let Some((index, signal)) = self.source.next(&self.host.updates, |index, signal| {
                !self.registry.entries[index]
                    .flows
                    .iter()
                    .any(|f| f.requires_worker && f.responds(Some(signal)))
            }) {
                self.dispatch(index, signal)?;
            }
            if self.poll()?.is_some() {
                return Err("Unexpected message while waiting for SDK completion".into());
            }
        }
    }
}
