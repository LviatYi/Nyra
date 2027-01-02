use super::JobManager;
use crate::{
    perception::{ImageCondition, ImpressionStore, TextReader},
    strategy::{Detector, Registry, RunOn, TipLifetime, Trigger},
};
use bevy::{
    prelude::*,
    tasks::{AsyncComputeTaskPool, Task, block_on},
};
use serde::Serialize;
use std::{
    collections::VecDeque,
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub(crate) fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Sample {
    pub matched: Option<bool>,
    pub text: Option<String>,
    pub captured_at: u64,
}

#[derive(Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Activation {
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
    fn pulse(&mut self) {
        self.captured_at = timestamp();
        self.triggered_at = Some(self.captured_at);
        self.active = true;
    }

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

enum Probe {
    Image(ImageCondition),
    Text(TextReader, String),
}

impl Probe {
    fn read(&self) -> Result<Sample, String> {
        let captured_at = timestamp();
        let (matched, text) = match self {
            Self::Image(image) => (image.matches()?, None),
            Self::Text(reader, pattern) => {
                let text = reader.read()?;
                (text.as_ref().map(|s| s.contains(pattern)), text)
            }
        };
        Ok(Sample {
            matched,
            text,
            captured_at,
        })
    }
}

struct Batch {
    probes: Vec<(usize, Probe)>,
    samples: Vec<Sample>,
    remaining: usize,
    // The next scripted detector runs only after all native samples are available.
    script: Option<usize>,
    discard: bool,
}

type Work = (usize, usize, Probe);
type Reading = (Work, Result<Sample, String>);

#[derive(Default)]
struct Clock {
    interval: Option<(Instant, Duration)>,
    poll: Option<(Instant, Duration)>,
    refresh: Option<(Instant, Duration)>,
    repeat: Option<Instant>,
}

fn due(timer: &mut Option<(Instant, Duration)>, now: Instant) -> bool {
    if let Some((next, period)) = timer
        && now >= *next
    {
        *next = now + *period;
        return true;
    }
    false
}

#[derive(Resource)]
pub(crate) struct Tasks {
    pub registry: Registry,
    pub activations: Vec<Activation>,
    pub automatic: VecDeque<usize>,
    pub render: Vec<bool>,
    pub interactive: bool,
    clocks: Vec<Clock>,
    batches: Vec<Batch>,
    queued: VecDeque<Work>,
    running: Vec<Task<Reading>>,
    trace: bool,
}

impl Tasks {
    pub fn new(
        registry: Registry,
        base: &Path,
        store: &ImpressionStore,
        interactive: bool,
        trace: bool,
        manager: &mut JobManager,
    ) -> Result<Self, String> {
        let count = registry.entries.len();
        let mut tasks = Self {
            registry,
            activations: (0..count).map(|_| Activation::default()).collect(),
            automatic: VecDeque::new(),
            render: vec![false; count],
            interactive,
            clocks: Vec::new(),
            batches: Vec::new(),
            queued: VecDeque::new(),
            running: Vec::new(),
            trace,
        };
        let now = Instant::now();
        for (i, task) in tasks.registry.entries.iter().enumerate() {
            let interval = matches!(task.trigger, Trigger::Interval { .. });
            manager.register(
                task.priority,
                interval,
                task.presentation.is_none() || !interval,
            );
            if interval {
                tasks.activations[i].pulse();
                tasks.render[i] = task.presentation.is_some();
                if interactive && task.on == RunOn::AutoEnter {
                    tasks.automatic.push_back(i);
                }
            }
            if !interactive {
                continue;
            }
            let mut clock = Clock::default();
            match task.trigger {
                Trigger::Interval { seconds, .. } => {
                    let period = Duration::from_secs(seconds);
                    clock.interval = Some((now + period, period));
                }
                Trigger::Condition {
                    poll_interval_ms, ..
                } => {
                    clock.poll = Some((now, Duration::from_millis(poll_interval_ms)));
                }
                _ => {}
            }
            if let Some(ms) = task.presentation.as_ref().and_then(|p| p.refresh_ms) {
                let period = Duration::from_millis(ms);
                clock.refresh = Some((now + period, period));
            }
            let mut probes = Vec::new();
            for (i, detector) in task.detectors.iter().enumerate() {
                let probe = match detector {
                    Detector::Image(config) => Probe::Image(
                        ImageCondition::prepare(config.clone(), base, store.clone())
                            .map_err(|e| format!("{}[{}]: {e}", task.id, i))?,
                    ),
                    Detector::Text(target, region, contains) => Probe::Text(
                        TextReader::prepare(target, *region)
                            .map_err(|e| format!("{}[{}]: {e}", task.id, i))?,
                        contains.clone(),
                    ),
                    Detector::Script(_) => continue,
                };
                probes.push((i, probe));
            }
            tasks.batches.push(Batch {
                probes,
                samples: vec![Sample::default(); task.detectors.len()],
                remaining: 0,
                script: None,
                discard: false,
            });
            tasks.clocks.push(clock);
        }
        Ok(tasks)
    }

    pub fn pause(&mut self) {
        self.automatic.clear();
        for (i, slot, probe) in self.queued.drain(..) {
            let batch = &mut self.batches[i];
            batch.probes.push((slot, probe));
            batch.remaining -= 1;
        }
        for batch in &mut self.batches {
            batch.discard = batch.remaining != 0;
            batch.script = None;
        }
    }

    pub fn pulse(&mut self, i: usize) {
        self.activations[i].pulse();
    }

    pub fn script_detector(&self, i: usize) -> Option<(usize, usize)> {
        let slot = self.batches.get(i)?.script?;
        let Detector::Script(binding) = self.registry.entries[i].detectors[slot] else {
            unreachable!()
        };
        Some((slot, binding))
    }

    pub fn detected(
        &mut self,
        manager: &mut JobManager,
        i: usize,
        slot: usize,
        matched: Option<bool>,
    ) {
        if self.batches[i].script != Some(slot) {
            return;
        }
        self.activations[i].samples[slot] = Sample {
            matched,
            text: None,
            captured_at: timestamp(),
        };
        self.evaluate(manager, i, slot + 1);
    }

    fn evaluate(&mut self, manager: &mut JobManager, i: usize, start: usize) {
        let task = &self.registry.entries[i];
        let batch = &mut self.batches[i];
        let activation = &mut self.activations[i];
        if start == 0 {
            activation.captured_at = batch
                .samples
                .iter()
                .map(|s| s.captured_at)
                .max()
                .filter(|t| *t > 0)
                .unwrap_or_else(timestamp);
            std::mem::swap(&mut activation.samples, &mut batch.samples);
            batch.samples.clear();
            batch
                .samples
                .resize_with(task.detectors.len(), Sample::default);
        }
        batch.script = (start..task.detectors.len())
            .find(|&slot| matches!(task.detectors[slot], Detector::Script(_)));
        if batch.script.is_some() {
            return;
        }
        let Trigger::Condition {
            confirm,
            release,
            cooldown_ms,
            ..
        } = task.trigger
        else {
            unreachable!()
        };
        let results = activation
            .samples
            .iter()
            .map(|s| s.matched)
            .collect::<Vec<_>>();
        let matched = task.rule.as_ref().unwrap().evaluate(&results);
        if let Some(event) = activation.observe(matched, confirm, release, cooldown_ms) {
            self.trigger(manager, i, event);
        }
    }

    fn trigger(&mut self, manager: &mut JobManager, i: usize, event: RunOn) {
        let task = &self.registry.entries[i];
        if self.trace {
            eprintln!("[Task {}] {event:?} priority={}", task.id, task.priority);
        }
        if task.on == RunOn::AutoRepeat {
            self.clocks[i].repeat = task
                .repeat_ms
                .filter(|_| event != RunOn::Leave)
                .map(|ms| Instant::now() + Duration::from_millis(ms));
        }
        if event == RunOn::Leave {
            self.automatic.retain(|&index| index != i);
            if task
                .presentation
                .as_ref()
                .is_some_and(|p| p.lifetime == TipLifetime::WhileActive)
            {
                manager.dismiss(i);
            }
        }
        if (event == task.on || (event == RunOn::AutoEnter && task.on == RunOn::AutoRepeat))
            && (event != RunOn::AutoRepeat || self.activations[i].known)
            && !self.automatic.contains(&i)
        {
            self.automatic.push_back(i);
        }
        if event == RunOn::AutoEnter && matches!(task.trigger, Trigger::Condition { .. }) {
            manager.show(i, task);
        }
        if manager.eligible(i) {
            self.render[i] = true;
        }
    }

    fn collect(&mut self, manager: &mut JobManager) {
        for n in (0..self.running.len()).rev() {
            if !self.running[n].is_finished() {
                continue;
            }
            let ((i, slot, probe), result) = block_on(self.running.swap_remove(n));
            let batch = &mut self.batches[i];
            batch.samples[slot] = result.unwrap_or_else(|error| {
                eprintln!("[Perception {i}.{slot}] {error}");
                Sample {
                    captured_at: timestamp(),
                    ..Default::default()
                }
            });
            batch.probes.push((slot, probe));
            batch.remaining -= 1;
            if batch.remaining == 0 && !std::mem::take(&mut batch.discard) {
                self.evaluate(manager, i, 0);
            }
        }
    }
}

impl Drop for Tasks {
    fn drop(&mut self) {
        // The editor transfers the old resource to its reload thread before dropping it.
        for task in self.running.drain(..) {
            let _ = block_on(task);
        }
    }
}

pub(super) fn update_triggers(mut tasks: ResMut<Tasks>, mut manager: ResMut<JobManager>) {
    if !tasks.interactive {
        return;
    }
    let tasks = &mut *tasks;
    let now = Instant::now();
    manager.expire(now);
    tasks.collect(&mut manager);
    for i in 0..tasks.clocks.len() {
        if due(&mut tasks.clocks[i].interval, now) {
            tasks.pulse(i);
            tasks.trigger(&mut manager, i, RunOn::AutoEnter);
        }
        if tasks.clocks[i].repeat.is_some_and(|t| t <= now) {
            tasks.trigger(&mut manager, i, RunOn::AutoRepeat);
        }
        if due(&mut tasks.clocks[i].refresh, now) && manager.eligible(i) {
            tasks.render[i] = true;
        }
        let batch = &mut tasks.batches[i];
        if batch.remaining == 0 && batch.script.is_none() && due(&mut tasks.clocks[i].poll, now) {
            batch.remaining = batch.probes.len();
            if batch.remaining == 0 {
                tasks.evaluate(&mut manager, i, 0);
            } else {
                tasks
                    .queued
                    .extend(batch.probes.drain(..).map(|(slot, probe)| (i, slot, probe)));
            }
        }
    }

    while tasks.running.len() < 4
        && let Some(work) = tasks.queued.pop_front()
    {
        tasks
            .running
            .push(AsyncComputeTaskPool::get().spawn(async move {
                let result = work.2.read();
                (work, result)
            }));
    }
}
