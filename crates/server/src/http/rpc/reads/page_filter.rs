use logseq_graph::domain::{
    DateBound, DateOperand, DateSelection, JournalDate, PageFilter, PageKind,
    PagePropertyDateFilter,
};
use logseq_graph::engine::Freshness;
use serde::Serialize;
use serde_json::{json, Map, Value};

use super::super::answer::{answered, page_id};
use super::super::call::Call;
use super::super::error::{page_filter_error, params_error, RequestError};
use super::super::state::Served;

/// Default page-filter result limit when the request omits `limit`.
const DEFAULT_PAGE_FILTER_LIMIT: u32 = 100;

/// Maximum page-filter result limit accepted over RPC.
pub(in crate::http::rpc) const MAX_PAGE_FILTER_LIMIT: u32 = 1000;

/// Parsed `logseq.Graph.filterPages` request.
pub(in crate::http::rpc) struct PageFilterRequest {
    pub(in crate::http::rpc) filter: PageFilter,
    pub(in crate::http::rpc) freshness: Freshness,
}

#[derive(Serialize)]
struct FilterPageEntry {
    name: String,
    id: u64,
    kind: &'static str,
    journal_date: Option<String>,
    block_count: u32,
    has_file: bool,
    revision: Option<u64>,
}

#[derive(Serialize)]
struct FilterPagesResult {
    limit: u32,
    truncated: bool,
    pages: Vec<FilterPageEntry>,
}

pub(in crate::http::rpc) fn parse_request(
    args: Vec<Value>,
) -> Result<PageFilterRequest, RequestError> {
    if args.len() > 1 {
        return Err(params_error(
            "invalid-params",
            format!(
                "logseq.Graph.filterPages takes at most 1 filter object argument, not {}",
                args.len()
            ),
            json!({"expected": "0 or 1 filter object", "actual": args.len()}),
        ));
    }

    let empty = Map::new();
    let fields = match args.first() {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(map)) => map,
        Some(_) => {
            return Err(params_error(
                "invalid-params",
                "logseq.Graph.filterPages argument 0 must be a filter object",
                json!({"index": 0, "expected": "an object"}),
            ));
        }
    };

    const ALLOWED: &[&str] = &[
        "kind",
        "hasFile",
        "withProperties",
        "withoutProperties",
        "dateFilters",
        "propertyFilters",
        "today",
        "limit",
        "freshness",
    ];
    for key in fields.keys() {
        if !ALLOWED.contains(&key.as_str()) {
            return Err(params_error(
                "invalid-params",
                format!("logseq.Graph.filterPages does not take a {key:?} option"),
                json!({"parameter": key, "allowed": ALLOWED}),
            ));
        }
    }

    let freshness = parse_freshness(fields.get("freshness"))?;
    let limit = parse_limit(fields.get("limit"))?;
    let today = parse_today(fields.get("today"))?;

    let mut filter = PageFilter::new(limit);

    if let Some(value) = fields.get("kind") {
        let raw = value.as_str().ok_or_else(|| {
            params_error(
                "invalid-params",
                "kind must be \"page\" or \"journal\"",
                json!({"parameter": "kind", "expected": ["page", "journal"]}),
            )
        })?;
        let kind = match raw {
            "page" => PageKind::Page,
            "journal" => PageKind::Journal,
            other => {
                return Err(params_error(
                    "invalid-params",
                    format!("kind {other:?} is not \"page\" or \"journal\""),
                    json!({"parameter": "kind", "value": other, "allowed": ["page", "journal"]}),
                ));
            }
        };
        filter = filter.with_kind(kind);
    }

    if let Some(value) = fields.get("hasFile") {
        let has_file = value.as_bool().ok_or_else(|| {
            params_error(
                "invalid-params",
                "hasFile must be a boolean",
                json!({"parameter": "hasFile", "expected": "boolean"}),
            )
        })?;
        filter = filter.with_has_file(has_file);
    }

    if let Some(value) = fields.get("withProperties") {
        for key in parse_string_list(value, "withProperties")? {
            filter = filter.with_property(key);
        }
    }

    if let Some(value) = fields.get("withoutProperties") {
        for key in parse_string_list(value, "withoutProperties")? {
            filter = filter.without_property(key);
        }
    }

    if let Some(value) = fields.get("dateFilters") {
        let items = value.as_array().ok_or_else(|| {
            params_error(
                "invalid-params",
                "dateFilters must be an array of date filter objects",
                json!({"parameter": "dateFilters", "expected": "array"}),
            )
        })?;
        for (index, item) in items.iter().enumerate() {
            filter = filter.with_date_filter(parse_date_filter(item, index, today)?);
        }
    }

    if let Some(value) = fields.get("propertyFilters") {
        let items = value.as_array().ok_or_else(|| {
            params_error(
                "invalid-params",
                "propertyFilters must be an array of property filter objects",
                json!({"parameter": "propertyFilters", "expected": "array"}),
            )
        })?;
        for (index, item) in items.iter().enumerate() {
            filter = apply_property_filter(filter, item, index)?;
        }
    }

    filter.validate().map_err(|error| {
        params_error(
            "invalid-page-filter",
            format!("invalid page filter: {error}"),
            json!({"reason": error.to_string()}),
        )
    })?;

    Ok(PageFilterRequest { filter, freshness })
}

