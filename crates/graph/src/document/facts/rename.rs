use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use super::links::{
    closing_run, extract_links, inside_brackets, mask_link_labels, run_length, starts_tag, tag_end,
};
use super::{properties, PageDocument, PageFacts, Property, VisibleLines};
use crate::document::parser::{marker_content_start, trim_indent, Fence};
use crate::domain::page_name_key;

pub(crate) struct RenameDocument {
    document: PageDocument,
    facts: PageFacts,
}

impl RenameDocument {
    pub(crate) fn new(source: &str) -> Self {
        let document = PageDocument::parse(source);
        let facts = PageFacts::extract(&document);
        Self { document, facts }
    }

    fn lines(&self, read_callouts: bool) -> impl Iterator<Item = (usize, &str)> {
        let lines = self.document.lines();
        let starts: BTreeSet<_> = self
            .facts
            .blocks()
            .iter()
            .map(|block| block.own_span().start())
            .collect();
        let lines_with_content = lines.iter().enumerate().map(move |(i, line)| {
            let text = line.text();
            (
                i,
                if starts.contains(&i) {
                    &text[marker_content_start(text).unwrap_or(0)..]
                } else {
                    text
                },
            )
        });
        let visible = if read_callouts {
            VisibleLines::for_references(lines_with_content)
        } else {
            VisibleLines::new(lines_with_content)
        };
        visible.map(|(i, _)| (i, lines[i].text()))
    }

    fn properties(&self) -> impl Iterator<Item = &Property> {
        self.facts.properties().iter().chain(
            self.facts
                .blocks()
                .iter()
                .flat_map(|block| block.properties()),
        )
    }

