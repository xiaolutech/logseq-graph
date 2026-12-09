use super::{QueryExecError, Sub};
use crate::document::normalized_property_key;
use crate::domain::{
    BlockId, BlockSelector, EphemeralId, JournalDate, PlanningTimestamp, Priority, QueryBlock,
    QueryOutcome, QueryPage, QueryResult, SortOrder, TaskMarker,
};
use crate::index::{decode_marker, decode_page_kind, IndexError};
use rusqlite::types::Value;
use rusqlite::{params_from_iter, Connection, Row};

/// A `(sort-by …)` as SQL: a join of each row's latest value under the key, and the ordering terms
/// that run before the default order.
///
/// Numbers first in numeric order, then text in folded order with the raw text breaking folded
/// ties, then rows without the key; `desc` reverses the two value groups and never moves the rows
/// without a value or the default order that breaks every remaining tie.
fn sort_terms(
    sort: Option<(&str, SortOrder)>,
    table: &str,
    owner: &str,
    row: &str,
) -> (String, String, Vec<Value>) {
    let Some((key, order)) = sort else {
        return (String::new(), String::new(), Vec::new());
    };
    let direction = match order {
        SortOrder::Ascending => "ASC",
        SortOrder::Descending => "DESC",
    };
    let join = format!(
        " LEFT JOIN (SELECT {owner} AS owner, value FROM {table} \
                      WHERE normalized_key = ? \
                        AND ordinal = (SELECT MAX(ordinal) FROM {table} AS later \
                                        WHERE later.normalized_key = {table}.normalized_key \
                                          AND later.{owner} = {table}.{owner})) AS sort_value \
            ON sort_value.owner = {row}"
    );
    let terms = format!(
        "sort_value.owner IS NULL, query_sort_number(sort_value.value) IS NULL, \
         query_sort_number(sort_value.value) {direction}, search_key(sort_value.value) {direction}, \
         sort_value.value {direction}, "
    );
    (join, terms, vec![Value::Text(normalized_property_key(key))])
}

pub(super) fn answer_blocks(
    conn: &Connection,
    plan: &Sub,
    sort: Option<(&str, SortOrder)>,
    limit: u32,
    after_revision: Option<u64>,
) -> Result<QueryResult, QueryExecError> {
    let (join, terms, mut bounds) = sort_terms(sort, "block_properties", "block_id", "blocks.id");
    let (from, revision_filter) = if after_revision.is_some() {
        (
            "pages CROSS JOIN blocks ON blocks.page_id = pages.id",
            "AND pages.revision > ?",
        )
    } else {
        ("blocks JOIN pages ON pages.id = blocks.page_id", "")
    };
    let sql = format!(
        "SELECT pages.name, blocks.preorder, blocks.depth, blocks.marker_kind, \
                blocks.heading_level, blocks.text, blocks.task_marker, blocks.priority, \
                blocks.durable_id, blocks.ephemeral_id, \
                scheduled.day, scheduled.minute_of_day, scheduled.repeater, \
                deadline.day, deadline.minute_of_day, deadline.repeater \
           FROM {from}{join} \
           LEFT JOIN block_timestamps AS scheduled ON scheduled.block_id = blocks.id \
                   AND scheduled.kind = 'scheduled' \
           LEFT JOIN block_timestamps AS deadline ON deadline.block_id = blocks.id \
                   AND deadline.kind = 'deadline' \
          WHERE blocks.id IN ({}) {revision_filter} \
          ORDER BY {terms}pages.name_key, blocks.preorder \
          LIMIT ?",
        plan.sql
    );
    bounds.extend(plan.params.iter().cloned());
    if let Some(revision) = after_revision {
        bounds.push(Value::Integer(revision as i64));
    }
    bounds.push(Value::Integer(i64::from(limit) + 1));

    let mut stmt = conn.prepare_cached(&sql)?;
    let mut rows = stmt.query(params_from_iter(bounds.iter()))?;
    let mut blocks = Vec::new();
    while let Some(row) = rows.next()? {
        let marker = decode_marker(&row.get::<_, String>(3)?, row.get(4)?)?;
        let task_marker = row
            .get::<_, Option<String>>(6)?
            .map(|stored| decode_task_marker(&stored))
            .transpose()?;
        let priority = row
            .get::<_, Option<String>>(7)?
            .map(|stored| decode_priority(&stored))
            .transpose()?;
        let selector = selector(row.get(8)?, row.get(9)?)?;
        blocks.push(QueryBlock {
            page: row.get(0)?,
            preorder: row.get(1)?,
            depth: row.get(2)?,
            marker,
            text: row.get(5)?,
            task_marker,
            priority,
            selector,
            scheduled: planning_timestamp(row, 10)?,
            deadline: planning_timestamp(row, 13)?,
        });
    }
    let truncated = blocks.len() > limit as usize;
    blocks.truncate(limit as usize);
    Ok(QueryResult {
        outcome: QueryOutcome::Blocks(blocks),
        truncated,
    })
}