fn apply_property_filter(
    filter: PageFilter,
    value: &Value,
    index: usize,
) -> Result<PageFilter, RequestError> {
    let fields = value.as_object().ok_or_else(|| {
        params_error(
            "invalid-params",
            format!("propertyFilters[{index}] must be an object"),
            json!({"parameter": "propertyFilters", "index": index, "expected": "object"}),
        )
    })?;
    const ALLOWED: &[&str] = &["property", "value", "negated"];
    for key in fields.keys() {
        if !ALLOWED.contains(&key.as_str()) {
            return Err(params_error(
                "invalid-params",
                format!("propertyFilters[{index}] does not take a {key:?} field"),
                json!({
                    "parameter": "propertyFilters",
                    "index": index,
                    "field": key,
                    "allowed": ALLOWED,
                }),
            ));
        }
    }

    let property = fields
        .get("property")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            params_error(
                "invalid-params",
                format!("propertyFilters[{index}].property must be a string"),
                json!({"parameter": "propertyFilters", "index": index, "field": "property"}),
            )
        })?;
    let wanted = fields.get("value").and_then(Value::as_str).ok_or_else(|| {
        params_error(
            "invalid-params",
            format!("propertyFilters[{index}].value must be a string"),
            json!({"parameter": "propertyFilters", "index": index, "field": "value"}),
        )
    })?;
    let negated = match fields.get("negated") {
        None => false,
        Some(value) => value.as_bool().ok_or_else(|| {
            params_error(
                "invalid-params",
                format!("propertyFilters[{index}].negated must be a boolean"),
                json!({
                    "parameter": "propertyFilters",
                    "index": index,
                    "field": "negated",
                    "expected": "boolean",
                }),
            )
        })?,
    };

    Ok(if negated {
        filter.without_property_value(property, wanted)
    } else {
        filter.with_property_value(property, wanted)
    })
}

pub(in crate::http::rpc) fn filter_pages(
    served: &Served,
    call: &Call,
) -> Result<Value, RequestError> {
    let filter = call.page_filter.as_ref().ok_or_else(|| {
        RequestError::Internal(
            "logseq.Graph.filterPages reached the dispatcher without a parsed filter".to_owned(),
        )
    })?;
    let freshness = call.options.freshness;
    let (result, meta) = served.read(|graph| {
        let read = graph
            .reads(freshness)
            .filter_pages(filter)
            .map_err(page_filter_error)?;
        let meta = read.meta().clone();
        Ok((read.into_value(), meta))
    })?;
    let pages = result
        .pages()
        .iter()
        .map(|page| FilterPageEntry {
            name: page.name().to_owned(),
            id: page_id(page.name()),
            kind: page.kind().as_str(),
            journal_date: page.journal_date().map(|day| day.to_string()),
            block_count: page.block_count(),
            has_file: page.has_file(),
            revision: page.revision(),
        })
        .collect();
    Ok(answered((
        FilterPagesResult {
            limit: filter.limit(),
            truncated: result.truncated(),
            pages,
        },
        meta,
    )))
}