    pub(crate) fn aliases(&self) -> impl Iterator<Item = String> + '_ {
        self.facts
            .properties()
            .iter()
            .filter(|p| matches!(p.normalized_key(), "alias" | "aliases"))
            .flat_map(|p| super::property_list_targets(p.value()))
    }

    pub(crate) fn claims(&self) -> BTreeSet<String> {
        let mut names = self
            .facts
            .blocks()
            .iter()
            .flat_map(super::BlockFacts::task_ref_names)
            .map(page_name_key)
            .collect::<BTreeSet<_>>();
        for (_, line) in self.lines(true) {
            let links = extract_links(line);
            names.extend(
                links
                    .page_refs
                    .iter()
                    .chain(&links.tags)
                    .map(|name| page_name_key(name)),
            );
        }
        for property in self.properties().filter(|p| is_list(p)) {
            names.extend(
                super::property_list_targets(property.value())
                    .iter()
                    .map(|name| page_name_key(name)),
            );
        }
        names
    }

    pub(crate) fn rewrite(
        &self,
        old: &str,
        new: &str,
        title: bool,
    ) -> Result<Option<String>, &'static str> {
        self.refuse_advanced_query(old)?;
        if self
            .facts
            .blocks()
            .iter()
            .flat_map(super::BlockFacts::task_ref_names)
            .any(|name| name.eq_ignore_ascii_case(old))
        {
            return Err("affected task marker or priority reference");
        }
        let mut titles = properties::extract_properties(
            self.lines(false)
                .take_while(|(i, _)| self.document.preamble().contains(*i)),
        )
        .into_iter()
        .filter(|p| p.normalized_key() == "title");
        let title_line = if title {
            let front_matter = self
                .document
                .lines()
                .first()
                .is_some_and(|line| line.text().trim() == "---");
            if front_matter && self.facts.property("title").is_some() {
                return Err("front-matter title overrides cannot be renamed");
            }
            match titles.next() {
                Some(p)
                    if titles.next().is_some()
                        || self.facts.property("title") != Some(&p)
                        || page_name_key(p.value()) != old =>
                {
                    return Err("ambiguous preamble title")
                }
                Some(p) => Some(p.line()),
                None => None,
            }
        } else {
            None
        };
        let properties: BTreeMap<_, _> = self.properties().map(|p| (p.line(), p)).collect();
        let mut edited = BTreeMap::new();
        let mut macro_open = false;
        for (i, line) in self.lines(true) {
            let marker = marker_content_start(line).unwrap_or(0);
            let property = properties.get(&i);
            let start = if property.is_some() {
                line[marker..]
                    .find("::")
                    .map_or(marker, |offset| marker + offset + 2)
            } else {
                marker
            };
            let value = &line[start..];
            let masked = mask_code(value);
            let lower = masked.to_ascii_lowercase();
            let directive = lower.trim_start();
            let spans = target_spans(&masked, old)?;
            let affected = !spans.is_empty() || {
                let links = extract_links(value);
                links
                    .page_refs
                    .iter()
                    .chain(&links.tags)
                    .any(|name| page_name_key(name) == old)
            };
            if (affected || has_quoted_target(value, old))
                && (macro_open || masked.contains("{{") || directive.starts_with("#+query"))
            {
                return Err("affected query or macro reference");
            }
            if let Some(open) = masked.rfind("{{") {
                macro_open = masked.rfind("}}").is_none_or(|close| close < open);
            } else if masked.contains("}}") {
                macro_open = false;
            }
            let replacement = if title_line == Some(i) {
                let at = value.len() - value.trim_start().len();
                format!("{}{new}{}", &value[..at], &value[value.trim_end().len()..])
            } else {
                if property
                    .is_some_and(|p| matches!(p.normalized_key(), "id" | "title") && affected)
                {
                    return Err("affected identity or title property");
                }
                let mut replacement = value.to_owned();
                for (span, promote) in spans.into_iter().rev() {
                    if value[span.clone()] != masked[span.clone()] {
                        return Err("reference target crosses inline code");
                    }
                    if promote && tag_end(new) != new.len() {
                        replacement.replace_range(span, &format!("[[{new}]]"));
                    } else {
                        replacement.replace_range(span, new);
                    }
                }
                if property.is_some_and(|p| is_list(p)) {
                    let targets = |text: &str| {
                        super::property_list_targets(text)
                            .iter()
                            .map(|name| page_name_key(name))
                            .collect::<BTreeSet<_>>()
                    };
                    let remaining = targets(&replacement);
                    if remaining.contains(old) {
                        return Err("affected plain alias or tag property entry");
                    }
                    let mut expected = targets(value);
                    if property.is_some_and(|p| matches!(p.normalized_key(), "alias" | "aliases")) {
                        if remaining != expected {
                            return Err("rewriting this property would change an explicit alias");
                        }
                    } else {
                        if expected.remove(old) {
                            expected.insert(page_name_key(new));
                        }
                        if remaining != expected {
                            return Err(
                                "rewriting this property would change an unrelated tag target",
                            );
                        }
                    }
                }
                if affected || value != replacement {
                    validate_links(value, &replacement, old, new)?;
                }
                replacement
            };
            if value != replacement {
                edited.insert(i, format!("{}{replacement}", &line[..start]));
            }
        }
        if edited.is_empty() {
            return Ok(None);
        }
        let mut output = String::new();
        if self.document.has_bom() {
            output.push('\u{feff}');
        }
        for (i, line) in self.document.lines().iter().enumerate() {
            output.push_str(edited.get(&i).map_or(line.text(), String::as_str));
            if let Some(ending) = line.ending() {
                output.push_str(ending.as_str());
            }
        }
        self.validate_document(&Self::new(&output))?;
        Ok(Some(output))
    }

    fn refuse_advanced_query(&self, old: &str) -> Result<(), &'static str> {
        let mut fence: Option<Fence> = None;
        let mut query = false;
        for line in self.document.lines() {
            let raw = line.text();
            if let Some(active) = fence {
                if active.closes(trim_indent(raw)) {
                    fence = None;
                    query = false;
                } else if query
                    && (has_quoted_target(raw, old)
                        || extract_links(raw)
                            .page_refs
                            .iter()
                            .any(|name| page_name_key(name) == old)
                        || extract_links(raw)
                            .tags
                            .iter()
                            .any(|name| page_name_key(name) == old))
                {
                    return Err("affected advanced query reference");
                }
            } else {
                let content = trim_indent(&raw[marker_content_start(raw).unwrap_or(0)..]);
                fence = Fence::open(content);
                query = content.to_ascii_lowercase().starts_with("#+begin_query");
            }
        }
        Ok(())
    }

    fn validate_document(&self, after: &Self) -> Result<(), &'static str> {
        let structure = |doc: &PageDocument| {
            doc.blocks_in_preorder()
                .into_iter()
                .map(|b| (b.marker(), b.indent(), b.own_span(), b.subtree_span()))
                .collect::<Vec<_>>()
        };
        if structure(&self.document) != structure(&after.document)
            || !self
                .properties()
                .map(|p| (p.key(), p.line()))
                .eq(after.properties().map(|p| (p.key(), p.line())))
            || !self
                .facts
                .blocks()
                .iter()
                .map(super::BlockFacts::durable_id)
                .eq(after
                    .facts
                    .blocks()
                    .iter()
                    .map(super::BlockFacts::durable_id))
        {
            return Err("rewrite changes block structure, property keys or durable IDs");
        }
        Ok(())
    }
}

