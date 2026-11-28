use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::{content_fingerprint, file, write, GraphSource, PageFile, SourceError, WriteLock};

pub(crate) const JOURNAL: &str = "rename-intent.json";

#[derive(Debug)]
pub(crate) struct RenameStep {
    pub(crate) path: PathBuf,
    pub(crate) post: Option<String>,
}

#[derive(Debug)]
pub(crate) struct RenameIntent {
    pub(crate) signature: String,
    pub(crate) files: BTreeMap<PathBuf, u64>,
    pub(crate) steps: Vec<RenameStep>,
}

impl GraphSource {
    pub(crate) fn rename_signature(&self) -> String {
        json!([self.signature(), self.config.home()]).to_string()
    }

    pub(crate) fn rename_configuration_references(&self, key: &str) -> bool {
        self.config
            .favorites()
            .iter()
            .map(String::as_str)
            .chain(self.config.home())
            .any(|name| crate::domain::page_name_key(name) == key)
    }

    pub(crate) fn rename_path_hash(&self, path: &Path) -> Result<Option<u64>, SourceError> {
        let target = self.rename_target(path)?;
        match fs::symlink_metadata(&target) {
            Ok(metadata) if metadata.is_file() => {
                Ok(Some(content_fingerprint(&file::read_text(&target)?)))
            }
            Ok(_) => Err(invalid(
                &target,
                "rename requires a regular file, not a directory or symlink",
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(SourceError::Io {
                path: target,
                source,
            }),
        }
    }

    fn rename_target(&self, path: &Path) -> Result<PathBuf, SourceError> {
        validate_path(path)?;
        let absolute = self.root().join(path);
        let resolved = self.resolve_target(&absolute)?;
        if resolved != absolute {
            return Err(invalid(
                path,
                "rename cannot use symlinked page directories",
            ));
        }
        Ok(resolved)
    }

    pub(crate) fn rename_install(
        &self,
        step: &RenameStep,
        pre: Option<u64>,
    ) -> Result<(), SourceError> {
        if self.rename_path_hash(&step.path)? != pre {
            return Err(invalid(
                &step.path,
                "rename input changed before the file step",
            ));
        }
        let target = self.rename_target(&step.path)?;
        match (&step.post, pre) {
            (Some(text), None) => write::install_new_text(&target, text),
            (Some(text), Some(_)) => write::write_text(&target, text),
            (None, _) => {
                write::remove_text(&target)?;
                write::sync_directory(target.parent())
            }
        }
    }

    pub(crate) fn sync_rename_path(&self, path: &Path) -> Result<(), SourceError> {
        write::sync_directory(self.rename_target(path)?.parent())
    }

    pub(crate) fn rename_inventory(
        &self,
    ) -> Result<BTreeMap<PathBuf, (PageFile, String)>, SourceError> {
        self.discover()?
            .into_iter()
            .map(|file| {
                let path = file.relative_path().to_owned();
                let text = file.read_text()?;
                Ok((path, (file, text)))
            })
            .collect()
    }
}

impl RenameIntent {
    pub(crate) fn read(lock: &WriteLock) -> Result<Option<Self>, SourceError> {
        let path = lock.path().with_file_name(JOURNAL);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => return Err(invalid(&path, "rename intent must be a regular file")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(SourceError::Io { path, source }),
        }
        let bad = || invalid(&path, "malformed or unsupported rename intent");
        let value: Value = serde_json::from_str(&file::read_text(&path)?).map_err(|_| bad())?;
        if value["version"].as_u64() != Some(1) {
            return Err(bad());
        }
        let signature = value["signature"].as_str().ok_or_else(bad)?.to_owned();
        let mut files = BTreeMap::new();
        for (name, hash) in value["files"].as_object().ok_or_else(bad)? {
            let relative = PathBuf::from(name);
            validate_path(&relative)?;
            files.insert(relative, hash.as_u64().ok_or_else(bad)?);
        }
        let mut steps = Vec::new();
        for item in value["steps"].as_array().ok_or_else(bad)? {
            let relative = PathBuf::from(item["path"].as_str().ok_or_else(bad)?);
            validate_path(&relative)?;
            let post = match item.get("post").ok_or_else(bad)? {
                Value::Null => None,
                value => Some(value.as_str().ok_or_else(bad)?.to_owned()),
            };
            let recorded = item.get("hash").ok_or_else(bad)?;
            if *recorded != json!(post.as_deref().map(content_fingerprint)) {
                return Err(bad());
            }
            steps.push(RenameStep {
                path: relative,
                post,
            });
        }
        let intent = Self {
            signature,
            files,
            steps,
        };
        intent.validate().then_some(Some(intent)).ok_or_else(bad)
    }

    pub(crate) fn write(&self, lock: &WriteLock) -> Result<(), SourceError> {
        let path = lock.path().with_file_name(JOURNAL);
        if !self.validate() {
            return Err(invalid(&path, "invalid rename operation order"));
        }
        let files = self
            .files
            .iter()
            .map(|(relative, hash)| {
                let name = relative
                    .to_str()
                    .ok_or_else(|| invalid(relative, "rename path must be UTF-8"))?;
                Ok((name.to_owned(), json!(hash)))
            })
            .collect::<Result<serde_json::Map<_, _>, _>>()?;
        let steps: Vec<_> = self.steps.iter().map(|step| json!({
            "path": step.path, "post": step.post, "hash": step.post.as_deref().map(content_fingerprint),
        })).collect();
        write::install_new_text(
            &path,
            &json!({"version":1, "signature":self.signature, "files":files, "steps":steps})
                .to_string(),
        )
    }

    fn validate(&self) -> bool {
        let [first, middle @ .., last] = self.steps.as_slice() else {
            return false;
        };
        first.post.is_some()
            && !self.files.contains_key(&first.path)
            && last.post.is_none()
            && self.files.contains_key(&last.path)
            && super::kind_of_path(&first.path) == Some(crate::domain::PageKind::Page)
            && super::kind_of_path(&last.path) == Some(crate::domain::PageKind::Page)
            && middle.windows(2).all(|pair| pair[0].path < pair[1].path)
            && middle.iter().all(|step| {
                step.path != last.path
                    && self.files.get(&step.path).is_some_and(|pre| {
                        step.post
                            .as_deref()
                            .is_some_and(|text| content_fingerprint(text) != *pre)
                    })
            })
    }

    pub(crate) fn clear(lock: &WriteLock) -> Result<(), SourceError> {
        let path = lock.path().with_file_name(JOURNAL);
        write::remove_text(&path)?;
        write::sync_directory(path.parent())
    }
}

fn validate_path(path: &Path) -> Result<(), SourceError> {
    if super::kind_of_path(path).is_some()
        && path
            .file_stem()
            .is_some_and(|name| !name.as_encoded_bytes().starts_with(b"."))
        && path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
    {
        Ok(())
    } else {
        Err(invalid(
            path,
            "rename path must locate a Markdown page or journal",
        ))
    }
}

pub(super) fn invalid(path: &Path, detail: &str) -> SourceError {
    SourceError::Io {
        path: path.to_owned(),
        source: io::Error::new(io::ErrorKind::InvalidData, detail),
    }
}