fn planning_timestamp(row: &Row<'_>, column: usize) -> rusqlite::Result<Option<PlanningTimestamp>> {
    let Some(day) = row.get(column)? else {
        return Ok(None);
    };
    Ok(Some(PlanningTimestamp {
        day,
        minute_of_day: row.get(column + 1)?,
        repeater: row.get(column + 2)?,
    }))
}

pub(super) fn answer_pages(
    conn: &Connection,
    plan: &Sub,
    sort: Option<(&str, SortOrder)>,
    limit: u32,
) -> Result<QueryResult, QueryExecError> {
    let (join, terms, mut bounds) = sort_terms(sort, "page_properties", "page_id", "pages.id");
    let sql = format!(
        "SELECT pages.name, pages.kind, pages.journal_date FROM pages{join} \
          WHERE pages.id IN ({}) \
          ORDER BY {terms}pages.name_key LIMIT ?",
        plan.sql
    );
    bounds.extend(plan.params.iter().cloned());
    bounds.push(Value::Integer(i64::from(limit) + 1));

    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(bounds.iter()))?;
    let mut pages = Vec::new();
    while let Some(row) = rows.next()? {
        let kind: String = row.get(1)?;
        let day: Option<String> = row.get(2)?;
        pages.push(QueryPage {
            name: row.get(0)?,
            kind: decode_page_kind(&kind, "pages.kind")?,
            journal_date: match day.as_deref() {
                Some(stored) => Some(JournalDate::parse_stored(stored).ok_or_else(|| {
                    IndexError::CorruptRow {
                        column: "pages.journal_date",
                        value: stored.to_owned(),
                    }
                })?),
                None => None,
            },
        });
    }
    let truncated = pages.len() > limit as usize;
    pages.truncate(limit as usize);
    Ok(QueryResult {
        outcome: QueryOutcome::Pages(pages),
        truncated,
    })
}

fn decode_task_marker(stored: &str) -> Result<TaskMarker, IndexError> {
    TaskMarker::ALL
        .iter()
        .copied()
        .find(|marker| marker.as_str() == stored)
        .ok_or_else(|| IndexError::CorruptRow {
            column: "blocks.task_marker",
            value: stored.to_owned(),
        })
}

fn decode_priority(stored: &str) -> Result<Priority, IndexError> {
    Priority::ALL
        .iter()
        .copied()
        .find(|priority| priority.as_str() == stored)
        .ok_or_else(|| IndexError::CorruptRow {
            column: "blocks.priority",
            value: stored.to_owned(),
        })
}

/// The selector one block row carries, from the two identity columns it stores.
///
/// The table's CHECK makes exactly one of them non-NULL, so a row with both or with neither is
/// derived state this build cannot read back. Reporting it is what keeps a projection defect from
/// being handed to a caller as a block address that might name the wrong block.
pub(crate) fn selector(
    durable: Option<String>,
    ephemeral: Option<String>,
) -> Result<BlockSelector, IndexError> {
    match (durable, ephemeral) {
        (Some(stored), None) => Ok(BlockSelector::Durable(BlockId::parse(&stored).map_err(
            |_| IndexError::CorruptRow {
                column: "blocks.durable_id",
                value: stored.clone(),
            },
        )?)),
        (None, Some(stored)) => Ok(BlockSelector::Ephemeral(
            EphemeralId::parse(&stored).map_err(|_| IndexError::CorruptRow {
                column: "blocks.ephemeral_id",
                value: stored.clone(),
            })?,
        )),
        (durable, ephemeral) => Err(IndexError::CorruptRow {
            column: "blocks.identity",
            value: format!("durable_id={durable:?} ephemeral_id={ephemeral:?}"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_task_marker_and_priority_decodes_from_its_column() {
        for marker in TaskMarker::ALL {
            assert_eq!(
                decode_task_marker(marker.as_str()).expect("decode"),
                marker,
                "{marker:?} round-trips through the column"
            );
        }
        for priority in Priority::ALL {
            assert_eq!(
                decode_priority(priority.as_str()).expect("decode"),
                priority,
                "{priority:?} round-trips through the column"
            );
        }
        assert!(
            decode_task_marker("todo").is_err(),
            "a value the CHECK refuses"
        );
        assert!(decode_priority("D").is_err());
    }

    #[test]
    fn a_row_states_exactly_one_identity() {
        let durable = Some("01234567-89ab-cdef-0123-456789abcdef".to_owned());
        let ephemeral = Some("01234567-89ab-cdef-0123-456789abcdea".to_owned());
        assert!(matches!(
            selector(durable.clone(), None),
            Ok(BlockSelector::Durable(_))
        ));
        assert!(matches!(
            selector(None, ephemeral.clone()),
            Ok(BlockSelector::Ephemeral(_))
        ));
        assert!(selector(None, None).is_err(), "neither");
        assert!(selector(durable, ephemeral).is_err(), "both");
    }
}
