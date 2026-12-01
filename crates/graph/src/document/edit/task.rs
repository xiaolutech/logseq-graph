use super::error::EditError;
use super::locator::{block_path, block_shapes, facts_of, BlockLocator};
use super::render::indent_of;
use crate::document::facts::read_planning_value;
use crate::document::parser::{marker_content_start, trim_indent, Fence};
use crate::document::{BlockFacts, PageDocument, PageFacts};
use crate::domain::{JournalDate, PlanningKind, Priority, TaskEdit, TaskMarker};

impl PageDocument {
    /// Apply a task edit to one block, preserving the original source outside the edited tokens.
    ///
    /// Existing planning fields keep their labels and spacing. The toggle does not complete
    /// repeating tasks.
    pub fn edit_task_text(
        &self,
        locator: BlockLocator<'_>,
        edit: TaskEdit<'_>,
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
        let source = match edit {
            TaskEdit::SetMarker(value) => {
                let next = self.replace_task_marker(block, marker, value);
                marker = Some(value);
                next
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
                let after = if before == TaskMarker::Done {
                    if reopen_as == TaskMarker::Done {
                        return Err(EditError::InvalidTaskEdit);
                    }
                    reopen_as
                } else {
                    if planning.repeated() {
                        return Err(EditError::RepeatingTask);
                    }
                    TaskMarker::Done
                };
                marker = Some(after);
                self.replace_task_marker(block, Some(before), after)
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

    fn replace_task_marker(
        &self,
        block: &BlockFacts,
        current: Option<TaskMarker>,
        next: TaskMarker,
    ) -> String {
        let line = block.first_content_line();
        let raw = self.lines()[line].text();
        let start = content_column(block, line, raw);
        let value = next.as_str();
        let mut replacement = raw.to_owned();
        if let Some(current) = current {
            replacement.replace_range(start..start + current.as_str().len(), value);
        } else if Fence::open(trim_indent(&raw[start..])).is_some() {
            let marker_line = block.own_span().start();
            if line != marker_line {
                let marker = self.lines()[marker_line].text();
                return self.splice_line(marker_line, Some(&format!("{marker} {value} ")));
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
        self.splice_line(line, Some(&replacement))
    }

    fn replace_task_priority(
        &self,
        block: &BlockFacts,
        marker: TaskMarker,
        current: Option<Priority>,
        next: Option<Priority>,
    ) -> Result<String, EditError> {
        let marker_len = marker.as_str().len();
        let mut line = block.first_content_line();
        if current.is_some() {
            let tail = &block.text()[marker_len..];
            let leading_whitespace = &tail[..tail.len() - tail.trim_start().len()];
            line += leading_whitespace
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count();
        }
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

fn content_column(block: &BlockFacts, line: usize, raw: &str) -> usize {
    if line == block.own_span().start() {
        marker_content_start(raw).unwrap_or(0)
    } else {
        0
    }
}