fn has_quoted_target(text: &str, old: &str) -> bool {
    text.split('"')
        .skip(1)
        .step_by(2)
        .any(|value| page_name_key(value) == old)
}

fn is_list(p: &Property) -> bool {
    matches!(p.normalized_key(), "alias" | "aliases" | "tag" | "tags")
}

fn mask_code(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut masked = bytes.to_vec();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'`' {
            i += 1;
            continue;
        }
        let len = run_length(bytes, i);
        if let Some(end) = closing_run(bytes, i + len, len) {
            masked[i..end].fill(b' ');
            i = end;
        } else {
            i += len;
        }
    }
    String::from_utf8_lossy(&masked).into_owned()
}

fn target_spans(line: &str, old: &str) -> Result<Vec<(Range<usize>, bool)>, &'static str> {
    let scoped = mask_link_labels(line);
    let mut spans = Vec::new();
    let mut end = 0;
    while let Some(offset) = line[end..].find("[[") {
        let start = end + offset;
        let body = start + 2;
        let Some(close) = line[body..].find("]]").map(|i| body + i) else {
            break;
        };
        end = close + 2;
        let raw = line[body..close]
            .split(['|', ']'])
            .next()
            .unwrap_or_default();
        let target = raw.trim();
        if page_name_key(target) == old {
            let first = body + raw.len() - raw.trim_start().len();
            if scoped[start..end] != line[start..end]
                || line[..start].ends_with('\\')
                || line[body..close].contains("[[")
            {
                return Err("affected nested, escaped or non-wiki link");
            }
            spans.push((first..first + target.len(), false));
        }
    }
    for (i, _) in scoped.match_indices('#') {
        let previous = scoped[..i].chars().next_back();
        let start = i + 1;
        let after = &scoped[start..];
        let end = tag_end(after);
        if end > 0
            && starts_tag(previous)
            && !inside_brackets(previous, &after[end..])
            && page_name_key(&after[..end]) == old
        {
            if spans.iter().any(|(span, _)| span.contains(&start))
                || line[..i]
                    .rfind("[[")
                    .is_some_and(|open| !line[open..i].contains("]]"))
            {
                return Err("affected tag inside a wiki label or target");
            }
            spans.push((start..start + end, true));
        }
    }
    spans.sort_by_key(|(span, _)| span.start);
    Ok(spans)
}

fn validate_links(before: &str, after: &str, old: &str, new: &str) -> Result<(), &'static str> {
    let before = extract_links(before);
    let after = extract_links(after);
    let new = page_name_key(new);
    let replace = |names: &[String]| {
        names
            .iter()
            .map(|name| {
                let key = page_name_key(name);
                if key == old {
                    new.clone()
                } else {
                    key
                }
            })
            .collect::<BTreeSet<_>>()
    };
    let actual = |names: &[String]| {
        names
            .iter()
            .map(|name| page_name_key(name))
            .collect::<BTreeSet<_>>()
    };
    let refs = actual(&after.page_refs);
    let expected_refs = replace(&before.page_refs);
    let mut promoted_refs = expected_refs.clone();
    if replace(&before.tags).contains(&new) && tag_end(&new) != new.len() {
        promoted_refs.insert(new.clone());
    }
    if (refs != expected_refs && refs != promoted_refs)
        || actual(&after.tags) != replace(&before.tags)
        || after.block_refs != before.block_refs
    {
        return Err("reference cannot be rewritten without altering other targets");
    }
    Ok(())
}
