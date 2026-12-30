use super::*;
use crate::{
    controller::events::{ReadStatus, Status},
    strategy::{
        CompiledFlow, Event, Plan, Strategy,
        expression::{Context, Values},
    },
};
use std::time::{SystemTime, UNIX_EPOCH};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

impl CompiledFlow {
    pub(super) fn responds(&self, signal: Option<&Signal>) -> bool {
        match (&self.on, signal) {
            (Event::Start, None) => true,
            (Event::Timer { .. }, Some(Signal::FlowTimer { id })) => id == &self.id,
            (
                Event::Observation { name },
                Some(Signal::Text { name: key, .. } | Signal::Condition { name: key, .. }),
            ) => key != "trigger" && name.as_ref().is_none_or(|n| n == key),
            _ => false,
        }
    }
}

impl Strategy {
    pub(super) fn observe(&mut self, signal: &Signal) {
        let (name, time, status, field, value, valid) = match signal {
            Signal::Condition {
                name,
                captured_at,
                status,
                ..
            } => {
                let matched = match status {
                    Status::Matched => Some(true),
                    Status::NotMatched => Some(false),
                    _ => None,
                };
                (
                    name,
                    captured_at,
                    json!(status),
                    "matched",
                    json!(matched),
                    matched.is_some(),
                )
            }
            Signal::Text {
                name,
                captured_at,
                status,
                text,
            } => (
                name,
                captured_at,
                json!(status),
                "text",
                json!(text),
                matches!(status, ReadStatus::Read | ReadStatus::Empty),
            ),
            _ => return,
        };
        let key = format!("obs.{name}");
        self.state
            .insert(format!("{key}.capturedAt"), (*time).into());
        self.state.insert(format!("{key}.status"), status);
        self.state.insert(format!("{key}.valid"), valid.into());
        self.state.insert(format!("{key}.{field}"), value);
    }

    pub(super) fn presentation(&self) -> Result<Option<String>, String> {
        let ctx = Context {
            state: &self.state,
            outputs: &Values::new(),
            now: now(),
        };
        if let Some(condition) = &self.when
            && ctx.eval(condition)? != true
        {
            return Ok(None);
        }
        if self.bindings.is_empty() {
            return Ok(Some(self.text.clone()));
        }
        let mut parts = self.template.split("${");
        let mut text = parts.next().unwrap_or_default().to_owned();
        for part in parts {
            let (key, suffix) = part.split_once('}').ok_or("Invalid template")?;
            let binding = self
                .bindings
                .iter()
                .find(|b| b.name == key)
                .ok_or("Missing binding")?;
            match ctx.eval(&binding.value)? {
                Value::Null => text.push('—'),
                Value::String(s) => text.push_str(&s),
                value => text.push_str(&value.to_string()),
            }
            text.push_str(suffix);
        }
        Ok(Some(text))
    }
}

