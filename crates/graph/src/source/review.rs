use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::config::edn::Reader;
use super::rename::invalid;
use super::{content_fingerprint, file, write, GraphSource, SourceError, WriteLock};
use crate::domain::OfMatrix;

pub(super) const JOURNAL: &str = "card-review-intent.json";
const MATRIX: &str = "logseq/srs-of-matrix.edn";

pub(crate) struct ReviewIntent {
    pub(crate) page: PathBuf,
    pub(crate) page_before: u64,
    pub(crate) page_after: u64,
    pub(crate) matrix_before: Option<u64>,
    pub(crate) matrix_after: String,
}

impl GraphSource {
    pub(crate) fn read_review_matrix(&self) -> Result<(OfMatrix, Option<u64>), SourceError> {
        let path = self.root().join(MATRIX);
        let text = self.review_matrix_text()?;
        let matrix = parse_matrix(text.as_deref().unwrap_or("nil"))
            .map_err(|reason| invalid(&path, &reason))?;
        Ok((matrix, text.as_deref().map(content_fingerprint)))
    }

    fn review_matrix_text(&self) -> Result<Option<String>, SourceError> {
        let path = self.root().join(MATRIX);
        match fs::symlink_metadata(self.root().join("logseq")) {
            Ok(_) => read_optional(&self.resolve_target(&path)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(SourceError::Io { path, source }),
        }
    }

    pub(crate) fn install_review_matrix(&self, intent: &ReviewIntent) -> Result<(), SourceError> {
        let path = self.root().join(MATRIX);
        let current = self.review_matrix_text()?;
        if current.as_deref() == Some(&intent.matrix_after) {
            return Ok(());
        }
        if current.as_deref().map(content_fingerprint) != intent.matrix_before {
            return Err(invalid(&path, "the OF matrix changed during a card review"));
        }
        let dir = self.root().join("logseq");
        match fs::create_dir(&dir) {
            Ok(()) => write::sync_directory(Some(self.root()))?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(source) => return Err(SourceError::Io { path: dir, source }),
        }
        let target = self.resolve_target(&path)?;
        if current.is_some() {
            write::write_text(&target, &intent.matrix_after)
        } else {
            write::install_new_text(&target, &intent.matrix_after)
        }
    }
}

impl ReviewIntent {
    pub(crate) fn new(
        page: PathBuf,
        before: &str,
        after: &str,
        matrix_before: Option<u64>,
        matrix: &OfMatrix,
    ) -> Self {
        Self {
            page,
            page_before: content_fingerprint(before),
            page_after: content_fingerprint(after),
            matrix_before,
            matrix_after: render_matrix(matrix),
        }
    }

    pub(crate) fn read(lock: &WriteLock) -> Result<Option<Self>, SourceError> {
        let path = lock.path().with_file_name(JOURNAL);
        let Some(text) = read_optional(&path)? else {
            return Ok(None);
        };
        let bad = || invalid(&path, "malformed card review intent");
        let value: Value = serde_json::from_str(&text).map_err(|_| bad())?;
        if value["version"].as_u64() != Some(1) {
            return Err(bad());
        }
        let page = PathBuf::from(value["page"].as_str().ok_or_else(bad)?);
        if super::kind_of_path(&page).is_none() {
            return Err(bad());
        }
        let matrix_after = value["matrixAfter"].as_str().ok_or_else(bad)?;
        parse_matrix(matrix_after).map_err(|_| bad())?;
        Ok(Some(Self {
            page,
            page_before: value["pageBefore"].as_u64().ok_or_else(bad)?,
            page_after: value["pageAfter"].as_u64().ok_or_else(bad)?,
            matrix_before: match value.get("matrixBefore").ok_or_else(bad)? {
                Value::Null => None,
                hash => Some(hash.as_u64().ok_or_else(bad)?),
            },
            matrix_after: matrix_after.to_owned(),
        }))
    }

