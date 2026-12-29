use super::{Collection, Declaration};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub(crate) struct Document {
    pub path: PathBuf,
    pub collection: Collection,
    single: bool,
    saved: Option<blake3::Hash>,
}

impl Document {
    pub fn open(path: &Path) -> Result<Self, String> {
        let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let source = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
        let parse_error = |e| format!("{}: {e}", path.display());
        let value: serde_json::Value = serde_json::from_slice(source).map_err(parse_error)?;
        let single = value.get("strategies").is_none();
        let collection = if single {
            Collection {
                strategies: vec![serde_json::from_slice(source).map_err(parse_error)?],
                timeout_ms: None,
            }
        } else {
            serde_json::from_slice(source).map_err(parse_error)?
        };
        Ok(Self {
            path: path.to_owned(),
            collection,
            single,
            saved: Some(blake3::hash(&bytes)),
        })
    }

    pub fn new(path: PathBuf, strategy: Declaration) -> Self {
        Self {
            path,
            collection: Collection {
                strategies: vec![strategy],
                timeout_ms: None,
            },
            single: true,
            saved: None,
        }
    }

    pub fn base(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("."))
    }

    pub fn save(&mut self) -> Result<(), String> {
        let mut bytes = if self.single && self.collection.strategies.len() == 1 {
            serde_json::to_vec_pretty(&self.collection.strategies[0])
        } else {
            serde_json::to_vec_pretty(&self.collection)
        }
        .map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        let current = match fs::read(&self.path) {
            Ok(data) => Some(blake3::hash(&data)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.to_string()),
        };
        if current != self.saved {
            return Err("文件已在外部修改，请重新加载后再编辑".into());
        }
        let tmp = self
            .path
            .with_extension(format!("{}.tmp", std::process::id()));
        let mut file = fs::File::create_new(&tmp).map_err(|e| e.to_string())?;
        let written = file.write_all(&bytes).and_then(|_| file.sync_all());
        drop(file);
        if let Err(e) = written.and_then(|_| fs::rename(&tmp, &self.path)) {
            let _ = fs::remove_file(tmp);
            return Err(format!("保存失败 · {e}"));
        }
        self.saved = Some(blake3::hash(&bytes));
        Ok(())
    }
}
