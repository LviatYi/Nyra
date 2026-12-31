use super::*;
use crate::{
    controller::events::{Sample, timestamp},
    strategy::{Detector, RunOn, TipLifetime, Trigger},
};

#[derive(Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Activation {
    pub captured_at: u64,
    pub triggered_at: Option<u64>,
    pub samples: Vec<Sample>,
    pub active: bool,
    #[serde(skip)]
    count: u32,
    #[serde(skip)]
    last_enter: Option<Instant>,
    #[serde(skip)]
    known: bool,
}

impl Activation {
    fn observe(
        &mut self,
        matched: Option<bool>,
        confirm: u32,
        release: u32,
        cooldown: u64,
    ) -> Option<RunOn> {
        self.known = matched.is_some();
        let Some(matched) = matched else {
            self.count = 0;
            return None;
        };
        if matched == self.active {
            self.count = 0;
            return None;
        }
        self.count = self.count.saturating_add(1);
        if self.count < if matched { confirm } else { release } {
            return None;
        }
        if matched
            && self
                .last_enter
                .is_some_and(|t| t.elapsed() < Duration::from_millis(cooldown))
        {
            return None;
        }
        self.count = 0;
        self.active = matched;
        if matched {
            self.triggered_at = Some(self.captured_at);
            self.last_enter = Some(Instant::now());
            Some(RunOn::AutoEnter)
        } else {
            Some(RunOn::Leave)
        }
    }
}