fn parse_freshness(value: Option<&Value>) -> Result<Freshness, RequestError> {
    match value {
        None => Ok(Freshness::LastScan),
        Some(Value::String(raw)) => match raw.as_str() {
            "last" => Ok(Freshness::LastScan),
            "check" => Ok(Freshness::CheckNow),
            "verify" => Ok(Freshness::VerifyContent),
            other => Err(params_error(
                "invalid-freshness",
                format!("freshness {other:?} is not one of last, check, verify"),
                json!({
                    "parameter": "freshness",
                    "value": other,
                    "allowed": ["last", "check", "verify"],
                }),
            )),
        },
        Some(_) => Err(params_error(
            "invalid-freshness",
            "freshness must be a string: last, check, verify",
            json!({"parameter": "freshness", "expected": "a string"}),
        )),
    }
}

fn parse_limit(value: Option<&Value>) -> Result<u32, RequestError> {
    let Some(value) = value else {
        return Ok(DEFAULT_PAGE_FILTER_LIMIT);
    };
    let raw = value.as_u64().ok_or_else(|| {
        params_error(
            "invalid-params",
            format!("limit must be an integer between 0 and {MAX_PAGE_FILTER_LIMIT}"),
            json!({"parameter": "limit", "max": MAX_PAGE_FILTER_LIMIT}),
        )
    })?;
    let limit = u32::try_from(raw)
        .ok()
        .filter(|&n| n <= MAX_PAGE_FILTER_LIMIT)
        .ok_or_else(|| {
            params_error(
                "invalid-params",
                format!("limit {raw} exceeds maximum {MAX_PAGE_FILTER_LIMIT}"),
                json!({"parameter": "limit", "value": raw, "max": MAX_PAGE_FILTER_LIMIT}),
            )
        })?;
    Ok(limit)
}

fn parse_today(value: Option<&Value>) -> Result<Option<JournalDate>, RequestError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let raw = value.as_str().ok_or_else(|| {
        params_error(
            "invalid-params",
            "today must be a YYYY-MM-DD string",
            json!({"parameter": "today", "expected": "YYYY-MM-DD"}),
        )
    })?;
    let day = crate::render::parse_day(raw).ok_or_else(|| {
        params_error(
            "invalid-params",
            format!("today {raw:?} is not a valid YYYY-MM-DD date"),
            json!({"parameter": "today", "value": raw, "expected": "YYYY-MM-DD"}),
        )
    })?;
    Ok(Some(day))
}

fn parse_string_list(value: &Value, parameter: &str) -> Result<Vec<String>, RequestError> {
    let items = value.as_array().ok_or_else(|| {
        params_error(
            "invalid-params",
            format!("{parameter} must be an array of property key strings"),
            json!({"parameter": parameter, "expected": "array of strings"}),
        )
    })?;
    let mut out = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let key = item.as_str().ok_or_else(|| {
            params_error(
                "invalid-params",
                format!("{parameter}[{index}] must be a string"),
                json!({"parameter": parameter, "index": index, "expected": "string"}),
            )
        })?;
        out.push(key.to_owned());
    }
    Ok(out)
}

