use logseq_graph::domain::{page_name_key, BlockSelector, BlockView, EphemeralId};
use logseq_graph::engine::EngineError;
use serde::Serialize;
use serde_json::{json, Map, Value};

use super::super::answer::{
    answered, block_entry, block_id, marker_text, page_id, BlockEntry, Meta,
};
use super::super::call::{one_argument, Call};
use super::super::error::{internal, not_found, params_error, RequestError};
use super::super::state::Served;

/// Map a block lookup failure: an `id::` stated by more than one block is the caller's ambiguity to
/// resolve, and is the one lookup error this surface reports as itself rather than as internal.
fn block_lookup_error(error: EngineError) -> RequestError {
    match error {
        EngineError::AmbiguousBlockId { id, pages } => RequestError::Ambiguous { id, pages },
        other => internal(other),
    }
}

/// A block's page, in the shape an official client uses it: the client hands `block.page` straight
/// back to `Editor.getPage`, which reads `name` / `uuid` / `id` off an object. A page name string
/// would make that call send `[null]`. A numeric entity id is absent (ADR-0001).
#[derive(Serialize)]
struct BlockPageRef {
    name: String,
    uuid: String,
    /// The numeric id `Editor.getPage({id})` accepts for this page.
    id: u64,
}

#[derive(Serialize)]
struct GetBlockResult {
    /// The official top-level block fields the official client reads: identity, markdown content,
    /// the page reference, the marker, and the format.
    uuid: String,
    content: String,
    page: BlockPageRef,
    marker: String,
    format: &'static str,
    /// This surface's own block view, kept beside the official fields.
    block: BlockEntry,
}