impl Runtime<'_> {
    fn sample(&mut self, i: usize, samples: Vec<Sample>) -> Result<Option<RunOn>, String> {
        let activation = &mut self.activations[i];
        activation.captured_at = samples
            .iter()
            .map(|s| s.captured_at)
            .max()
            .filter(|t| *t > 0)
            .unwrap_or_else(timestamp);
        activation.samples = samples;
        for slot in 0..self.registry.entries[i].detectors.len() {
            let Detector::Script(binding) = self.registry.entries[i].detectors[slot] else {
                continue;
            };
            let matched = match self.call(i, Hook::Detect, binding, json!({"index": slot}))? {
                Ok(Value::Bool(value)) => Some(value),
                Ok(Value::Null) => None,
                Ok(_) => {
                    eprintln!("[Task {i}] detector must return boolean or null");
                    None
                }
                Err(e) => {
                    eprintln!("[Task {i}] {e}");
                    None
                }
            };
            self.activations[i].samples[slot] = Sample {
                matched,
                text: None,
                captured_at: timestamp(),
            };
        }
        let task = &self.registry.entries[i];
        let Trigger::Condition {
            confirm,
            release,
            cooldown_ms,
            ..
        } = task.trigger
        else {
            return Err("Samples received for a non-condition task".into());
        };
        let activation = &mut self.activations[i];
        let results = activation
            .samples
            .iter()
            .map(|s| s.matched)
            .collect::<Vec<_>>();
        let matched = task.rule.as_ref().unwrap().evaluate(&results);
        Ok(activation.observe(matched, confirm, release, cooldown_ms))
    }

    pub(super) fn show(&mut self, i: usize, show: bool) {
        let Some(tip) = &self.registry.entries[i].presentation else {
            return;
        };
        let mut updates = self.host.updates.lock().unwrap();
        if show {
            updates.eligible.insert(i);
            // if tip.lifetime == TipLifetime::UntilDismissed {
            updates.dismissible.insert(i);
            // }
        } else {
            updates.eligible.remove(&i);
            updates.dismissible.remove(&i);
        }
        if let Some(clock) = self.source.clocks.get_mut(i) {
            let timeout = match tip.lifetime {
                TipLifetime::Timed => tip.duration_ms,
                TipLifetime::WhileActive
                    if matches!(self.registry.entries[i].trigger, Trigger::Hotkey { .. }) =>
                {
                    Some(5000)
                }
                _ => None,
            };
            clock.expires = timeout
                .filter(|_| show)
                .map(|ms| Instant::now() + Duration::from_millis(ms));
        }
    }

    pub(super) fn pulse(&mut self, i: usize) {
        let activation = &mut self.activations[i];
        activation.captured_at = timestamp();
        activation.triggered_at = Some(activation.captured_at);
        activation.active = true;
    }

    pub(super) fn presenting(&self, i: usize) -> bool {
        let task = &self.registry.entries[i];
        task.presentation.is_some()
            && (matches!(task.trigger, Trigger::Interval { .. })
                || self.host.updates.lock().unwrap().eligible.contains(&i))
    }

    pub(super) fn dispatch(&mut self, i: usize, signal: Signal) -> Result<(), String> {
        let event = match signal {
            Signal::Dismiss | Signal::Expire => {
                self.show(i, false);
                return Ok(());
            }
            Signal::Interval | Signal::Delay => {
                self.pulse(i);
                Some(RunOn::AutoEnter)
            }
            Signal::Samples(samples) => match self.sample(i, samples)? {
                None => return Ok(()),
                event => event,
            },
            Signal::Repeat => Some(RunOn::AutoRepeat),
            Signal::Refresh => None,
        };
        if let Some(event) = event {
            let task = &self.registry.entries[i];
            let on = task.on;
            let interval = matches!(task.trigger, Trigger::Interval { .. });
            if self.host.debug.trace {
                eprintln!("[Task {}] {event:?} priority={}", task.id, task.priority);
            }
            if on == RunOn::AutoRepeat {
                self.source.clocks[i].repeat = task
                    .repeat_ms
                    .filter(|_| event != RunOn::Leave)
                    .map(|ms| Instant::now() + Duration::from_millis(ms));
            }
            if event == RunOn::Leave {
                self.automatic.retain(|index| *index != i);
                if task
                    .presentation
                    .as_ref()
                    .is_some_and(|p| p.lifetime == TipLifetime::WhileActive)
                {
                    self.show(i, false);
                }
            }
            if (event == on || (event == RunOn::AutoEnter && on == RunOn::AutoRepeat))
                && (event != RunOn::AutoRepeat || self.activations[i].known)
                && !self.automatic.contains(&i)
            {
                self.automatic.push_back(i);
            }
            if event == RunOn::AutoEnter && !interval {
                self.update_tip(i)?;
                self.show(i, true);
                return Ok(());
            }
        }
        if self.presenting(i) {
            self.update_tip(i)?;
        }
        Ok(())
    }

    pub(super) fn update_tip(&mut self, i: usize) -> Result<(), String> {
        if let Err(error) = self.render(i)? {
            self.host.updates.lock().unwrap().hidden.insert(i);
            eprintln!("[Task {i}] {error}");
        }
        Ok(())
    }

    pub(super) fn run_automatic(&mut self) -> Result<(), String> {
        let Some(i) = self.automatic.pop_front() else {
            return Ok(());
        };
        {
            let mut updates = self.host.updates.lock().unwrap();
            if updates.paused {
                self.automatic.clear();
                return Ok(());
            }
            updates.executing = true;
        }
        let id = self.registry.entries[i].id.clone();
        let run_id = format!("auto-{i}-{}", timestamp());
        let result = self.run_reaction(&id, &run_id);
        self.host.updates.lock().unwrap().executing = false;
        if let RunState::ScriptFailed(error) = result? {
            eprintln!("[Task {id}] {error}");
        }
        Ok(())
    }

    pub(super) fn execute_plan(&mut self, index: usize, run_id: &str) -> Result<RunState, String> {
        let plan = self.registry.entries[index].steps.clone();
        let mut outputs = serde_json::Map::new();
        for (id, op) in plan.iter() {
            if self.host.debug.trace {
                eprintln!("[Reaction {run_id}] Step '{id}'");
            }
            let result = match op {
                Operation::Native(action) => {
                    let step = NativeOperation::Step {
                        id: id.clone(),
                        action: action.clone(),
                    };
                    self.native(run_id, step)?.map(|_| Value::Null)
                }
                Operation::Script(binding) => {
                    let args = json!({"stepId": id, "outputs": outputs});
                    self.call(index, Hook::Execute, *binding, args)?
                }
            };
            match result {
                Ok(Value::Bool(false)) => return Ok(RunState::Skipped),
                Ok(Value::Null | Value::Bool(true)) => {}
                Ok(value @ Value::Object(_)) => {
                    outputs.insert(id.clone(), value);
                }
                Ok(_) => {
                    return Ok(RunState::ScriptFailed(format!(
                        "Step '{id}' requires void, boolean or object"
                    )));
                }
                Err(e) => return Ok(RunState::ScriptFailed(format!("Step '{id}': {e}"))),
            }
        }
        Ok(RunState::Completed)
    }
}
