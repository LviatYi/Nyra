use bevy::{
    prelude::*,
    tasks::{IoTaskPool, Task, block_on},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const CHAOS_LIMIT: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Offset {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct OffsetImpression {
    offsets: Vec<Offset>,
    chaotic: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ScaleImpression {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Impressions {
    version: u32,
    offsets: HashMap<String, OffsetImpression>,
    #[serde(default)]
    scales: HashMap<String, ScaleImpression>,
}

struct State {
    path: PathBuf,
    data: Impressions,
    dirty: bool,
    last_check: Instant,
    saving: Option<Task<bool>>,
}

fn save(path: &Path, data: &Impressions) -> bool {
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let result = serde_json::to_vec(data)
        .map_err(std::io::Error::from)
        .and_then(|bytes| fs::write(&temp, bytes))
        .and_then(|_| fs::rename(temp, path));
    if let Err(error) = result {
        eprintln!("[Perception] Unable to save impressions: {error}");
        return false;
    }
    true
}

impl State {
    fn finish_save(&mut self) {
        if let Some(task) = self.saving.take() {
            self.dirty |= !block_on(task);
        }
    }

    fn flush(&mut self) {
        self.finish_save();
        if self.dirty {
            self.dirty = !save(&self.path, &self.data);
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.flush();
    }
}

#[derive(Clone, Resource)]
pub(crate) struct ImpressionStore(Arc<Mutex<State>>);

impl ImpressionStore {
    pub(crate) fn open(base: &Path) -> Self {
        let path = base.join(".nyra-impressions.json");
        let mut data = Impressions {
            version: 1,
            ..Default::default()
        };
        match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Impressions>(&bytes) {
                Ok(saved) if saved.version == 1 => data = saved,
                _ => {
                    eprintln!(
                        "[Perception] Invalid or unsupported impressions: {}",
                        path.display()
                    );
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => eprintln!("[Perception] Unable to read impressions: {error}"),
        }
        Self(Arc::new(Mutex::new(State {
            path,
            data,
            dirty: false,
            last_check: Instant::now(),
            saving: None,
        })))
    }

    pub(crate) fn for_directory(&self, base: &Path) -> Self {
        if self.0.lock().unwrap().path.parent() == Some(base) {
            self.clone()
        } else {
            Self::open(base)
        }
    }

    pub(crate) fn flush(&self) {
        self.0.lock().unwrap().flush();
    }

    pub(crate) fn save_if_due(&self) {
        let Ok(mut state) = self.0.try_lock() else {
            return;
        };
        if state.last_check.elapsed() < Duration::from_secs(5) {
            return;
        }
        state.last_check = Instant::now();
        if state
            .saving
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            return;
        }
        state.finish_save();
        if !state.dirty {
            return;
        }
        let path = state.path.clone();
        let snapshot = state.data.clone();
        // New observations mark the store dirty again while this snapshot is written.
        state.dirty = false;
        if let Some(pool) = IoTaskPool::try_get() {
            state.saving = Some(pool.spawn(async move { save(&path, &snapshot) }));
        } else {
            // Headless commands have no Bevy pools. Keep the runner free to sample.
            drop(state);
            if !save(&path, &snapshot) {
                self.0.lock().unwrap().dirty = true;
            }
        }
    }

    pub(crate) fn offsets(&self, key: &str) -> Vec<Offset> {
        let state = self.0.lock().unwrap();
        state
            .data
            .offsets
            .get(key)
            .filter(|entry| !entry.chaotic)
            .map(|entry| entry.offsets.clone())
            .unwrap_or_default()
    }
    pub(crate) fn scale(&self, key: &str) -> Option<ScaleImpression> {
        self.0.lock().unwrap().data.scales.get(key).copied()
    }

    pub(crate) fn observe_scale(&self, key: &str, impression: ScaleImpression) {
        let mut state = self.0.lock().unwrap();
        if state.data.scales.get(key) == Some(&impression) {
            return;
        }
        state.data.scales.insert(key.to_owned(), impression);
        state.dirty = true;
    }
    pub(crate) fn observe(&self, key: &str, offset: Offset) {
        if offset == (Offset { x: 0, y: 0 }) {
            return;
        }
        let mut state = self.0.lock().unwrap();
        let entry = state.data.offsets.entry(key.to_owned()).or_default();
        if entry.chaotic {
            return;
        }
        if entry.offsets.first() == Some(&offset) {
            return;
        }
        if let Some(index) = entry.offsets.iter().position(|item| *item == offset) {
            entry.offsets.remove(index);
        }
        entry.offsets.insert(0, offset);
        if entry.offsets.len() > CHAOS_LIMIT {
            entry.chaotic = true;
            entry.offsets.clear();
        }
        state.dirty = true;
    }
}

pub(crate) fn save_impressions(store: Res<ImpressionStore>) {
    store.save_if_due();
}
