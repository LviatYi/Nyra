use crate::{
    perception::{ImageCondition, ImpressionStore, TextReader},
    strategy::{Detector, Registry, Trigger},
};
use serde::Serialize;
use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    path::Path,
    sync::{Mutex, mpsc},
    thread::{self, JoinHandle},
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

pub(crate) enum Signal {
    Interval,
    Delay,
    Samples(Vec<Sample>),
    Refresh,
    Repeat,
    Expire,
    Dismiss,
}

#[derive(Default)]
pub(crate) struct Updates {
    pub paused: bool,
    pub executing: bool,
    pub state: std::collections::BTreeMap<String, serde_json::Value>,
    pub hidden: BTreeSet<usize>,
    pub eligible: BTreeSet<usize>,
    pub dismissible: BTreeSet<usize>,
    pub priorities: Vec<i32>,
    pub tip_text: HashMap<usize, String>,
    pub dismiss: BTreeSet<usize>,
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
    outstanding: usize,
}

type Work = (usize, usize, Probe);
type Response = (Work, Result<Sample, String>);

struct Worker {
    queue: mpsc::Sender<Work>,
    handle: JoinHandle<()>,
}

#[derive(Default)]
pub(crate) struct Clock {
    interval: Option<(Instant, Duration)>,
    poll: Option<(Instant, Duration)>,
    refresh: Option<(Instant, Duration)>,
    delay: Option<Instant>,
    pub repeat: Option<Instant>,
    pub expires: Option<Instant>,
}

#[derive(Default)]
pub(crate) struct EventSource {
    pub clocks: Vec<Clock>,
    workers: Vec<Worker>,
    results: Option<mpsc::Receiver<Response>>,
    batches: Vec<Batch>,
    pending: VecDeque<(usize, Signal)>,
    cursor: usize,
    paused: bool,
}

impl EventSource {
    pub fn start(
        registry: &Registry,
        base: &Path,
        store: &ImpressionStore,
    ) -> Result<Self, String> {
        let mut source = Self::default();
        let now = Instant::now();
        let mut count = 0;
        for task in &registry.entries {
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
                Trigger::Delay { duration_ms } => {
                    clock.delay = now.checked_add(Duration::from_millis(duration_ms));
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
            count += probes.len();
            source.batches.push(Batch {
                probes,
                samples: vec![Sample::default(); task.detectors.len()],
                outstanding: 0,
            });
            source.clocks.push(clock);
        }
        let (tx, rx) = mpsc::channel();
        for id in 0..count.min(4) {
            let (queue, receiver) = mpsc::channel::<Work>();
            let output = tx.clone();
            let handle = thread::Builder::new()
                .name(format!("nyra-observer-{id}"))
                .spawn(move || {
                    while let Ok(work) = receiver.recv() {
                        let result = work.2.read();
                        if output.send((work, result)).is_err() {
                            break;
                        }
                    }
                })
                .map_err(|e| e.to_string())?;
            source.workers.push(Worker { queue, handle });
        }
        source.results = Some(rx);
        Ok(source)
    }

    fn collect(&mut self) {
        if let Some(results) = &self.results {
            while let Ok(((index, slot, probe), result)) = results.try_recv() {
                let batch = &mut self.batches[index];
                batch.samples[slot] = result.unwrap_or_else(|error| {
                    eprintln!("[Perception {index}.{slot}] {error}");
                    Sample {
                        captured_at: timestamp(),
                        ..Default::default()
                    }
                });
                batch.probes.push((slot, probe));
                batch.outstanding -= 1;
                if batch.outstanding == 0 && !self.paused {
                    self.pending
                        .push_back((index, Signal::Samples(batch.samples.clone())));
                }
            }
        }
    }

    pub fn next(&mut self, updates: &Mutex<Updates>) -> Result<Option<(usize, Signal)>, String> {
        let mut updates = updates.lock().unwrap();
        if updates.paused {
            self.paused = true;
            self.pending.clear();
            return Ok(None);
        }
        for i in std::mem::take(&mut updates.dismiss) {
            self.pending.push_back((i, Signal::Dismiss));
        }
        drop(updates);
        self.collect();
        self.paused = false;
        if let Some(event) = self.pending.pop_front() {
            return Ok(Some(event));
        }

        let now = Instant::now();
        for (i, clock) in self.clocks.iter_mut().enumerate() {
            if let Some((due, period)) = &mut clock.interval
                && *due <= now
            {
                *due = now + *period;
                self.pending.push_back((i, Signal::Interval));
            }
            if clock.expires.is_some_and(|time| time <= now) {
                clock.expires = None;
                self.pending.push_back((i, Signal::Expire));
            }
            if clock.delay.is_some_and(|time| time <= now) {
                clock.delay = None;
                self.pending.push_back((i, Signal::Delay));
            }
            if clock.repeat.is_some_and(|time| time <= now) {
                clock.repeat = None;
                self.pending.push_back((i, Signal::Repeat));
            }
            if let Some((due, period)) = &mut clock.refresh
                && *due <= now
            {
                *due = now + *period;
                self.pending.push_back((i, Signal::Refresh));
            }
            let batch = &mut self.batches[i];
            if let Some((due, period)) = &mut clock.poll
                && *due <= now
                && batch.outstanding == 0
            {
                *due = now + *period;
                batch.outstanding = batch.probes.len();
                if batch.outstanding == 0 {
                    self.pending
                        .push_back((i, Signal::Samples(batch.samples.clone())));
                }
                for (slot, probe) in batch.probes.drain(..) {
                    self.workers[self.cursor]
                        .queue
                        .send((i, slot, probe))
                        .map_err(|_| "Perception worker disconnected")?;
                    self.cursor = (self.cursor + 1) % self.workers.len();
                }
            }
        }
        Ok(self.pending.pop_front())
    }
}

impl Drop for EventSource {
    fn drop(&mut self) {
        self.results.take();
        for worker in self.workers.drain(..) {
            drop(worker.queue);
            let _ = worker.handle.join();
        }
    }
}
