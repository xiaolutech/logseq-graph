use rusqlite::types::Value;
use rusqlite::{params_from_iter, Connection};

use super::page::decode_journal_date;
use super::property_match::owners_matching_sql;
use crate::document::normalized_property_key;
use crate::domain::{
    DateBound, DateSelection, PageFilter, PageFilterResult, PageKind, PagePropertyDateFilter,
    PageSummary,
};
use crate::index::{decode_page_kind, IndexError};

/// Filter pages in deterministic `name_key` order with `limit + 1` truncation.
pub(in crate::index) fn filter_pages(
    conn: &Connection,
    filter: &PageFilter,
) -> Result<PageFilterResult, IndexError> {
    let limit = usize::try_from(filter.limit()).unwrap_or(usize::MAX);
    let fetch_limit = i64::from(filter.limit()) + 1;

    // Derived no-file pages are always regular pages with zero preamble properties.
    let requires_file = filter.has_file() == Some(true)
        || filter.kind() == Some(PageKind::Journal)
        || !filter.with_properties().is_empty()
        || !filter.date_filters().is_empty()
        || filter
            .property_value_filters()
            .iter()
            .any(|value_filter| !value_filter.is_negated());
    if filter.has_file() == Some(false) && requires_file {
        return Ok(PageFilterResult::new(Vec::new(), false));
    }

    let (sql, params) = build_filter_sql(filter, requires_file, fetch_limit);
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(params))?;
    let mut pages = Vec::new();
    while let Some(row) = rows.next()? {
        let journal_date: Option<String> = row.get(2)?;
        pages.push(PageSummary::new(
            row.get(0)?,
            decode_page_kind(&row.get::<_, String>(1)?, "pages.kind")?,
            decode_journal_date(journal_date, "pages.journal_date")?,
            row.get(3)?,
            row.get(5)?,
            row.get(4)?,
        ));
    }
    let truncated = pages.len() > limit;
    pages.truncate(limit);
    Ok(PageFilterResult::new(pages, truncated))
}

fn build_filter_sql(
    filter: &PageFilter,
    requires_file: bool,
    fetch_limit: i64,
) -> (String, Vec<Value>) {
    let mut sql = String::new();
    let mut params = Vec::new();

    if filter.has_file() == Some(false) {
        sql.push_str(
            "SELECT MIN(claim.name), 'page', NULL, 0, 0, NULL \
               FROM page_claims AS claim \
              WHERE NOT EXISTS (SELECT 1 FROM pages WHERE pages.name_key = claim.name_key) \
              GROUP BY claim.name_key \
              ORDER BY claim.name_key \
              LIMIT ?",
        );
        params.push(Value::Integer(fetch_limit));
        return (sql, params);
    }

    if requires_file {
        sql.push_str(
            "SELECT p.name, p.kind, p.journal_date, p.block_count, 1, p.revision \
               FROM pages AS p \
              WHERE 1 = 1",
        );
    } else {
        sql.push_str(
            "SELECT p.name, p.kind, p.journal_date, p.block_count, \
                    p.relative_path IS NOT NULL, \
                    CASE WHEN p.relative_path IS NOT NULL THEN p.revision END \
               FROM page_entities AS p \
              WHERE 1 = 1",
        );
    }

    if let Some(kind) = filter.kind() {
        sql.push_str(" AND p.kind = ?");
        params.push(Value::Text(kind.as_str().to_owned()));
    }

    for key in filter.with_properties() {
        sql.push_str(
            " AND EXISTS ( \
                SELECT 1 FROM page_properties AS pp \
                 WHERE pp.page_id = p.id AND pp.normalized_key = ? \
              )",
        );
        params.push(Value::Text(normalized_property_key(key.trim())));
    }

    for key in filter.without_properties() {
        if requires_file {
            sql.push_str(
                " AND NOT EXISTS ( \
                    SELECT 1 FROM page_properties AS pp \
                     WHERE pp.page_id = p.id AND pp.normalized_key = ? \
                  )",
            );
        } else {
            sql.push_str(
                " AND (p.id IS NULL OR NOT EXISTS ( \
                    SELECT 1 FROM page_properties AS pp \
                     WHERE pp.page_id = p.id AND pp.normalized_key = ? \
                  ))",
            );
        }
        params.push(Value::Text(normalized_property_key(key.trim())));
    }

    for date_filter in filter.date_filters() {
        push_date_filter_sql(&mut sql, &mut params, date_filter);
    }

    for value_filter in filter.property_value_filters() {
        let (condition, value_params) = owners_matching_sql(
            "page_properties",
            "page_property_refs",
            "page_id",
            value_filter.key(),
            Some(value_filter.value()),
        );
        if value_filter.is_negated() {
            sql.push_str(" AND (p.id IS NULL OR p.id NOT IN (");
        } else {
            sql.push_str(" AND p.id IN (");
        }
        sql.push_str(&condition);
        sql.push(')');
        if value_filter.is_negated() {
            sql.push(')');
        }
        params.extend(value_params);
    }

    sql.push_str(" ORDER BY p.name_key LIMIT ?");
    params.push(Value::Integer(fetch_limit));
    (sql, params)
}

