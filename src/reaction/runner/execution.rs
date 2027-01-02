use super::*;
use bevy::tasks::futures::check_ready;

pub(super) enum NativeOperation {
    Sdk(SdkInstruction),
    Step { id: String, action: StepAction },
}

impl PendingAction {
    pub(super) fn poll(&mut self) {
        if let Action::Running(future) = &mut self.action
            && let Some(result) = check_ready(future)
        {
            self.action = Action::Ready(result);
        }
    }
}

impl ReactionRunner {
    pub(super) fn advance_plan(&mut self, frame: &mut Frame) -> Result<(), String> {
        if self.active.is_none() {
            let (id, run_id, manual) = if let Some((id, run_id)) = self.manual.take() {
                (id, run_id, true)
            } else if let Some(i) = frame.tasks.automatic.pop_front() {
                (
                    frame.tasks.registry.entries[i].id.clone(),
                    format!("auto-{i}-{}", timestamp()),
                    false,
                )
            } else {
                return Ok(());
            };
            if let Err(error) = self.begin(frame, &id, run_id, manual) {
                if manual {
                    self.status = RunState::ScriptFailed(error);
                } else {
                    eprintln!("[Task {id}] {error}");
                }
                return Ok(());
            }
        }

        if let Some(pending) = self.action.take() {
            let Action::Ready(result) = pending.action else {
                self.action = Some(pending);
                return Ok(());
            };
            if let Some((parent, request_id)) = pending.sdk {
                let run_id = &self.active.as_ref().unwrap().run_id;
                self.bun
                    .as_ref()
                    .unwrap()
                    .respond(run_id, request_id, result)?;
                self.invocation = Some(parent);
                return Ok(());
            }
            self.step_result(frame, result.map(|_| Value::Null));
        }

        let run = self.active.as_mut().unwrap();
        let i = run.index;
        let task = &frame.tasks.registry.entries[i];
        if run.outcome.is_some() || run.step == task.steps.len() {
            run.outcome.get_or_insert(RunState::Completed);
            return self.render(frame, i);
        }
        let (id, operation) = &task.steps[run.step];
        if self.debug.trace {
            eprintln!("[Reaction {}] Step '{id}'", run.run_id);
        }
        match operation {
            Operation::Native(action) => self.native(
                NativeOperation::Step {
                    id: id.clone(),
                    action: action.clone(),
                },
                None,
            ),
            Operation::Script(binding) => {
                let args = json!({"stepId": id, "outputs": run.outputs});
                self.invoke(frame, i, Hook::Execute, *binding, 0, args)
            }
        }
    }

    fn begin(
        &mut self,
        frame: &mut Frame,
        id: &str,
        run_id: String,
        manual: bool,
    ) -> Result<(), String> {
        let index = frame
            .tasks
            .registry
            .executable(id)
            .ok_or_else(|| format!("No executable reaction for strategy '{id}'"))?;
        let slot = if self.debug.inspector.is_some() {
            None
        } else {
            Some(ScriptSlot::acquire()?)
        };
        if matches!(
            frame.tasks.registry.entries[index].trigger,
            Trigger::Hotkey { .. }
        ) {
            frame.tasks.pulse(index);
        }
        if let Some(bun) = &mut self.bun {
            bun.reset_output();
        }
        self.active = Some(ActiveRun {
            index,
            run_id,
            manual,
            started_at: Instant::now(),
            next_request_id: 1,
            step: 0,
            outputs: Default::default(),
            outcome: None,
            _slot: slot,
        });
        Ok(())
    }

    pub(super) fn step_result(&mut self, frame: &Frame, result: Result<Value, String>) {
        let run = self.active.as_mut().unwrap();
        let id = &frame.tasks.registry.entries[run.index].steps[run.step].0;
        match result {
            Ok(Value::Bool(false)) => run.outcome = Some(RunState::Skipped),
            Ok(Value::Null | Value::Bool(true)) => {}
            Ok(value @ Value::Object(_)) => {
                run.outputs.insert(id.clone(), value);
            }
            Ok(_) => {
                run.outcome = Some(RunState::ScriptFailed(format!(
                    "Step '{id}' requires void, boolean or object"
                )))
            }
            Err(error) => {
                run.outcome = Some(RunState::ScriptFailed(format!("Step '{id}': {error}")))
            }
        }
        run.step += 1;
    }

    pub(super) fn native(
        &mut self,
        operation: NativeOperation,
        sdk: Option<(Invocation, u64)>,
    ) -> Result<(), String> {
        let run = self
            .active
            .as_ref()
            .ok_or("Native action without a reaction")?;
        let run_id = run.run_id.clone();
        let action = if self.debug.inspector.is_some() {
            Action::Ready(match operation {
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
            })
        } else {
            let execution = SdkExecution {
                cancelled: self.cancelled.clone(),
                started_at: run.started_at,
                timeout: self.timeout,
                base_dir: self.cwd.clone(),
                impressions: self.impressions.clone(),
            };
            Action::Running(Box::pin(async move {
                match operation {
                    NativeOperation::Sdk(instruction) => {
                        execute_instruction(&execution, &run_id, instruction).await
                    }
                    NativeOperation::Step { id, action } => {
                        execute_step(&execution, &run_id, &id, action).await
                    }
                }
            }))
        };
        let mut pending = PendingAction { action, sdk };
        pending.poll();
        self.action = Some(pending);
        Ok(())
    }
}

async fn execute_step(
    execution: &SdkExecution,
    run_id: &str,
    id: &str,
    action: StepAction,
) -> Result<(), String> {
    use crate::reaction::sdk_types::{ActionStep, ClickInput, DragInput, InputAction, LogInput};
    execution.check()?;
    let action = match action {
        StepAction::Delay { duration_ms } => {
            return execution.delay(Duration::from_millis(duration_ms)).await;
        }
        StepAction::Wait { condition } => {
            return crate::reaction::action::wait_condition(execution, condition).await;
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
        StepAction::Script { .. } => {
            return Err("Unexpected control operation on native worker".into());
        }
    };
    let step = ActionStep {
        before: None,
        action,
        after: None,
        message: None,
    };
    crate::reaction::execute_action(execution, run_id, &format!("Step {id}"), step).await
}

async fn execute_instruction(
    execution: &SdkExecution,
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
        .await
        .map_err(|error| format!("SDK call at line {line} failed: {error}"))
}
