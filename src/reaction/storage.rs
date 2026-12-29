use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
};

use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum Operation {
    Open,
    Get { key: String },
    Set { key: String, value: Value },
    Delete { key: String },
    Flush,
}

#[derive(Default)]
pub(super) struct Storage {
    stores: HashMap<String, Store>,
}

struct Store {
    directory: PathBuf,
    values: HashMap<blake3::Hash, Value>,
    dirty: HashSet<blake3::Hash>,
}

impl Storage {
    pub fn access(
        &mut self,
        base: &Path,
        strategy: &str,
        operation: Operation,
    ) -> Result<Option<Value>, String> {
        if strategy.trim().is_empty() {
            return Err("Storage requires a strategy id".into());
        }
        if let Operation::Open = operation {
            if self.stores.contains_key(strategy) {
                return Err(format!("Storage {strategy} is already open"));
            }
            let directory = base
                .join(".nyra")
                .join(blake3::hash(strategy.as_bytes()).to_hex().as_str());
            let store = Store::load(directory).map_err(|e| format!("Storage {strategy}: {e}"))?;
            self.stores.insert(strategy.to_owned(), store);
            return Ok(None);
        }
        let store = self
            .stores
            .get_mut(strategy)
            .ok_or_else(|| format!("Storage {strategy} is not open"))?;
        match operation {
            Operation::Get { key } => {
                return Ok(store.values.get(&blake3::hash(key.as_bytes())).cloned());
            }
            Operation::Set { key, value } => {
                if serde_json::to_vec(&value).map_err(|e| e.to_string())?.len()
                    > super::MAX_LINE_BYTES - 256
                {
                    return Err("Storage value exceeds the SDK response limit".into());
                }
                let hash = blake3::hash(key.as_bytes());
                if store.values.get(&hash) != Some(&value) {
                    store.values.insert(hash, value);
                    store.dirty.insert(hash);
                }
            }
            Operation::Delete { key } => {
                let hash = blake3::hash(key.as_bytes());
                if store.values.remove(&hash).is_some() {
                    store.dirty.insert(hash);
                }
            }
            Operation::Flush => store
                .flush()
                .map_err(|e| format!("Storage {strategy}: {e}"))?,
            Operation::Open => unreachable!(),
        }
        Ok(None)
    }

    pub fn flush(&mut self) -> Result<(), String> {
        let mut errors = Vec::new();
        for (strategy, store) in &mut self.stores {
            if let Err(error) = store.flush() {
                errors.push(format!("Storage {strategy}: {error}"));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n"))
        }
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
