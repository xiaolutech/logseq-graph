mod clock;
mod repeat;

use std::collections::BTreeMap;

use super::error::EditError;
use super::locator::{block_path, block_shapes, facts_of, BlockLocator};
use super::render::indent_to_column;
use crate::document::facts::{read_planning_value, PlanningFields};
use crate::document::parser::{marker_content_start, trim_indent, Fence, UTF8_BOM};
use crate::document::{BlockFacts, PageDocument, PageFacts};
use crate::domain::{JournalDate, PlanningKind, Priority, TaskEdit, TaskMarker, TaskTime};

type ClockSettings = (TaskTime, bool, bool);

#[derive(Default)]
struct Changes {
    lines: BTreeMap<usize, String>,
    insertion: Option<(usize, Vec<String>)>,
}

impl Changes {
    fn replace(&mut self, line: usize, text: String) {
        self.lines.insert(line, text);
    }

    fn insert(&mut self, at: usize, lines: Vec<String>) {
        self.insertion = Some((at, lines));
    }

    fn render(self, document: &PageDocument) -> String {
        if let Some((&line, text)) = self
            .lines
            .first_key_value()
            .filter(|_| self.lines.len() == 1 && self.insertion.is_none())
        {
            return document.splice_line(line, Some(text));
        }
        let mut out = String::new();
        if document.has_bom() {
            out.push(UTF8_BOM);
        }
        let lines = document.lines();
        for at in 0..=lines.len() {
            if let Some((_, added)) = self.insertion.as_ref().filter(|(line, _)| *line == at) {
                let ending = document.line_ending(at).as_str();
                let unterminated =
                    at == lines.len() && lines.last().is_some_and(|line| !line.has_ending());
                if unterminated {
                    out.push_str(ending);
                }
                for (index, line) in added.iter().enumerate() {
                    out.push_str(line);
                    if !unterminated || index + 1 < added.len() {
                        out.push_str(ending);
                    }
                }
            }
            if let Some(line) = lines.get(at) {
                if let Some(text) = self.lines.get(&at) {
                    out.push_str(text);
                    if let Some(ending) = line.ending() {
                        out.push_str(ending.as_str());
                    }
                } else {
                    line.write_to(&mut out);
                }
            }
        }
        out
    }
}

impl PageDocument {
    /// Apply a task edit to one block, preserving the original source outside the edited tokens.
    ///
    /// Existing planning fields keep their labels and spacing. This clock-free form does not
    /// write a logbook and requires [`Self::edit_task_text_at`] for repeating completion.
    pub fn edit_task_text(
        &self,
        locator: BlockLocator<'_>,
        edit: TaskEdit<'_>,
    ) -> Result<String, EditError> {
        self.edit_task_text_with_clock(locator, edit, None)
    }

    /// Apply a task edit with a supplied local time and Logseq clock settings.
    pub fn edit_task_text_at(
        &self,
        locator: BlockLocator<'_>,
        edit: TaskEdit<'_>,
        now: TaskTime,
        track_time: bool,
        clock_seconds: bool,
    ) -> Result<String, EditError> {
        self.edit_task_text_with_clock(locator, edit, Some((now, track_time, clock_seconds)))
    }

