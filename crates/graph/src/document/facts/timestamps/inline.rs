use std::ops::Range;

use super::{delimited_stamp, planning, PlanningStamp};
use crate::document::facts::links::{closing_run, run_length};

#[derive(Clone, Copy)]
enum Kind {
    Scheduled,
    Deadline,
    Other,
}

struct Stamp<'a> {
    kind: Kind,
    value: Option<PlanningStamp<'a>>,
    start: usize,
}

#[derive(Default)]
pub(super) struct ParagraphTimestamps<'a> {
    pub(super) scheduled: Option<(PlanningStamp<'a>, usize, Range<usize>)>,
    pub(super) deadline: Option<(PlanningStamp<'a>, usize, Range<usize>)>,
}

/// Logseq only reads top-level timestamps, and only from a paragraph whose first
/// or second inline node is a timestamp. Adjacent plain tokens form one node.
pub(super) fn paragraph_timestamps(mut text: &str) -> Option<ParagraphTimestamps<'_>> {
    let length = text.len();
    let mut facts = ParagraphTimestamps::default();
    let mut qualifies = false;
    let mut nodes = 0;
    let mut plain = false;
    while !text.is_empty() {
        if let Some((stamp, rest)) = timestamp(text) {
            qualifies = true;
            let located = stamp.value.map(|value| {
                (
                    value,
                    length - text.len(),
                    length - text.len() + stamp.start..length - rest.len(),
                )
            });
            match stamp.kind {
                Kind::Scheduled => facts.scheduled = located,
                Kind::Deadline => facts.deadline = located,
                Kind::Other => {}
            }
            text = rest;
            plain = false;
        } else if let Some(end) = non_plain_len(text) {
            text = &text[end..];
            plain = false;
            nodes += 1;
        } else {
            text = &text[plain_len(text)..];
            nodes += usize::from(!plain);
            plain = true;
        }
        if !qualifies && nodes >= 2 {
            return None;
        }
    }
    qualifies.then_some(facts)
}

fn timestamp(text: &str) -> Option<(Stamp<'_>, &str)> {
    let (stamp, rest) = timestamp_atom(text)?;
    if let Some((_, tail)) = rest
        .strip_prefix("--")
        .and_then(|tail| timestamp_atom(tail.trim_start_matches([' ', '\t'])))
    {
        return Some((
            Stamp {
                kind: Kind::Other,
                value: None,
                start: 0,
            },
            tail,
        ));
    }
    Some((stamp, rest))
}

fn timestamp_atom(text: &str) -> Option<(Stamp<'_>, &str)> {
    let (kind, stamp) = if text.starts_with(['<', '[']) {
        (Kind::Other, text)
    } else {
        let (kind, tail) = [
            ("scheduled:", Kind::Scheduled),
            ("deadline:", Kind::Deadline),
            ("closed:", Kind::Other),
            ("clock:", Kind::Other),
        ]
        .into_iter()
        .find_map(|(label, kind)| {
            text.get(..label.len())
                .filter(|prefix| prefix.eq_ignore_ascii_case(label))
                .map(|_| (kind, &text[label.len()..]))
        })?;
        let stamp = tail.trim_start_matches([' ', '\t']);
        if stamp.len() == tail.len() {
            return None;
        }
        (kind, stamp)
    };
    let (body, rest) = delimited_stamp(stamp)?;
    if body.contains('\n') {
        return None;
    }
    let value = planning(body, false)?;
    let start = text.len() - stamp.len();
    Some((Stamp { kind, value, start }, rest))
}

fn non_plain_len(text: &str) -> Option<usize> {
    match text.as_bytes()[0] {
        b'\n' => Some(1),
        b' ' | b'\t' => {
            let indent = text.len() - text.trim_start_matches([' ', '\t']).len();
            (indent >= 2 && text[indent..].starts_with('\n')).then_some(indent + 1)
        }
        b'`' => {
            let line = text.split('\n').next()?;
            let run = run_length(line.as_bytes(), 0);
            closing_run(line.as_bytes(), run, run)
        }
        b'[' => paired(text, "[[", "]]").or_else(|| markdown_link_len(text)),
        b'!' => markdown_link_len(text.strip_prefix('!')?).map(|len| len + 1),
        b'(' => paired(text, "((", "))"),
        b'{' => paired(text, "{{", "}}"),
        b'<' => html_len(text).or_else(|| {
            let end = text.find('>')?;
            let target = &text[1..end];
            (target.contains("://") && !target.contains(char::is_whitespace)).then_some(end + 1)
        }),
        b'#' => tag_len(text),
        b'$' => enclosed(text, "$$").or_else(|| enclosed(text, "$")),
        b'*' | b'_' | b'~' | b'^' | b'=' => emphasis_len(text),
        _ => url_len(text),
    }
}