    pub(crate) fn write(&self, lock: &WriteLock) -> Result<(), SourceError> {
        write::install_new_text(
            &lock.path().with_file_name(JOURNAL),
            &json!({
                "version": 1,
                "page": self.page,
                "pageBefore": self.page_before,
                "pageAfter": self.page_after,
                "matrixBefore": self.matrix_before,
                "matrixAfter": self.matrix_after,
            })
            .to_string(),
        )
    }

    pub(crate) fn clear(lock: &WriteLock) -> Result<(), SourceError> {
        let path = lock.path().with_file_name(JOURNAL);
        write::remove_text(&path)?;
        write::sync_directory(path.parent())
    }
}

fn read_optional(path: &Path) -> Result<Option<String>, SourceError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => file::read_text(path).map(Some),
        Ok(_) => Err(invalid(path, "expected a regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(SourceError::Io {
            path: path.to_owned(),
            source,
        }),
    }
}

fn parse_matrix(text: &str) -> Result<OfMatrix, String> {
    let mut reader = Reader::new(text.trim_start_matches('\u{feff}'));
    let mut matrix = OfMatrix::default();
    reader.skip_trivia();
    if reader.peek() == Some(b'{') {
        reader.bump();
        while !matrix_end(&mut reader)? {
            let repeats = matrix_number(&mut reader)?;
            reader.skip_trivia();
            if reader.peek() != Some(b'{') {
                return Err("expected a map of ease factors".into());
            }
            reader.bump();
            while !matrix_end(&mut reader)? {
                let ease = matrix_number(&mut reader)?;
                let factor = matrix_number(&mut reader)?;
                matrix
                    .set(repeats, ease, factor)
                    .map_err(|error| error.to_string())?;
            }
        }
    } else if !reader.at_end() && reader.atom() != "nil" {
        return Err("expected an OF matrix map or nil".into());
    }
    reader.skip_trivia();
    if !reader.at_end() {
        return Err("unexpected data after the OF matrix".into());
    }
    Ok(matrix)
}

fn matrix_end(reader: &mut Reader<'_>) -> Result<bool, String> {
    reader.skip_trivia();
    match reader.peek() {
        Some(b'}') => {
            reader.bump();
            Ok(true)
        }
        None => Err("unterminated OF matrix map".into()),
        _ => Ok(false),
    }
}

fn matrix_number<T: std::str::FromStr>(reader: &mut Reader<'_>) -> Result<T, String> {
    reader.skip_trivia();
    reader
        .atom()
        .parse()
        .map_err(|_| "expected a numeric OF matrix entry".into())
}

fn render_matrix(matrix: &OfMatrix) -> String {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for (repeats, ease, factor) in matrix.entries() {
        groups.entry(repeats).or_default().push((ease, factor));
    }
    let mut text = String::from("{");
    for (repeats, entries) in groups {
        text.push_str(&format!("{repeats} {{"));
        for (ease, factor) in entries {
            text.push_str(&format!("{ease:e} {factor:e} "));
        }
        text.push_str("} ");
    }
    text.push_str("}\n");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_logseq_matrix_maps_and_rejects_invalid_values() {
        let matrix =
            parse_matrix("{0 {2.5 3.58, 2.6 4}, ; learned\n 2 {3 1e-2}}").expect("Logseq matrix");
        assert_eq!(matrix.factor(0, 2.5), Some(3.58));
        assert_eq!(matrix.factor(0, 2.6), Some(4.0));
        assert_eq!(matrix.factor(2, 3.0), Some(0.01));
        assert_eq!(
            parse_matrix(&render_matrix(&matrix)).expect("round trip"),
            matrix
        );
        assert!(parse_matrix("nil").expect("empty matrix").is_empty());
        assert!(parse_matrix("{0 {2.5 NaN}}").is_err());
        assert!(parse_matrix("{0 {2.5 3.58}").is_err());
    }
}
