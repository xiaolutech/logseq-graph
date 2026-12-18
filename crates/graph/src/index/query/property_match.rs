//! One SQL definition of "the latest value of this property matches this query value".
//!
//! Both Logseq simple queries and the typed page filter ask this question, so they share the
//! selection of the last property line and the value comparison. A change here must remain the
//! answer to `(page-property key value)`.

use rusqlite::types::Value;

use crate::document::normalized_property_key;
use crate::domain::page_name_key;

/// Select owner ids whose latest line for `key` matches `wanted`.
///
/// `wanted == None` selects owners merely having the property. For references, a member of the
/// stored reference list matches by its normalized target key; scalar values use the SQL
/// `query_property_matches` function because that rule needs Rust string folding.
pub(super) fn owners_matching_sql(
    table: &str,
    refs: &str,
    owner: &str,
    key: &str,
    wanted: Option<&str>,
) -> (String, Vec<Value>) {
    let normalized = normalized_property_key(key);
    // The last line under a key wins, which is the rule every other property read applies.
    let mut sql = format!(
        "SELECT {owner} AS id FROM {table} \
          WHERE normalized_key = ? \
            AND ordinal = (SELECT MAX(ordinal) FROM {table} AS later \
                            WHERE later.normalized_key = {table}.normalized_key \
                              AND later.{owner} = {table}.{owner})"
    );
    let mut params = vec![Value::Text(normalized)];
    if let Some(wanted) = wanted {
        sql.push_str(&format!(
            " AND CASE WHEN kind = 'refs' THEN ({owner}, ordinal) IN (\
                   SELECT {owner}, ordinal FROM {refs} WHERE target_key = ?\
                 ) ELSE query_property_matches(value, ?) END"
        ));
        params.push(Value::Text(page_name_key(property_target(wanted))));
        params.push(Value::Text(wanted.to_owned()));
    }
    (sql, params)
}

fn property_target(wanted: &str) -> &str {
    let wanted = wanted.trim().trim_start_matches('#').trim();
    wanted
        .strip_prefix("[[")
        .and_then(|rest| rest.strip_suffix("]]"))
        .unwrap_or(wanted)
}

pub(super) fn property_value_matches(value: &str, wanted: &str) -> bool {
    let scalar = value.trim().trim_matches('"').trim();
    let key = page_name_key(scalar);
    key == page_name_key(wanted) || key == page_name_key(property_target(wanted))
}