fn plain_len(text: &str) -> usize {
    const DELIMITERS: &[char] = &[
        '\\', '_', '^', '[', '*', '~', '`', '=', '$', '#', ' ', '\t', '\n', '\r', '\x0c',
    ];
    let first = text.chars().next().map_or(0, char::len_utf8);
    if let Some(tail) = text.strip_prefix('\\') {
        let letters = tail.bytes().take_while(u8::is_ascii_alphabetic).count();
        if letters > 0 {
            return 1 + letters;
        }
        return 1 + tail
            .chars()
            .next()
            .map_or(0, |c| if c == '\n' { 0 } else { c.len_utf8() });
    }
    text.find(DELIMITERS).unwrap_or(text.len()).max(first)
}

fn paired(text: &str, open: &str, close: &str) -> Option<usize> {
    let tail = text.strip_prefix(open)?;
    Some(open.len() + tail.find(close)? + close.len())
}

fn enclosed(text: &str, delimiter: &str) -> Option<usize> {
    let tail = text.strip_prefix(delimiter)?;
    let end = tail.find(delimiter)?;
    (!tail[..end].is_empty()
        && !tail[..end].starts_with(char::is_whitespace)
        && !tail[..end].ends_with(char::is_whitespace))
    .then_some(delimiter.len() * 2 + end)
}

fn emphasis_len(text: &str) -> Option<usize> {
    let delimiters: &[&str] = match text.as_bytes()[0] {
        b'*' => &["***", "**", "*"],
        b'_' => &["___", "__", "_"],
        b'~' => &["~~"],
        b'^' => &["^^"],
        b'=' => &["=="],
        _ => return None,
    };
    delimiters
        .iter()
        .find_map(|delimiter| enclosed(text, delimiter))
}

fn markdown_link_len(text: &str) -> Option<usize> {
    let tail = text.strip_prefix('[')?;
    let open = tail.find("](")? + 3;
    if text[..open].contains('\n') {
        return None;
    }
    let mut open_count = 1usize;
    for (offset, char) in text[open..].char_indices() {
        match char {
            '(' => open_count += 1,
            ')' => {
                open_count -= 1;
                if open_count == 0 {
                    return Some(open + offset + 1);
                }
            }
            '\n' => return None,
            _ => {}
        }
    }
    None
}

pub(super) fn html_len(text: &str) -> Option<usize> {
    if let Some(end) = paired(text, "<!--", "-->") {
        return Some(end);
    }
    let tail = text.strip_prefix('<')?;
    let name_len = tail.bytes().take_while(u8::is_ascii_alphanumeric).count();
    let name = tail.get(..name_len)?;
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    let attributes = &tail[name_len..];
    if !attributes.starts_with([' ', '\t', '/', '>']) {
        return None;
    }
    let head = tail.find('>')? + 2;
    if text[..head].ends_with("/>") {
        return Some(head);
    }
    let close = format!("</{name}>");
    let end = text[head..].find(&close)?;
    Some(head + end + close.len())
}

fn tag_len(text: &str) -> Option<usize> {
    let tail = text.strip_prefix('#')?;
    if tail.starts_with("[[") {
        return paired(tail, "[[", "]]").map(|len| len + 1);
    }
    let name_len = tail
        .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '/')))
        .unwrap_or(tail.len());
    (name_len > 0).then_some(name_len + 1)
}

fn url_len(text: &str) -> Option<usize> {
    ["https://", "http://"]
        .iter()
        .any(|scheme| text.starts_with(scheme))
        .then(|| text.find(char::is_whitespace).unwrap_or(text.len()))
}