fn push_date_filter_sql(
    sql: &mut String,
    params: &mut Vec<Value>,
    date_filter: &PagePropertyDateFilter,
) {
    sql.push_str(
        " AND EXISTS ( \
            SELECT 1 \
              FROM page_properties AS pp \
              JOIN page_property_refs AS r \
                ON r.page_id = pp.page_id AND r.ordinal = pp.ordinal \
              LEFT JOIN pages AS t \
                ON t.name_key = r.target_key AND t.kind = 'journal' \
             WHERE pp.page_id = p.id \
               AND pp.normalized_key = ? \
               AND pp.kind = 'refs' \
               AND COALESCE(t.journal_date, r.journal_date) IS NOT NULL",
    );
    params.push(Value::Text(normalized_property_key(
        date_filter.key().trim(),
    )));

    match date_filter.selection() {
        DateSelection::Any => {
            if let Some(min) = date_filter.min() {
                push_bound_sql(
                    sql,
                    params,
                    " AND COALESCE(t.journal_date, r.journal_date)",
                    min,
                    true,
                );
            }
            if let Some(max) = date_filter.max() {
                push_bound_sql(
                    sql,
                    params,
                    " AND COALESCE(t.journal_date, r.journal_date)",
                    max,
                    false,
                );
            }
        }
        DateSelection::Earliest | DateSelection::Latest => {
            let agg = match date_filter.selection() {
                DateSelection::Earliest => "MIN(COALESCE(t.journal_date, r.journal_date))",
                DateSelection::Latest => "MAX(COALESCE(t.journal_date, r.journal_date))",
                DateSelection::Any => return,
            };
            sql.push_str(" GROUP BY pp.page_id HAVING ");
            let mut has_clause = false;
            if let Some(min) = date_filter.min() {
                push_bound_sql(sql, params, agg, min, true);
                has_clause = true;
            }
            if let Some(max) = date_filter.max() {
                if has_clause {
                    sql.push_str(" AND ");
                }
                push_bound_sql(sql, params, agg, max, false);
            }
        }
    }
    sql.push(')');
}