impl Runtime<'_> {
    pub(super) fn initialize(&mut self, index: usize) -> Result<(), String> {
        let strategy = &mut self.registry.entries[index];
        for var in &strategy.variables {
            let key = format!("var.{}", var.name);
            let mut value = var.initial.clone();
            if var.persist
                && let Some(saved) = self.storage.access(
                    &strategy.id,
                    storage::Operation::Get {
                        key: format!("nyra:{key}"),
                    },
                )?
            {
                if !var.ty.accepts(&saved) {
                    return Err(format!("Stored type mismatch for {}.{key}", strategy.id));
                }
                value = saved;
            }
            strategy.state.insert(key, value);
        }
        Ok(())
    }

    pub(super) fn assign(&mut self, index: usize, key: &str, value: Value) -> Result<(), String> {
        let strategy = &mut self.registry.entries[index];
        let name = key.strip_prefix("var.").ok_or("Invalid variable key")?;
        let var = strategy
            .variables
            .iter()
            .find(|v| v.name == name)
            .ok_or_else(|| format!("Unknown variable {name}"))?;
        if !var.ty.accepts(&value) {
            return Err(format!("{key} requires {:?}, got {value}", var.ty));
        }
        if var.persist {
            self.storage.access(
                &strategy.id,
                storage::Operation::Set {
                    key: format!("nyra:{key}"),
                    value: value.clone(),
                },
            )?;
        }
        if self.host.debug.trace {
            eprintln!("[Strategy {}] {key} = {value}", strategy.id);
        }
        strategy.state.insert(key.to_owned(), value);
        Ok(())
    }

    pub(super) fn flows(&mut self, index: usize, signal: Option<&Signal>) -> Result<(), String> {
        for i in 0..self.registry.entries[index].flows.len() {
            let flow = &self.registry.entries[index].flows[i];
            if !flow.responds(signal) || self.stopping.is_some() {
                continue;
            }
            let worker = flow.requires_worker;
            let plan = flow.plan.clone();
            let run_id = format!("flow-{index}-{}", flow.id);
            if worker {
                {
                    let mut updates = self.host.updates.lock().unwrap();
                    if updates.paused {
                        return Ok(());
                    }
                    updates.executing_flow = true;
                }
                let slot = if self.inspecting() {
                    None
                } else {
                    match ScriptSlot::acquire() {
                        Ok(slot) => Some(slot),
                        Err(error) => {
                            self.host.updates.lock().unwrap().executing_flow = false;
                            eprintln!("[{run_id}] {error}");
                            continue;
                        }
                    }
                };
                self.active = Some(ActiveRun {
                    run_id: run_id.clone(),
                    started_at: Instant::now(),
                    next_request_id: 1,
                    _slot: slot,
                });
            }
            let result = self.execute_plan(index, &run_id, &plan, &mut Values::new());
            if worker {
                self.active.take();
                self.host.updates.lock().unwrap().executing_flow = false;
            }
            if let RunState::ScriptFailed(error) = result? {
                if !self.ready {
                    return Err(format!("[{run_id}] {error}"));
                }
                eprintln!("[{run_id}] {error}");
            }
        }
        Ok(())
    }

    pub(super) fn execute_plan(
        &mut self,
        index: usize,
        run_id: &str,
        plan: &Plan,
        outputs: &mut Values,
    ) -> Result<RunState, String> {
        for (id, op) in plan.iter() {
            if self.host.debug.trace {
                eprintln!("[Reaction {run_id}] Step '{id}'");
            }
            let fail = |error: String| RunState::ScriptFailed(format!("Step '{id}': {error}"));
            let ctx = Context {
                state: &self.registry.entries[index].state,
                outputs,
                now: now(),
            };
            match op {
                Operation::Set(key, expr) => {
                    let value = match ctx.eval(expr) {
                        Ok(v) => v,
                        Err(e) => return Ok(fail(e)),
                    };
                    if let Err(e) = self.assign(index, key, value) {
                        return Ok(fail(e));
                    }
                }
                Operation::Branch {
                    condition,
                    then,
                    otherwise,
                } => {
                    let matched = match ctx.eval(condition) {
                        Ok(Value::Bool(value)) => value,
                        Ok(_) => continue,
                        Err(e) => return Ok(fail(e)),
                    };
                    if self.host.debug.trace {
                        eprintln!("[Reaction {run_id}] {id} then={matched}");
                    }
                    let branch = if matched { then } else { otherwise };
                    let state = self.execute_plan(index, run_id, branch, outputs)?;
                    if state != RunState::Completed {
                        return Ok(state);
                    }
                }
                Operation::Script {
                    binding,
                    inputs,
                    outputs: ports,
                } => {
                    let mut args = Values::new();
                    for input in inputs {
                        match ctx.eval(&input.value) {
                            Ok(v) => {
                                args.insert(input.name.clone(), v);
                            }
                            Err(e) => return Ok(fail(e)),
                        }
                    }
                    let payload = json!({"stepId": id, "inputs": args});
                    let value = match self.call(index, Hook::Execute, *binding, payload)? {
                        Ok(value) => value,
                        Err(e) => return Ok(fail(e)),
                    };
                    if ports.is_empty() {
                        match value {
                            Value::Bool(false) => return Ok(RunState::Skipped),
                            Value::Null | Value::Bool(true) => continue,
                            _ => {
                                return Ok(fail(
                                    "Declare output ports or return void/boolean".into(),
                                ));
                            }
                        }
                    }
                    let Some(object) = value.as_object() else {
                        return Ok(fail("Expected a named output object".into()));
                    };
                    if object.len() != ports.len() {
                        return Ok(fail(
                            "Script output count differs from declared ports".into(),
                        ));
                    }
                    for port in ports {
                        let v = &value[&port.name];
                        if !port.ty.accepts(v) {
                            return Ok(fail(format!(
                                "Output '{}' requires {:?}",
                                port.name, port.ty
                            )));
                        }
                        outputs.insert(format!("out.{id}.{}", port.name), v.clone());
                    }
                }
                Operation::Native(action) => {
                    let operation = NativeOperation::Step {
                        id: id.clone(),
                        action: action.clone(),
                    };
                    if let Err(e) = self.native(run_id, operation)? {
                        return Ok(fail(e));
                    }
                }
            }
        }
        Ok(RunState::Completed)
    }
}