    fn edit_task_text_with_clock(
        &self,
        locator: BlockLocator<'_>,
        edit: TaskEdit<'_>,
        clock: Option<ClockSettings>,
    ) -> Result<String, EditError> {
        // A repeater write is verified against the stamp it asked for: the day and time must be
        // what they were, and the repeater exactly what was requested.
        let mut repeater_edit: Option<(PlanningKind, Option<String>)> = None;
        let facts = PageFacts::extract(self);
        let span = Self::block_span(&facts, self, &locator)?;
        let block = facts_of(&facts, span);
        if block
            .properties()
            .iter()
            .any(|property| property.line() == block.first_content_line())
        {
            return Err(EditError::InvalidTaskEdit);
        }
        let path = block_path(self, span);
        let mut marker = block.task_marker();
        let mut priority = block.priority();
        let mut planning = block.timestamps();
        let replacement;
        let mut changes = Changes::default();
        let source = match edit {
            TaskEdit::SetMarker(value) => {
                let before = marker;
                let (line, text) = self.task_marker_line(block, value);
                changes.replace(line, text);
                if let Some(clock) = clock {
                    self.change_task_clock(block, before, value, false, clock, &mut changes);
                }
                marker = Some(value);
                changes.render(self)
            }
            TaskEdit::SetPriority(value) => {
                marker.ok_or(EditError::NotATask)?;
                let next = self.replace_task_priority(block, value)?;
                priority = value;
                next
            }
            TaskEdit::SetPlanning { kind, timestamp } => {
                marker.ok_or(EditError::NotATask)?;
                let value =
                    read_planning_value(timestamp).ok_or(EditError::InvalidPlanningTimestamp)?;
                match kind {
                    PlanningKind::Scheduled => planning.scheduled = Some(value),
                    PlanningKind::Deadline => planning.deadline = Some(value),
                }
                self.replace_task_planning(block, kind, timestamp)?
            }
            TaskEdit::SetPlanningDay { kind, day } => {
                marker.ok_or(EditError::NotATask)?;
                replacement = day.map(|day| self.planning_day_literal(block, kind, day));
                let parsed = replacement
                    .as_deref()
                    .map(|literal| {
                        read_planning_value(literal).ok_or(EditError::InvalidPlanningTimestamp)
                    })
                    .transpose()?;
                match kind {
                    PlanningKind::Scheduled => planning.scheduled = parsed,
                    PlanningKind::Deadline => planning.deadline = parsed,
                }
                if let Some(literal) = &replacement {
                    self.replace_task_planning(block, kind, literal)?
                } else {
                    self.clear_task_planning(block, kind)?
                }
            }
            TaskEdit::SetRepeater { kind, repeater } => {
                marker.ok_or(EditError::NotATask)?;
                let Some(source) = block.timestamp_source(kind) else {
                    // A repeater lives inside a stamp. Writing one here would have to invent the
                    // date, which is the caller's decision, not this edit's.
                    return Err(EditError::InvalidTaskEdit);
                };
                if repeater
                    .is_some_and(|spelling| crate::domain::Repetition::parse(spelling).is_none())
                {
                    return Err(EditError::InvalidPlanningTimestamp);
                }
                let raw = self.lines()[source.line].text();
                let line = replace_repeater(raw, &source.bytes, &source.fields, repeater)?;
                repeater_edit = Some((kind, repeater.map(str::to_owned)));
                match line {
                    Some(line) => changes.replace(source.line, line),
                    // Nothing written, nothing asked for: the file stays byte-identical.
                    None => return Ok(self.to_source()),
                }
                changes.render(self)
            }
            TaskEdit::ToggleDone { reopen_as } => {
                let before = marker.ok_or(EditError::NotATask)?;
                let repeated = before != TaskMarker::Done && planning.repeated();
                let after = if before == TaskMarker::Done {
                    if reopen_as == TaskMarker::Done {
                        return Err(EditError::InvalidTaskEdit);
                    }
                    reopen_as
                } else if repeated {
                    let (now, _, _) = clock.ok_or(EditError::TaskTimeRequired)?;
                    let mut advanced = Vec::new();
                    for (kind, stamp) in [
                        (PlanningKind::Scheduled, planning.scheduled),
                        (PlanningKind::Deadline, planning.deadline),
                    ] {
                        let Some(stamp) = stamp.filter(|stamp| stamp.repeater().is_some()) else {
                            continue;
                        };
                        let span = block
                            .timestamp_source(kind)
                            .ok_or(EditError::InvalidPlanningTimestamp)?;
                        let raw = &self.lines()[span.line].text()[span.bytes.clone()];
                        let (next, value) = repeat::advance(raw, &span.fields, stamp, now)
                            .ok_or(EditError::InvalidPlanningTimestamp)?;
                        advanced.push((kind, span, next, value));
                    }
                    advanced.sort_by_key(|(_, span, _, _)| std::cmp::Reverse(span.bytes.start));
                    for (kind, span, next, value) in advanced {
                        let raw = self.lines()[span.line].text();
                        let line = changes
                            .lines
                            .entry(span.line)
                            .or_insert_with(|| raw.to_owned());
                        line.replace_range(span.bytes.clone(), &next);
                        match kind {
                            PlanningKind::Scheduled => planning.scheduled = Some(value),
                            PlanningKind::Deadline => planning.deadline = Some(value),
                        }
                    }
                    match before {
                        TaskMarker::Doing => TaskMarker::Todo,
                        TaskMarker::Now => TaskMarker::Later,
                        _ => before,
                    }
                } else {
                    TaskMarker::Done
                };
                marker = Some(after);
                let token = block.task_marker_source(self).ok_or(EditError::NotATask)?;
                let raw = self.lines()[token.line].text();
                let edited = changes
                    .lines
                    .entry(token.line)
                    .or_insert_with(|| raw.to_owned());
                edited.replace_range(token.bytes, after.as_str());
                if let Some(clock) = clock {
                    self.change_task_clock(
                        block,
                        Some(before),
                        after,
                        repeated,
                        clock,
                        &mut changes,
                    );
                }
                changes.render(self)
            }
        };
        let after = Self::parse(&source);
        if block_shapes(&after) != block_shapes(self) {
            return Err(EditError::ContinuationChangesStructure);
        }
        let after_facts = PageFacts::extract(&after);
        let span = Self::block_span(&after_facts, &after, &BlockLocator::Path(&path))?;
        let block = facts_of(&after_facts, span);
        if block.task_marker() != marker || block.priority() != priority {
            return Err(EditError::InvalidTaskEdit);
        }
        // A repeater write is checked field by field: the day and time it kept must be what they
        // were, and the repeater must be exactly what was asked for.
        match &repeater_edit {
            Some((kind, spelling)) => {
                let after = match kind {
                    PlanningKind::Scheduled => block.timestamps().scheduled,
                    PlanningKind::Deadline => block.timestamps().deadline,
                };
                let before = match kind {
                    PlanningKind::Scheduled => planning.scheduled,
                    PlanningKind::Deadline => planning.deadline,
                };
                let same_stamp = match (before, after) {
                    (Some(before), Some(after)) => {
                        // The written token may keep a `/…` warning suffix the caller did not
                        // change, so the check compares the rhythm the caller asked for.
                        let written = after
                            .repeater()
                            .map(|written| written.split('/').next().unwrap_or(written));
                        before.day() == after.day()
                            && before.time() == after.time()
                            && written == spelling.as_deref()
                    }
                    (None, None) => spelling.is_none(),
                    _ => false,
                };
                if !same_stamp {
                    return Err(EditError::InvalidTaskEdit);
                }
            }
            None if block.timestamps() != planning => return Err(EditError::InvalidTaskEdit),
            None => {}
        }
        Ok(source)
    }

