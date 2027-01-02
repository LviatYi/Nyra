use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
};

use crate::controller::events::timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum Operation {
    Get {
        key: String,
    },
    Set {
        key: String,
        value: Value,
        #[serde(rename = "ttlMs")]
        ttl_ms: Option<u64>,
    },
    Delete {
        key: String,
    },
    Flush,
}

#[derive(Default)]
pub(super) struct Storage {
    store: Option<Store>,
    next_expiry: Option<u64>,
    changed: bool,
}

#[derive(Deserialize, Serialize, PartialEq)]
struct Record {
    key: String,
    value: Value,
    expires: Option<u64>,
}

struct Store {
    directory: PathBuf,
    values: HashMap<blake3::Hash, Record>,
    dirty: HashSet<blake3::Hash>,
}

impl Storage {
    pub fn open(&mut self, base: &Path, strategy: &str) -> Result<(), String> {
        let directory = base
            .join(".nyra")
            .join(blake3::hash(strategy.as_bytes()).to_hex().as_str());
        let store = Store::load(directory).map_err(|e| format!("Storage {strategy}: {e}"))?;
        self.store = Some(store);
        Ok(())
    }

    pub fn access(&mut self, operation: Operation) -> Result<Option<Value>, String> {
        let store = self.store.as_mut().ok_or("State is not open")?;
        match operation {
            Operation::Get { key } => {
                let hash = blake3::hash(key.as_bytes());
                return Ok(store
                    .values
                    .get(&hash)
                    .filter(|record| record.expires.is_none_or(|t| t > timestamp()))
                    .map(|r| r.value.clone()));
            }
            Operation::Set { key, value, ttl_ms } => {
                let expires = ttl_ms.map(|ttl| timestamp().saturating_add(ttl));
                let value = Record {
                    key: key.clone(),
                    value,
                    expires,
                };
                if serde_json::to_vec(&value).map_err(|e| e.to_string())?.len()
                    > super::MAX_LINE_BYTES - 256
                {
                    return Err("Storage value exceeds the SDK response limit".into());
                }
                let hash = blake3::hash(key.as_bytes());
                if store.values.get(&hash) != Some(&value) {
                    store.values.insert(hash, value);
                    store.dirty.insert(hash);
                    self.changed = true;
                }
            }
            Operation::Delete { key } => {
                let hash = blake3::hash(key.as_bytes());
                if store.values.remove(&hash).is_some() {
                    store.dirty.insert(hash);
                    self.changed = true;
                }
            }
            Operation::Flush => store.flush().map_err(|e| format!("State: {e}"))?,
        }
        Ok(None)
    }

    pub fn flush(&mut self) -> Result<(), String> {
        if let Some(store) = &mut self.store {
            store.values.retain(|hash, record| {
                let keep = record.expires.is_none_or(|t| t > timestamp());
                if !keep {
                    store.dirty.insert(*hash);
                }
                keep
            });
            store.flush().map_err(|e| format!("State: {e}"))?;
        }
        Ok(())
    }

    pub fn changed(&self) -> bool {
        self.changed || self.next_expiry.is_some_and(|t| t <= timestamp())
    }

    pub fn refresh(&mut self) {
        let now = timestamp();
        self.changed = false;
        self.next_expiry = None;
        if let Some(store) = &mut self.store {
            store.values.retain(|hash, record| {
                if let Some(expiry) = record.expires {
                    if expiry <= now {
                        store.dirty.insert(*hash);
                        return false;
                    }
                    self.next_expiry = Some(self.next_expiry.unwrap_or(expiry).min(expiry));
                }
                true
            });
        }
    }

    pub fn snapshot(&self) -> std::collections::BTreeMap<String, Value> {
        let now = timestamp();
        self.store
            .iter()
            .flat_map(|store| store.values.values())
            .filter(|record| record.expires.is_none_or(|t| t > now))
            .map(|record| (record.key.clone(), record.value.clone()))
            .collect()
    }
}

impl Store {
    fn load(directory: PathBuf) -> io::Result<Self> {
        let mut store = Self {
            directory,
            values: HashMap::new(),
            dirty: HashSet::new(),
        };
        let entries = match fs::read_dir(&store.directory) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(store),
            Err(e) => return Err(e),
        };
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let Some(hash) = path
                .file_stem()
                .and_then(|s| blake3::Hash::from_hex(s.as_encoded_bytes()).ok())
            else {
                continue;
            };
            let bytes = fs::read(&path)?;
            if bytes.len() > super::MAX_LINE_BYTES - 256 {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    format!("Storage record {hash} exceeds the SDK response limit"),
                ));
            }
            let value = serde_json::from_slice(&bytes).map_err(|e| {
                io::Error::new(
                    ErrorKind::InvalidData,
                    format!("Invalid storage record {hash}: {e}"),
                )
            })?;
            store.values.insert(hash, value);
        }
        Ok(store)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.dirty.is_empty() {
            return Ok(());
        }
        fs::create_dir_all(&self.directory)?;
        for hash in &self.dirty {
            let path = self.directory.join(format!("{hash}.json"));
            if let Some(value) = self.values.get(hash) {
                let temp = path.with_extension(format!("{}.tmp", std::process::id()));
                let mut file = File::create(&temp)?;
                file.write_all(&serde_json::to_vec(value)?)?;
                file.sync_all()?;
                drop(file);
                fs::rename(temp, path)?;
            } else if let Err(e) = fs::remove_file(path)
                && e.kind() != ErrorKind::NotFound
            {
                return Err(e);
            }
        }
        self.dirty.clear();
        Ok(())
    }
}