fn parse_date_filter(
    value: &Value,
    index: usize,
    today: Option<JournalDate>,
) -> Result<PagePropertyDateFilter, RequestError> {
    let fields = value.as_object().ok_or_else(|| {
        params_error(
            "invalid-params",
            format!("dateFilters[{index}] must be an object"),
            json!({"parameter": "dateFilters", "index": index, "expected": "object"}),
        )
    })?;
    const ALLOWED: &[&str] = &["property", "selection", "min", "max", "after", "before"];
    for key in fields.keys() {
        if !ALLOWED.contains(&key.as_str()) {
            return Err(params_error(
                "invalid-params",
                format!("dateFilters[{index}] does not take a {key:?} field"),
                json!({"parameter": "dateFilters", "index": index, "field": key, "allowed": ALLOWED}),
            ));
        }
    }

    let property = fields
        .get("property")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            params_error(
                "invalid-params",
                format!("dateFilters[{index}].property must be a string"),
                json!({"parameter": "dateFilters", "index": index, "field": "property"}),
            )
        })?;

    let selection_raw = fields
        .get("selection")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            params_error(
                "invalid-params",
                format!(
                    "dateFilters[{index}].selection must be \"any\", \"earliest\", or \"latest\""
                ),
                json!({
                    "parameter": "dateFilters",
                    "index": index,
                    "field": "selection",
                    "allowed": ["any", "earliest", "latest"],
                }),
            )
        })?;
    let selection = match selection_raw {
        "any" => DateSelection::Any,
        "earliest" => DateSelection::Earliest,
        "latest" => DateSelection::Latest,
        other => {
            return Err(params_error(
                "invalid-params",
                format!("dateFilters[{index}].selection {other:?} is not \"any\", \"earliest\", or \"latest\""),
                json!({
                    "parameter": "dateFilters",
                    "index": index,
                    "field": "selection",
                    "value": other,
                    "allowed": ["any", "earliest", "latest"],
                }),
            ));
        }
    };

    if fields.contains_key("min") && fields.contains_key("after") {
        return Err(params_error(
            "invalid-params",
            format!("dateFilters[{index}] cannot specify both `min` and `after`"),
            json!({"parameter": "dateFilters", "index": index}),
        ));
    }
    if fields.contains_key("max") && fields.contains_key("before") {
        return Err(params_error(
            "invalid-params",
            format!("dateFilters[{index}] cannot specify both `max` and `before`"),
            json!({"parameter": "dateFilters", "index": index}),
        ));
    }

    let min = if let Some(value) = fields.get("min") {
        let day = parse_bound_date(value, &format!("dateFilters[{index}].min"), today)?;
        Some(DateBound::inclusive(day))
    } else if let Some(value) = fields.get("after") {
        let day = parse_bound_date(value, &format!("dateFilters[{index}].after"), today)?;
        Some(DateBound::exclusive(day))
    } else {
        None
    };

    let max = if let Some(value) = fields.get("max") {
        let day = parse_bound_date(value, &format!("dateFilters[{index}].max"), today)?;
        Some(DateBound::inclusive(day))
    } else if let Some(value) = fields.get("before") {
        let day = parse_bound_date(value, &format!("dateFilters[{index}].before"), today)?;
        Some(DateBound::exclusive(day))
    } else {
        None
    };

    Ok(PagePropertyDateFilter::new(property, selection, min, max))
}