/// Locate the block one read names, reporting an absent target as not-found.
///
/// The official answer states a bare id and no identity kind, so a bare id is read as durable
/// first and then as ephemeral: a search hit's `block/uuid` must round-trip through every block
/// read (ADR-0012 mints the ephemeral ids). `then` runs under the same freshness policy and the same
/// read handle as the lookup, so what it reads describes the revision the block was found in.
fn with_block<T>(
    served: &Served,
    call: &Call,
    then: impl FnOnce(&mut logseq_graph::engine::Reads<'_>, BlockView) -> Result<T, RequestError>,
) -> Result<(T, Meta), RequestError> {
    let freshness = call.options.freshness;
    let raw = one_argument(call)?;
    let method = call.method.canonical();
    let selector = crate::args::parse_selector(raw, method).map_err(|_| {
        params_error(
            "invalid-selector",
            format!(
                "{raw:?} is not a block selector; write <uuid> for a durable id or \
                 ephemeral:<uuid> for an ephemeral one"
            ),
            json!({
                "parameter": "selector",
                "value": raw,
                "expected": "<uuid> | durable:<uuid> | ephemeral:<uuid>",
            }),
        )
    })?;
    let bare = !raw.starts_with(crate::args::DURABLE_PREFIX)
        && !raw.starts_with(crate::args::EPHEMERAL_PREFIX);
    let ephemeral = bare
        .then(|| EphemeralId::parse(raw).ok())
        .flatten()
        .map(BlockSelector::Ephemeral);
    served.read(|graph| {
        let mut reads = graph.reads(freshness);
        let read = reads.block(&selector).map_err(block_lookup_error)?;
        let meta = read.meta().clone();
        let mut found = read.into_value();
        if found.is_none() {
            if let Some(ephemeral) = &ephemeral {
                found = reads
                    .block(ephemeral)
                    .map_err(block_lookup_error)?
                    .into_value();
            }
        }
        let Some(block) = found else {
            return Err(not_found("block", crate::render::selector(&selector)));
        };
        Ok((then(&mut reads, block)?, meta))
    })
}

/// The official top-level block fields beside this surface's own block view.
fn official_block(block: &BlockView) -> GetBlockResult {
    GetBlockResult {
        uuid: block_id(block.selector()),
        content: block.text().to_owned(),
        page: BlockPageRef {
            name: block.page().to_owned(),
            uuid: page_name_key(block.page()),
            id: page_id(block.page()),
        },
        marker: marker_text(block.marker()),
        format: "markdown",
        block: block_entry(block),
    }
}

pub(in crate::http::rpc) fn get_block(served: &Served, call: &Call) -> Result<Value, RequestError> {
    let (block, meta) = with_block(served, call, |_, block| Ok(block))?;
    Ok(answered((official_block(&block), meta)))
}

/// The official answer for a block the uuid names nowhere: `null`, not an error.
fn absent_as_null<T>(read: Result<T, RequestError>) -> Result<Option<T>, RequestError> {
    match read {
        Ok(value) => Ok(Some(value)),
        Err(RequestError::NotFound { .. }) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The key the official parser stores a property line under: lower-cased, spaces and underscores
/// as hyphens, `custom_id` as `id`, or `None` for a name it refuses as an EDN keyword.
fn official_property_key(written: &str) -> Option<String> {
    let key = written.to_lowercase().replace([' ', '_'], "-");
    let refused = key.is_empty()
        || key.starts_with('#')
        || key.starts_with(|first: char| first.is_ascii_digit())
        || key.contains([
            '"', '|', '^', '(', ')', '{', '}', '[', ']', ',', ';', '\\', '`', '~', '@',
        ]);
    if refused {
        return None;
    }
    Some(if key == "custom-id" {
        "id".to_owned()
    } else {
        key
    })
}

/// The official parse of a verbatim value this projection keeps: `true`/`false` as booleans, an
/// all-digit value as a number, anything else the trimmed string. `id` is one of the built-ins the
/// official parser leaves unparsed.
fn official_property_value(key: &str, verbatim: &str) -> Value {
    let value = verbatim.trim();
    match value {
        _ if key == "id" => Value::String(value.to_owned()),
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) => value
            .parse::<u64>()
            .map_or_else(|_| Value::String(value.to_owned()), Value::from),
        _ => Value::String(value.to_owned()),
    }
}

/// One block's properties keyed as the official `:block/properties` map: every line under its
/// official key, a repeated key keeping its last line (the official map is built with `into {}`),
/// and an `id::` line kept as the string it writes, as the official map keeps it.
fn official_properties(
    served: &Served,
    call: &Call,
) -> Result<Option<Map<String, Value>>, RequestError> {
    let Some((rows, _)) = absent_as_null(with_block(served, call, |reads, block| {
        Ok(reads
            .block_properties(block.selector())
            .map_err(block_lookup_error)?
            .into_value()
            .unwrap_or_default())
    }))?
    else {
        return Ok(None);
    };
    let mut properties = Map::new();
    for (written, verbatim) in rows {
        if let Some(key) = official_property_key(&written) {
            let value = official_property_value(&key, &verbatim);
            properties.insert(key, value);
        }
    }
    Ok(Some(properties))
}

/// `lower-kebab-key` as the official JSON normalisation (camel-snake-kebab `->camelCase`) spells
/// it: each `-`, `_` or space separated word after the first capitalised, the separators dropped.
fn camel_case(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    for (index, word) in key
        .split(['-', '_', ' '])
        .filter(|word| !word.is_empty())
        .enumerate()
    {
        if index == 0 {
            out.push_str(word);
        } else {
            let mut chars = word.chars();
            if let Some(first) = chars.next() {
                out.extend(first.to_uppercase());
                out.push_str(chars.as_str());
            }
        }
    }
    out
}

/// The official `getBlockProperties`: the property map with camel-cased keys, `{}` for a block
/// whose map is empty, and `null` for a uuid no block holds. The official map also holds parsed
/// page refs as arrays of page names; this projection keeps values verbatim, so a ref value
/// answers as its written text.
pub(in crate::http::rpc) fn get_block_properties(
    served: &Served,
    call: &Call,
) -> Result<Value, RequestError> {
    Ok(match official_properties(served, call)? {
        None => Value::Null,
        Some(properties) if properties.is_empty() => Value::Null,
        Some(properties) => Value::Object(
            properties
                .into_iter()
                .map(|(key, value)| (camel_case(&key), value))
                .collect(),
        ),
    })
}

/// The official `getBlockProperty`: the value stored under exactly the key given (the official
/// lookup is `(keyword key)`, so the stored lower-kebab spelling), or `null`.
pub(in crate::http::rpc) fn get_block_property(
    served: &Served,
    call: &Call,
) -> Result<Value, RequestError> {
    let key = call.positional.get(1).ok_or_else(|| {
        RequestError::Internal(format!(
            "{} requires a property key and none reached the handler",
            call.method.canonical()
        ))
    })?;
    Ok(official_properties(served, call)?
        .and_then(|mut properties| properties.remove(key.as_str()))
        .unwrap_or(Value::Null))
}

/// The block at the previous or the next sibling position, in `getBlock`'s shape, or `null` at
/// the edge of its parent's children and for a uuid no block holds, as the official reads answer.
pub(in crate::http::rpc) fn get_sibling_block(
    served: &Served,
    call: &Call,
    next: bool,
) -> Result<Value, RequestError> {
    let found = absent_as_null(with_block(served, call, |reads, block| {
        let (previous, following) = reads
            .block_siblings(block.selector())
            .map_err(block_lookup_error)?
            .into_value();
        Ok(if next { following } else { previous })
    }))?;
    Ok(match found {
        Some((Some(block), meta)) => answered((official_block(&block), meta)),
        _ => Value::Null,
    })
}