    fn planning_day_literal(
        &self,
        block: &BlockFacts,
        kind: PlanningKind,
        day: JournalDate,
    ) -> String {
        let Some(source) = block.timestamp_source(kind) else {
            return format!("<{day} {}>", weekday(day));
        };
        let mut literal = self.lines()[source.line].text()[source.bytes.clone()].to_owned();
        if literal[source.fields.date.clone()] != day.to_string() {
            replace_planning_day(&mut literal, &source.fields, day);
        }
        literal
    }

    fn clear_task_planning(
        &self,
        block: &BlockFacts,
        kind: PlanningKind,
    ) -> Result<String, EditError> {
        let Some(source) = block.timestamp_source(kind) else {
            return Ok(self.to_source());
        };
        let raw = self.lines()[source.line].text();
        let head = &raw[..source.label_start];
        let tail = &raw[source.bytes.end..];
        let (head, tail) = if head.trim().is_empty() {
            (head, tail.trim_start_matches([' ', '\t']))
        } else {
            (head.trim_end_matches([' ', '\t']), tail)
        };
        if !head.trim().is_empty() || !tail.trim().is_empty() {
            return Ok(self.splice_line(source.line, Some(&format!("{head}{tail}"))));
        }
        let mut edited = self.splice_line(source.line, None);
        if source.line + 1 == self.lines().len() && self.lines()[source.line].ending().is_none() {
            let ending = self.lines()[source.line - 1]
                .ending()
                .map_or(0, |ending| ending.as_str().len());
            edited.truncate(edited.len() - ending);
        }
        Ok(edited)
    }

    fn task_marker_line(&self, block: &BlockFacts, next: TaskMarker) -> (usize, String) {
        if let Some(token) = block.task_marker_source(self) {
            let mut replacement = self.lines()[token.line].text().to_owned();
            replacement.replace_range(token.bytes, next.as_str());
            return (token.line, replacement);
        }
        let line = block.first_content_line();
        let raw = self.lines()[line].text();
        let start = block.first_content_column(self);
        let value = next.as_str();
        let mut replacement = raw.to_owned();
        if Fence::open(trim_indent(&raw[start..])).is_some() {
            let marker_line = block.own_span().start();
            if line != marker_line {
                let marker = self.lines()[marker_line].text();
                return (marker_line, format!("{marker} {value} "));
            }
            let indent = &raw[..raw.len() - trim_indent(raw).len()];
            let continuation = " ".repeat(start - indent.len());
            let ending = self.lines()[line]
                .ending()
                .unwrap_or_else(|| self.line_ending(line));
            replacement = format!(
                "{}{value} {}{indent}{continuation}{}",
                &raw[..start],
                ending.as_str(),
                &raw[start..]
            );
        } else {
            replacement.insert_str(start, &format!("{value} "));
        }
        (line, replacement)
    }

