mod clock;
mod repeat;

use std::collections::BTreeMap;

use super::error::EditError;
use super::locator::{block_path, block_shapes, facts_of, BlockLocator};
use super::render::indent_of;
use crate::document::facts::read_planning_value;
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
        let mut advanced = Vec::new();
        let source = match edit {
            TaskEdit::SetMarker(value) => {
                let before = marker;
                let (line, text) = self.task_marker_line(block, marker, value);
                changes.replace(line, text);
                if let Some(clock) = clock {
                    self.change_task_clock(block, before, value, false, clock, &mut changes);
                }
                marker = Some(value);
                changes.render(self)
            }
            TaskEdit::SetPriority(value) => {
                let task = marker.ok_or(EditError::NotATask)?;
                let next = self.replace_task_priority(block, task, priority, value)?;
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
                replacement = day
                    .map(|day| self.planning_day_literal(block, kind, day))
                    .transpose()?;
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
                        let next = repeat::advance(raw, stamp, now)
                            .ok_or(EditError::InvalidPlanningTimestamp)?;
                        advanced.push((kind, span, next));
                    }
                    advanced.sort_by_key(|(_, span, _)| std::cmp::Reverse(span.bytes.start));
                    for (kind, span, next) in &advanced {
                        let raw = self.lines()[span.line].text();
                        let line = changes
                            .lines
                            .entry(span.line)
                            .or_insert_with(|| raw.to_owned());
                        line.replace_range(span.bytes.clone(), next);
                        let value = if next == &raw[span.bytes.clone()] {
                            match kind {
                                PlanningKind::Scheduled => planning.scheduled,
                                PlanningKind::Deadline => planning.deadline,
                            }
                        } else {
                            Some(
                                read_planning_value(next)
                                    .ok_or(EditError::InvalidPlanningTimestamp)?,
                            )
                        };
                        match kind {
                            PlanningKind::Scheduled => planning.scheduled = value,
                            PlanningKind::Deadline => planning.deadline = value,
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
                let line = block.first_content_line();
                let raw = self.lines()[line].text();
                let start = content_column(block, line, raw);
                let edited = changes.lines.entry(line).or_insert_with(|| raw.to_owned());
                replace_marker(edited, start, before, after);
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
        if block.task_marker() != marker
            || block.priority() != priority
            || block.timestamps() != planning
        {
            return Err(EditError::InvalidTaskEdit);
        }
        Ok(source)
    }

    fn planning_day_literal(
        &self,
        block: &BlockFacts,
        kind: PlanningKind,
        day: JournalDate,
    ) -> Result<String, EditError> {
        let weekday = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][day.weekday()];
        let Some(source) = block.timestamp_source(kind) else {
            return Ok(format!("<{day} {weekday}>"));
        };
        let literal = &self.lines()[source.line].text()[source.bytes.clone()];
        let (open, tokens) = literal.split_at(1);
        let inside = &tokens[..tokens.len() - 1];
        let mut parts = inside.split_ascii_whitespace();
        let old_day = parts.next().ok_or(EditError::InvalidPlanningTimestamp)?;
        let old_weekday = parts.next().ok_or(EditError::InvalidPlanningTimestamp)?;
        let after_day = inside
            .trim_start_matches(|ch: char| ch.is_ascii_whitespace())
            .strip_prefix(old_day)
            .ok_or(EditError::InvalidPlanningTimestamp)?;
        let after_weekday = after_day
            .trim_start_matches(|ch: char| ch.is_ascii_whitespace())
            .strip_prefix(old_weekday)
            .ok_or(EditError::InvalidPlanningTimestamp)?;
        let leading = inside.len() - after_day.len() - old_day.len();
        if old_day == day.to_string() {
            return Ok(literal.to_owned());
        }
        let gap = after_day.len() - after_weekday.len() - old_weekday.len();
        Ok(format!(
            "{open}{}{day}{}{weekday}{after_weekday}{}",
            &inside[..leading],
            &after_day[..gap],
            &literal[literal.len() - 1..],
        ))
    }

    fn clear_task_planning(
        &self,
        block: &BlockFacts,
        kind: PlanningKind,
    ) -> Result<String, EditError> {
        let Some(source) = block.timestamp_source(kind) else {
            return Ok(self.to_source());
        };
        let label = match kind {
            PlanningKind::Scheduled => "SCHEDULED:",
            PlanningKind::Deadline => "DEADLINE:",
        };
        let raw = self.lines()[source.line].text();
        let before = raw[..source.bytes.start].trim_end_matches([' ', '\t']);
        let start = before.len().saturating_sub(label.len());
        if !before
            .get(start..)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(label))
        {
            return Err(EditError::InvalidPlanningTimestamp);
        }
        let head = &before[..start];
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

    fn task_marker_line(
        &self,
        block: &BlockFacts,
        current: Option<TaskMarker>,
        next: TaskMarker,
    ) -> (usize, String) {
        let line = block.first_content_line();
        let raw = self.lines()[line].text();
        let start = content_column(block, line, raw);
        let value = next.as_str();
        let mut replacement = raw.to_owned();
        if let Some(current) = current {
            replace_marker(&mut replacement, start, current, next);
        } else if Fence::open(trim_indent(&raw[start..])).is_some() {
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
        marker: TaskMarker,
        current: Option<Priority>,
        next: Option<Priority>,
    ) -> Result<String, EditError> {
        let marker_len = marker.as_str().len();
        let line = current.map_or(block.first_content_line(), |_| priority_line(block, marker));
        let raw = self.lines()[line].text();
        let tail = if line == block.first_content_line() {
            &raw[content_column(block, line, raw) + marker_len..]
        } else {
            raw
        };
        let start = raw.len() - tail.trim_start().len();
        let mut replacement = raw.to_owned();
        match (current, next) {
            (Some(_), Some(next)) if raw.get(start..start + 4).is_some() => {
                replacement.replace_range(start..start + 4, &format!("[#{}]", next.as_str()));
            }
            (Some(_), None) if raw.get(start..start + 4).is_some() => {
                let end = raw.len() - raw[start + 4..].trim_start().len();
                replacement.replace_range(start..end, "");
            }
            (None, Some(next)) => {
                let before = if tail.is_empty() { " " } else { "" };
                let after = if start < raw.len() { " " } else { "" };
                replacement.insert_str(start, &format!("{before}[#{}]{after}", next.as_str()));
            }
            (None, None) => {}
            _ => return Err(EditError::InvalidTaskEdit),
        }
        Ok(self.splice_line(line, Some(&replacement)))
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
        let indent = indent_of(&self.indent_unit(), column);
        Ok(self.splice_in(
            block.first_content_line() + 1,
            &format!("{indent}{label}: {value}"),
        ))
    }
}

fn replace_marker(line: &mut String, start: usize, before: TaskMarker, after: TaskMarker) {
    line.replace_range(start..start + before.as_str().len(), after.as_str());
}

fn content_column(block: &BlockFacts, line: usize, raw: &str) -> usize {
    if line == block.own_span().start() {
        marker_content_start(raw).unwrap_or(0)
    } else {
        0
    }
}

fn priority_line(block: &BlockFacts, marker: TaskMarker) -> usize {
    let tail = &block.text()[marker.as_str().len()..];
    let leading_whitespace = &tail[..tail.len() - tail.trim_start().len()];
    block.first_content_line()
        + leading_whitespace
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count()
}