fn push_bound_sql(
    sql: &mut String,
    params: &mut Vec<Value>,
    expr: &str,
    bound: DateBound,
    is_min: bool,
) {
    let op = match (is_min, bound.is_inclusive()) {
        (true, true) => ">=",
        (true, false) => ">",
        (false, true) => "<=",
        (false, false) => "<",
    };
    sql.push_str(expr);
    sql.push(' ');
    sql.push_str(op);
    sql.push_str(" ?");
    params.push(Value::Text(bound.date().to_string()));
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::document::{PageDocument, PropertyRules};
    use crate::domain::{
        DateBound, DateSelection, JournalDate, PageFilter, PageKind, PagePropertyDateFilter,
    };
    use crate::index::test_support::project;
    use crate::index::{FileBaseline, Index, PreparedPage};
    use crate::source::{content_fingerprint, FileMetadata};

    fn day(year: i64, month: u32, day: u32) -> JournalDate {
        JournalDate::new(year, month, day).expect("valid day")
    }

    fn project_with_iso_titles(
        index: &mut Index,
        path: &str,
        name: &str,
        journal_date: Option<JournalDate>,
        source: &str,
    ) {
        let doc = PageDocument::parse(source);
        let page = PreparedPage::project_with_journal_titles(
            &doc,
            &PropertyRules::default(),
            JournalDate::parse_stored,
        )
        .expect("project");
        index
            .replace_prepared_page(
                Path::new(path),
                name,
                journal_date,
                &page,
                FileBaseline::new(
                    FileMetadata::from_stored(source.len() as u64, None),
                    content_fingerprint(source),
                ),
            )
            .expect("replace page");
    }

    #[test]
    fn filters_kind_has_file_and_property_presence_in_name_key_order() {
        let mut index = Index::open_in_memory().expect("index");
        project_with_iso_titles(
            &mut index,
            "pages/Beta.md",
            "Beta",
            None,
            "verified:: [[2026-01-10]]\n\n- links [[Ghost]]\n",
        );
        project_with_iso_titles(
            &mut index,
            "pages/alpha.md",
            "alpha",
            None,
            "status:: draft\n\n- hello\n",
        );
        project_with_iso_titles(
            &mut index,
            "journals/2026_01_10.md",
            "2026-01-10",
            Some(day(2026, 1, 10)),
            "- daily note\n",
        );

        let all = index.filter_pages(&PageFilter::new(10)).expect("all pages");
        let names: Vec<_> = all.pages().iter().map(|p| p.name()).collect();
        assert_eq!(
            names,
            vec!["2026-01-10", "alpha", "Beta", "Ghost", "status", "verified"]
        );
        assert!(!all.truncated());

        let derived_only = index
            .filter_pages(&PageFilter::new(10).with_has_file(false))
            .expect("derived only");
        assert_eq!(
            derived_only
                .pages()
                .iter()
                .map(|p| p.name())
                .collect::<Vec<_>>(),
            vec!["Ghost", "status", "verified"]
        );

        let regular_missing_verified = index
            .filter_pages(
                &PageFilter::new(10)
                    .with_kind(PageKind::Page)
                    .with_has_file(true)
                    .without_property("Verified"),
            )
            .expect("regular missing verified");
        assert_eq!(
            regular_missing_verified
                .pages()
                .iter()
                .map(|p| p.name())
                .collect::<Vec<_>>(),
            vec!["alpha"]
        );

        let truncated = index.filter_pages(&PageFilter::new(2)).expect("truncated");
        assert_eq!(
            truncated
                .pages()
                .iter()
                .map(|p| p.name())
                .collect::<Vec<_>>(),
            vec!["2026-01-10", "alpha"]
        );
        assert!(truncated.truncated());
    }

    #[test]
    fn date_selection_handles_any_earliest_latest_repeated_lines_and_bounds() {
        let mut index = Index::open_in_memory().expect("index");
        // Repeated property lines: later line has an OLDER date; Latest must pick 2026-05-01.
        project_with_iso_titles(
            &mut index,
            "pages/Multi.md",
            "Multi",
            None,
            "verified:: [[Not A Date]], [[2026-05-01]]\nverified:: [[2026-01-15]]\n\n- body\n",
        );
        // Only plain text / unresolved ref: must NOT match date filter, and NOT match without_property.
        project_with_iso_titles(
            &mut index,
            "pages/Unresolved.md",
            "Unresolved",
            None,
            "verified:: [[Not A Date]]\n\n- body\n",
        );
        project(&mut index, "PlainText", "verified:: 2026-05-01\n\n- body\n").expect("project");

        let latest_before_march = index
            .filter_pages(
                &PageFilter::new(10).with_date_filter(PagePropertyDateFilter::new(
                    "verified",
                    DateSelection::Latest,
                    None,
                    Some(DateBound::inclusive(day(2026, 3, 1))),
                )),
            )
            .expect("latest <= 2026-03-01");
        assert!(latest_before_march.pages().is_empty());

        let earliest_before_march = index
            .filter_pages(
                &PageFilter::new(10).with_date_filter(PagePropertyDateFilter::new(
                    "verified",
                    DateSelection::Earliest,
                    None,
                    Some(DateBound::inclusive(day(2026, 3, 1))),
                )),
            )
            .expect("earliest <= 2026-03-01");
        assert_eq!(
            earliest_before_march
                .pages()
                .iter()
                .map(|p| p.name())
                .collect::<Vec<_>>(),
            vec!["Multi"]
        );

        let any_exclusive = index
            .filter_pages(
                &PageFilter::new(10).with_date_filter(PagePropertyDateFilter::new(
                    "verified",
                    DateSelection::Any,
                    Some(DateBound::exclusive(day(2026, 1, 15))),
                    Some(DateBound::exclusive(day(2026, 5, 1))),
                )),
            )
            .expect("exclusive bounds");
        assert!(any_exclusive.pages().is_empty());

        let any_inclusive = index
            .filter_pages(
                &PageFilter::new(10).with_date_filter(PagePropertyDateFilter::new(
                    "verified",
                    DateSelection::Any,
                    Some(DateBound::inclusive(day(2026, 5, 1))),
                    Some(DateBound::inclusive(day(2026, 5, 1))),
                )),
            )
            .expect("inclusive bounds");
        assert_eq!(
            any_inclusive
                .pages()
                .iter()
                .map(|p| p.name())
                .collect::<Vec<_>>(),
            vec!["Multi"]
        );
    }

    #[test]
    fn indexed_journal_page_resolves_even_without_projected_ref_date() {
        let mut index = Index::open_in_memory().expect("index");
        // Custom journal title indexed as a journal page, while the referencing page was projected
        // without a title resolver: COALESCE(t.journal_date, r.journal_date) still resolves it.
        project_with_iso_titles(
            &mut index,
            "journals/2026_04_02.md",
            "Apr 2nd, 2026",
            Some(day(2026, 4, 2)),
            "- daily\n",
        );
        project(
            &mut index,
            "CustomRef",
            "verified:: [[Apr 2nd, 2026]]\n\n- body\n",
        )
        .expect("project");

        let found = index
            .filter_pages(
                &PageFilter::new(10).with_date_filter(PagePropertyDateFilter::new(
                    "verified",
                    DateSelection::Latest,
                    Some(DateBound::inclusive(day(2026, 4, 1))),
                    Some(DateBound::inclusive(day(2026, 4, 30))),
                )),
            )
            .expect("filter");
        assert_eq!(
            found.pages().iter().map(|p| p.name()).collect::<Vec<_>>(),
            vec!["CustomRef"]
        );
    }

    #[test]
    fn padded_property_keys_match_after_trimming() {
        let mut index = Index::open_in_memory().expect("index");
        project_with_iso_titles(
            &mut index,
            "pages/Keep.md",
            "Keep",
            None,
            "status:: active\nverified:: [[2026-01-10]]\n\n- body\n",
        );
        project_with_iso_titles(
            &mut index,
            "pages/Drop.md",
            "Drop",
            None,
            "status:: active\narchived:: true\nverified:: [[2026-01-10]]\n\n- body\n",
        );

        let filter = PageFilter::new(10)
            .with_property(" status ")
            .without_property(" archived ")
            .with_date_filter(PagePropertyDateFilter::new(
                " verified ",
                DateSelection::Latest,
                Some(DateBound::inclusive(day(2026, 1, 1))),
                Some(DateBound::inclusive(day(2026, 1, 31))),
            ));
        assert_eq!(filter.validate(), Ok(()));

        let found = index.filter_pages(&filter).expect("filter");
        assert_eq!(
            found.pages().iter().map(|p| p.name()).collect::<Vec<_>>(),
            vec!["Keep"]
        );
    }

    #[test]
    fn property_value_filters_use_the_latest_line_and_compose_with_date_filters() {
        let mut index = Index::open_in_memory().expect("index");
        let old_verified = "verified:: [[2026-01-10]]\n\n- old\n";
        project_with_iso_titles(
            &mut index,
            "pages/AvOld.md",
            "AvOld",
            None,
            &format!("type:: [[AV]]\n{old_verified}"),
        );
        project_with_iso_titles(
            &mut index,
            "pages/NoteOld.md",
            "NoteOld",
            None,
            &format!("type:: [[Note]]\n{old_verified}"),
        );
        project_with_iso_titles(
            &mut index,
            "pages/MissingTypeOld.md",
            "MissingTypeOld",
            None,
            old_verified,
        );
        project_with_iso_titles(
            &mut index,
            "pages/LatestNote.md",
            "LatestNote",
            None,
            &format!("type:: [[AV]]\ntype:: [[Note]]\n{old_verified}"),
        );
        project_with_iso_titles(
            &mut index,
            "pages/LatestAv.md",
            "LatestAv",
            None,
            &format!("type:: [[Note]]\ntype:: [[AV]]\n{old_verified}"),
        );
        project_with_iso_titles(
            &mut index,
            "pages/ScalarOld.md",
            "ScalarOld",
            None,
            &format!("type:: av\n{old_verified}"),
        );

        let av_pages = index
            .filter_pages(&PageFilter::new(10).with_property_value("type", "[[AV]]"))
            .expect("positive property value");
        assert_eq!(
            av_pages
                .pages()
                .iter()
                .map(|p| p.name())
                .collect::<Vec<_>>(),
            vec!["AvOld", "LatestAv", "ScalarOld"]
        );

        let not_av_old = index
            .filter_pages(
                &PageFilter::new(10)
                    .with_kind(PageKind::Page)
                    .with_has_file(true)
                    .without_property_value("type", "[[AV]]")
                    .with_date_filter(PagePropertyDateFilter::new(
                        "verified",
                        DateSelection::Latest,
                        None,
                        Some(DateBound::inclusive(day(2026, 1, 31))),
                    )),
            )
            .expect("negated value and date");
        assert_eq!(
            not_av_old
                .pages()
                .iter()
                .map(|p| p.name())
                .collect::<Vec<_>>(),
            vec!["LatestNote", "MissingTypeOld", "NoteOld"]
        );
    }
}
