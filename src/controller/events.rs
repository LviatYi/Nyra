use crate::{
    job::Job,
    perception::{ImageCondition, ImpressionStore, TextReader, types::TextObservation},
    reaction::sdk_types::UiCondition,
    strategy::{Hook, Registry},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    path::Path,
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub(crate) enum ObservationCondition {
    Ui(UiCondition),
    Text(TextObservation),
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ReadStatus {
    Read,
    Empty,
    Unknown,
    Error,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Status {
    Matched,
    NotMatched,
    Unknown,
    Error,
}

#[derive(Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum Signal {
    Refresh,
    Timer {
        elapsed_ms: u64,
    },
    Text {
        name: String,
        status: ReadStatus,
        text: Option<String>,
        captured_at: u64,
    },
    Condition {
        name: String,
        status: Status,
        previous: Option<bool>,
        captured_at: u64,
    },
}

#[derive(Default)]
pub(crate) struct Updates {
    pub(crate) paused: bool,
    pub(crate) hidden: BTreeSet<usize>,
    pub(crate) eligible: BTreeSet<usize>,
    pub(crate) tip_text: HashMap<usize, String>,
    pending: VecDeque<(usize, Signal)>,
}

enum Probe {
    Delay,
    Image(ImageCondition, Duration),
    Text(TextReader, Duration),
}

struct Watch {
    index: usize,
    name: String,
    notify: bool,
    due: Instant,
    probe: Probe,
    last: Option<Status>,
    definite: Option<bool>,
}

impl Watch {
    fn prepare(
        index: usize,
        name: String,
        notify: bool,
        condition: &ObservationCondition,
        base: &Path,
        impressions: &ImpressionStore,
    ) -> Result<Self, String> {
        let mut due = Instant::now();
        let probe = match condition {
            ObservationCondition::Ui(UiCondition::Delay(delay)) => {
                due = due
                    .checked_add(Duration::from_millis(delay.duration_ms))
                    .ok_or("Observation delay is too large")?;
                Probe::Delay
            }
            ObservationCondition::Ui(UiCondition::Image(image)) => {
                let period = Duration::from_millis(image.poll_interval_ms());
                due.checked_add(period)
                    .ok_or("Observation period is too large")?;
                let matcher = ImageCondition::prepare(image.clone(), base, impressions.clone())
                    .map_err(|error| format!("strategies[{index}].{name}: {error}"))?;
                Probe::Image(matcher, period)
            }
            ObservationCondition::Text(TextObservation::Text {
                target,
                region,
                poll_interval_ms,
            }) => {
                let period = Duration::from_millis(poll_interval_ms.unwrap_or(500));
                if period.is_zero() || due.checked_add(period).is_none() {
                    return Err(format!(
                        "strategies[{index}].{name}: invalid text pollIntervalMs"
                    ));
                }
                let reader = TextReader::prepare(target, *region)
                    .map_err(|e| format!("strategies[{index}].{name}: {e}"))?;
                Probe::Text(reader, period)
            }
        };
        Ok(Self {
            index,
            name,
            notify,
            due,
            probe,
            last: None,
            definite: None,
        })
    }

    fn poll(&mut self, updates: &Mutex<Updates>) {
        let captured_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let status = match &self.probe {
            Probe::Delay => Status::Matched,
            Probe::Text(reader, period) => {
                let (status, text) = match reader.read() {
                    Ok(Some(text)) if text.is_empty() => (ReadStatus::Empty, None),
                    Ok(Some(text)) => (ReadStatus::Read, Some(text)),
                    Ok(None) => (ReadStatus::Unknown, None),
                    Err(error) => {
                        if self.last != Some(Status::Error) {
                            eprintln!("[Observation {}.{}] {error}", self.index, self.name);
                        }
                        (ReadStatus::Error, None)
                    }
                };
                self.due = Instant::now() + *period;
                self.last = (status == ReadStatus::Error).then_some(Status::Error);
                let mut updates = updates.lock().unwrap();
                updates.pending.retain(|(index, signal)| {
                    *index != self.index
                        || !matches!(signal, Signal::Text { name, .. } if *name == self.name)
                });
                let signal = Signal::Text {
                    name: self.name.clone(),
                    status,
                    text,
                    captured_at,
                };
                updates.pending.push_back((self.index, signal));
                return;
            }
            Probe::Image(matcher, period) => {
                let result = matcher.matches();
                self.due = Instant::now() + *period;
                match result {
                    Ok(Some(true)) => Status::Matched,
                    Ok(Some(false)) => Status::NotMatched,
                    Ok(None) => Status::Unknown,
                    Err(error) => {
                        if self.last != Some(Status::Error) {
                            eprintln!("[Observation {}.{}] {error}", self.index, self.name);
                        }
                        Status::Error
                    }
                }
            }
        };
        if self.last == Some(status) {
            return;
        }
        self.last = Some(status);
        let mut updates = updates.lock().unwrap();
        if self.name == "trigger" {
            if status == Status::Matched {
                updates.eligible.insert(self.index);
            } else {
                updates.eligible.remove(&self.index);
            }
        }
        if self.notify {
            updates.pending.retain(|(index, signal)| {
                *index != self.index
                    || !matches!(signal, Signal::Condition { name, .. } if *name == self.name)
            });
            let signal = Signal::Condition {
                name: self.name.clone(),
                status,
                previous: self.definite,
                captured_at,
            };
            if matches!(status, Status::Matched | Status::NotMatched) {
                self.definite = Some(status == Status::Matched);
            }
            updates.pending.push_back((self.index, signal));
        }
    }
}

struct Timer {
    refresh: bool,
    index: usize,
    period: Duration,
    due: Instant,
}

#[derive(Default)]
pub(crate) struct EventSource {
    timers: Vec<Timer>,
    stop: Option<mpsc::Sender<()>>,
    observer: Option<JoinHandle<()>>,
}

impl EventSource {
    pub(crate) fn start(
        jobs: &[Job],
        registry: &Registry,
        base: &Path,
        impressions: &ImpressionStore,
        updates: Arc<Mutex<Updates>>,
    ) -> Result<Self, String> {
        let mut source = Self::default();
        let mut watches = Vec::new();
        for (index, job) in jobs.iter().enumerate() {
            let strategy = &registry.entries[index];
            for (refresh, ms) in [(false, strategy.timer_ms), (true, strategy.tip_refresh_ms)] {
                if let Some(ms) = ms {
                    let period = Duration::from_millis(ms);
                    let due = Instant::now()
                        .checked_add(period)
                        .ok_or("Timer period is too large")?;
                    source.timers.push(Timer {
                        index,
                        refresh,
                        period,
                        due,
                    });
                }
            }
            for (name, condition) in &strategy.observations {
                watches.push(Watch::prepare(
                    index,
                    name.clone(),
                    true,
                    condition,
                    base,
                    impressions,
                )?);
            }
            if let Job::Initiative { condition, .. } = job {
                watches.push(Watch::prepare(
                    index,
                    "trigger".into(),
                    strategy.has(Hook::OnObservation),
                    &ObservationCondition::Ui(condition.clone()),
                    base,
                    impressions,
                )?);
            }
        }
        if !watches.is_empty() {
            let (stop, stopped) = mpsc::channel();
            source.stop = Some(stop);
            source.observer = Some(
                thread::Builder::new()
                    .name("nyra-observer".into())
                    .spawn(move || {
                        while !watches.is_empty() {
                            let index = watches
                                .iter()
                                .enumerate()
                                .min_by_key(|(_, w)| w.due)
                                .unwrap()
                                .0;
                            let wait = watches[index].due.saturating_duration_since(Instant::now());
                            if !matches!(
                                stopped.recv_timeout(wait),
                                Err(mpsc::RecvTimeoutError::Timeout)
                            ) {
                                break;
                            }
                            if updates.lock().unwrap().paused {
                                if !matches!(
                                    stopped.recv_timeout(Duration::from_millis(50)),
                                    Err(mpsc::RecvTimeoutError::Timeout)
                                ) {
                                    break;
                                }
                                continue;
                            }
                            watches[index].poll(&updates);
                            if matches!(watches[index].probe, Probe::Delay) {
                                watches.swap_remove(index);
                            }
                        }
                    })
                    .map_err(|e| e.to_string())?,
            );
        }
        Ok(source)
    }

    pub(crate) fn next(&mut self, updates: &Mutex<Updates>) -> Option<(usize, Signal)> {
        let now = Instant::now();
        let mut updates = updates.lock().unwrap();
        if updates.paused {
            return None;
        }
        for timer in &mut self.timers {
            if now < timer.due
                || updates.pending.iter().any(|(index, signal)| {
                    *index == timer.index
                        && match signal {
                            Signal::Timer { .. } => !timer.refresh,
                            Signal::Refresh => timer.refresh,
                            _ => false,
                        }
                })
            {
                continue;
            }
            let elapsed = timer.period + now.duration_since(timer.due);
            timer.due = now + timer.period;
            let signal = if timer.refresh {
                Signal::Refresh
            } else {
                Signal::Timer {
                    elapsed_ms: elapsed.as_millis() as u64,
                }
            };
            updates.pending.push_back((timer.index, signal));
        }
        updates.pending.pop_front()
    }
}

impl Drop for EventSource {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(worker) = self.observer.take() {
            let _ = worker.join();
        }
    }
}