fn parse_bound_date(
    value: &Value,
    field: &str,
    today: Option<JournalDate>,
) -> Result<JournalDate, RequestError> {
    let raw = value.as_str().ok_or_else(|| {
        params_error(
            "invalid-params",
            format!("{field} must be a date string or relative offset"),
            json!({"parameter": field, "expected": "string"}),
        )
    })?;
    let operand = DateOperand::parse_date_or_offset(raw).map_err(|reason| {
        params_error(
            "invalid-params",
            format!("{field} is not a valid date or relative offset: {reason}"),
            json!({"parameter": field, "value": raw, "reason": reason}),
        )
    })?;
    let resolved = match operand {
        DateOperand::Day(day) => Some(day),
        other if other.is_relative() => {
            let today = today.ok_or_else(|| {
                params_error(
                    "invalid-params",
                    format!(
                        "{field} uses relative date {raw:?}, which requires an explicit `today` parameter"
                    ),
                    json!({"parameter": field, "value": raw, "required": "today"}),
                )
            })?;
            other.resolve_with_today(today).map_err(|overflow| {
                params_error(
                    "invalid-params",
                    format!("{field} offset {overflow} leaves the calendar"),
                    json!({"parameter": field, "value": raw}),
                )
            })?
        }
        _ => None,
    };
    resolved.ok_or_else(|| {
        params_error(
            "invalid-params",
            format!("{field} must be a YYYY-MM-DD date or relative offset"),
            json!({"parameter": field, "value": raw}),
        )
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};

    use logseq_graph::engine::{Graph, OpenOptions, ScanProgress, SharedGraph};
    use serde_json::json;

    use super::super::super::{
        call::parse_call, handle, methods, state::State, watch::WatchStats, Served,
    };

    #[test]
    fn resolves_only_exact_extension_method_name() {
        assert!(methods::resolve("logseq.Graph.filterPages").is_ok());
        assert!(methods::resolve("logseq.Editor.filterPages").is_err());
        assert!(methods::resolve("logseq.filterPages").is_err());
        assert!(methods::resolve("filter_pages").is_err());
    }

    #[test]
    fn rejects_unknown_fields_and_relative_dates_without_today() {
        let unknown = parse_call(json!({
            "method": "logseq.Graph.filterPages",
            "args": [{"bogus": true}]
        }));
        assert!(unknown.is_err());

        let missing_today = parse_call(json!({
            "method": "logseq.Graph.filterPages",
            "args": [{
                "dateFilters": [{
                    "property": "verified",
                    "selection": "latest",
                    "max": "-60d"
                }]
            }]
        }));
        assert!(missing_today.is_err());

        let with_today = parse_call(json!({
            "method": "logseq.Graph.filterPages",
            "args": [{
                "today": "2026-04-01",
                "dateFilters": [{
                    "property": "verified",
                    "selection": "latest",
                    "max": "-30d"
                }]
            }]
        }));
        assert!(with_today.is_ok());
    }

    #[test]
    fn executes_filter_pages_with_relative_dates_truncation_and_revisions() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("logseq-rpc-filter-pages-{stamp}"));
        fs::create_dir_all(root.join("pages")).expect("pages");
        fs::create_dir_all(root.join("journals")).expect("journals");
        fs::write(
            root.join("pages/Stale.md"),
            "verified:: [[2026-01-10]]\n\n- old note\n",
        )
        .expect("stale");
        fs::write(
            root.join("pages/Fresh.md"),
            "verified:: [[2026-03-25]]\n\n- fresh note\n",
        )
        .expect("fresh");
        fs::write(
            root.join("pages/AlsoStale.md"),
            "verified:: [[2026-01-05]]\n\n- also old\n",
        )
        .expect("also stale");
        let index_path = root.join(".cache/index.sqlite");
        let graph =
            SharedGraph::new(Graph::open(OpenOptions::new(&root, &index_path)).expect("open"))
                .expect("shared");
        let served = Served {
            state: Mutex::new(State::Ready(Arc::new(graph))),
            graph_root: root.clone(),
            index_path,
            progress: Arc::new(ScanProgress::new()),
            watch: Arc::new(WatchStats::default()),
        };

        let call = parse_call(json!({
            "method": "logseq.Graph.filterPages",
            "args": [{
                "kind": "page",
                "hasFile": true,
                "today": "2026-04-01",
                "limit": 1,
                "dateFilters": [{
                    "property": "verified",
                    "selection": "latest",
                    "max": "-60d"
                }]
            }]
        }))
        .expect("parse");
        let answer = handle(&served, &call).expect("handle");
        assert_eq!(answer["limit"], json!(1));
        assert_eq!(answer["truncated"], json!(true));
        let pages = answer["pages"].as_array().expect("pages array");
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0]["name"], json!("AlsoStale"));
        assert_eq!(pages[0]["has_file"], json!(true));
        assert!(pages[0]["revision"].as_u64().is_some());
        assert!(answer["revision"].as_u64().is_some());
        assert_eq!(answer["stale"], json!(false));

        let _ = fs::remove_dir_all(&root);
    }
}