    fn replace_task_priority(
        &self,
        block: &BlockFacts,
        next: Option<Priority>,
    ) -> Result<String, EditError> {
        if let Some(token) = block.priority_source(self) {
            let raw = self.lines()[token.line].text();
            let mut replacement = raw.to_owned();
            if let Some(next) = next {
                replacement.replace_range(token.bytes, &format!("[#{}]", next.as_str()));
            } else {
                let end = raw.len() - raw[token.bytes.end..].trim_start().len();
                replacement.replace_range(token.bytes.start..end, "");
            }
            return Ok(self.splice_line(token.line, Some(&replacement)));
        }
        let Some(next) = next else {
            return Ok(self.to_source());
        };
        let marker = block.task_marker_source(self).ok_or(EditError::NotATask)?;
        let raw = self.lines()[marker.line].text();
        let tail = &raw[marker.bytes.end..];
        let start = raw.len() - tail.trim_start().len();
        let before = if tail.is_empty() { " " } else { "" };
        let after = if start < raw.len() { " " } else { "" };
        let mut replacement = raw.to_owned();
        replacement.insert_str(start, &format!("{before}[#{}]{after}", next.as_str()));
        Ok(self.splice_line(marker.line, Some(&replacement)))
    }

    fn replace_task_planning(
        &self,
        block: &BlockFacts,
        kind: PlanningKind,
        value: &str,
    ) -> Result<String, EditError> {
        if let Some(source) = block.timestamp_source(kind) {
            let mut edited = self.lines()[source.line].text().to_owned();
            edited.replace_range(source.bytes.clone(), value);
            return Ok(self.splice_line(source.line, Some(&edited)));
        }
        let (label, other) = match kind {
            PlanningKind::Scheduled => ("SCHEDULED", PlanningKind::Deadline),
            PlanningKind::Deadline => ("DEADLINE", PlanningKind::Scheduled),
        };
        if let Some(source) = block.timestamp_source(other) {
            let mut edited = self.lines()[source.line].text().to_owned();
            edited.insert_str(source.bytes.end, &format!(" {label}: {value}"));
            return Ok(self.splice_line(source.line, Some(&edited)));
        }
        let raw = self.lines()[block.own_span().start()].text();
        let column = marker_content_start(raw).ok_or(EditError::InvalidTaskEdit)?;
        let indent = indent_to_column(raw, column);
        Ok(self.splice_in(
            block.first_content_line() + 1,
            &format!("{indent}{label}: {value}"),
        ))
    }
}

fn weekday(day: JournalDate) -> &'static str {
    ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][day.weekday()]
}

/// Rewrite one stamp's repeater, keeping its day, weekday, start time and time range.
///
/// `fields` addresses the stamp literal, not the line, so the edit happens on the literal slice and
/// the line is rebuilt around it. `Ok(None)` means the write changed nothing.
fn replace_repeater(
    raw: &str,
    stamp: &std::ops::Range<usize>,
    fields: &PlanningFields,
    repeater: Option<&str>,
) -> Result<Option<String>, EditError> {
    let mut literal = raw[stamp.clone()].to_owned();
    match (&fields.repetition, repeater) {
        // Replace the cadence and interval in place, keeping any `/…` warning suffix: the suffix
        // states its own unit and is not part of the rhythm being changed, so dropping it would
        // silently stop a task warning ahead of its due day.
        (Some(parsed), Some(spelling)) => {
            let written = &literal[parsed.bytes.clone()];
            let rhythm =
                parsed.bytes.start..parsed.bytes.start + written.find('/').unwrap_or(written.len());
            literal.replace_range(rhythm, spelling);
        }
        // Append after the last field, so a written time range keeps its spelling and the
        // repeater lands after it rather than between the two times.
        (None, Some(spelling)) => {
            let at = fields
                .repetition_offset()
                .ok_or(EditError::InvalidPlanningTimestamp)?;
            literal.insert_str(at, &format!(" {spelling}"));
        }
        // Remove the token together with the one separator in front of it.
        (Some(parsed), None) => {
            let mut from = parsed.bytes.start;
            if literal[..from].ends_with(' ') {
                from -= 1;
            }
            literal.replace_range(from..parsed.bytes.end, "");
        }
        (None, None) => return Ok(None),
    }
    Ok(Some(format!(
        "{}{literal}{}",
        &raw[..stamp.start],
        &raw[stamp.end..]
    )))
}

fn replace_planning_day(literal: &mut String, fields: &PlanningFields, day: JournalDate) {
    literal.replace_range(fields.weekday.clone(), weekday(day));
    literal.replace_range(fields.date.clone(), &day.to_string());
}
