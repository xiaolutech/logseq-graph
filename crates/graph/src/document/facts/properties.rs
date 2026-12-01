use std::collections::BTreeSet;

use super::links::{extract_links, property_list_targets, push_unique};
use super::{PageDocument, VisibleLines};
use crate::domain::PropertyValue;

// logseq/og property.cljs:46–103 (editable, hidden, and typed built-ins).
const LINKABLE_BUILT_INS: &[&str] = &["alias", "aliases", "tags"];
const UNTYPED_NON_LINKABLE_BUILT_INS: &[&str] = &[
    "title",
    "icon",
    "template",
    "filters",
    "macro",
    "filetags",
    "logseq.color",
    "logseq.table.version",
    "logseq.table.compact",
    "logseq.table.headers",
    "logseq.table.hover",
    "logseq.table.borders",
    "logseq.table.stripes",
    "logseq.table.max-width",
    "id",
    "custom-id",
    "background-color",
    "background_color",
    "query-properties",
    "query-sort-by",
    "ls-type",
    "hl-type",
    "hl-color",
    "logseq.macro-name",
    "logseq.macro-arguments",
    "logseq.order-list-type",
    "logseq.tldraw.page",
    "logseq.tldraw.shape",
];
const TYPED_NON_LINKABLE_BUILT_INS: &[&str] = &[
    "template-including-parent",
    "public",
    "exclude-from-graph-view",
    "logseq.query/nlp-date",
    "heading",
    "collapsed",
    "created-at",
    "created_at",
    "updated-at",
    "last-modified-at",
    "last_modified_at",
    "query-table",
    "query-sort-desc",
    "hl-page",
    "hl-stamp",
    "todo",
    "doing",
    "now",
    "later",
    "done",
];

/// Graph settings for interpreting property values and page references.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyRules {
    pub(crate) key_pages: bool,
    pub(crate) excluded_keys: BTreeSet<String>,
    pub(crate) literal_keys: BTreeSet<String>,
    pub(crate) comma_keys: BTreeSet<String>,
}

impl Default for PropertyRules {
    fn default() -> Self {
        Self {
            key_pages: true,
            excluded_keys: BTreeSet::new(),
            literal_keys: BTreeSet::new(),
            comma_keys: BTreeSet::new(),
        }
    }
}

/// A typed value and its outgoing page references.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyFacts {
    /// The value of the property.
    pub value: PropertyValue,
    /// Distinct value targets as written, then the normalized key if it names a page.
    pub refs: Vec<String>,
}

/// Property key that carries a block's durable identity (ADR-0005).
///
/// One spelling for the whole crate: this is the key a block states its identity under, so the
/// projection's `blocks.durable_id` column, the snapshot's `durable_id` field, and the edits that
/// preserve an `id::` line all have to agree about it.
pub(in crate::document) const ID_PROPERTY: &str = "id";

/// One `key:: value` line.
///
/// A property line is any line of a page preamble or of a block's own text whose text before the
/// first `::` is a usable key. Logseq's editor writes properties at the top of a block, but the
/// text is scanned in full: the position is recorded, not enforced, because a property line after
/// content still states a fact and the block text keeps every line either way.
#[derive(Debug, Clone, Eq)]
pub struct Property {
    line: usize,
    key: String,
    normalized_key: String,
    value: String,
    bytes_from_separator: usize,
}

impl PartialEq for Property {
    fn eq(&self, other: &Self) -> bool {
        self.line == other.line && self.key == other.key && self.value == other.value
    }
}

impl Property {
    fn new(line: usize, key: &str, value: &str, bytes_from_separator: usize) -> Self {
        Self {
            line,
            key: key.to_owned(),
            normalized_key: normalize_key(key),
            value: value.to_owned(),
            bytes_from_separator,
        }
    }

    /// Index of the source line the property was written on, into
    /// [`PageDocument::lines`](crate::document::PageDocument::lines).
    pub fn line(&self) -> usize {
        self.line
    }

    pub(in crate::document) fn separator_start(&self, source: &str) -> usize {
        source.len() - self.bytes_from_separator
    }

    /// Key as written, without surrounding whitespace.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Key used for matching: lowercased with `_` replaced by `-`.
    ///
    /// This is the naming rule Logseq documents for properties, so `Done_At::` and `done-at::`
    /// name the same property. The written spelling stays available through [`Property::key`]
    /// because the source text owns it.
    ///
    /// Deliberately not the page-name rule
    /// ([`page_name_key`](crate::domain::page_name_key)): Logseq renames underscores in a property
    /// key and never in a page name, so `Done_At` and `Done At` are one property under two
    /// spellings only if the second were written `Done-At`. Sharing one function would quietly make
    /// a page name match a property name it does not match.
    pub fn normalized_key(&self) -> &str {
        &self.normalized_key
    }

    /// Value as written, without surrounding whitespace and with no newline in it.
    pub fn value(&self) -> &str {
        &self.value
    }

    /// Interpret this line without altering its value, position, or ownership.
    pub fn interpret(&self, rules: &PropertyRules) -> PropertyFacts {
        let key = self.normalized_key();
        let raw = self.value();
        let untyped = UNTYPED_NON_LINKABLE_BUILT_INS.contains(&key);
        let non_linkable = untyped || TYPED_NON_LINKABLE_BUILT_INS.contains(&key);
        let linkable = LINKABLE_BUILT_INS.contains(&key);
        let quoted = raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"');
        let literal = untyped || quoted || rules.literal_keys.contains(key);
        let mut refs = if quoted || (literal && non_linkable) {
            Vec::new()
        } else if !literal && (linkable || rules.comma_keys.contains(key)) {
            property_list_targets(raw)
        } else {
            let links = extract_links(raw);
            let mut refs = links.page_refs;
            for tag in links.tags {
                push_unique(&mut refs, &tag);
            }
            refs
        };
        let value = if literal {
            PropertyValue::Text(raw.to_owned())
        } else if refs.is_empty() {
            scalar_value(raw)
        } else {
            PropertyValue::Refs(refs.clone())
        };
        // block.cljs:134–184: ignored custom keys still scan raw refs; built-in keys
        // never create key pages, but a parsed collection still contributes its value refs.
        let key_page = key.split_once('/').map_or(key, |(_, name)| name);
        if rules.key_pages
            && !UNTYPED_NON_LINKABLE_BUILT_INS.contains(&key_page)
            && !TYPED_NON_LINKABLE_BUILT_INS.contains(&key_page)
            && key_page != "nlp-date"
            && !LINKABLE_BUILT_INS.contains(&key_page)
            && !rules.excluded_keys.contains(key_page)
        {
            push_unique(&mut refs, key_page);
        }
        PropertyFacts { value, refs }
    }
}

fn scalar_value(raw: &str) -> PropertyValue {
    // text.cljs:87–98 uses parse-long only for ASCII digits; ClojureScript rejects unsafe integers.
    const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
    match raw {
        "true" => PropertyValue::Boolean(true),
        "false" => PropertyValue::Boolean(false),
        _ => {
            if raw.bytes().all(|byte| byte.is_ascii_digit()) {
                if let Ok(number) = raw.parse::<i64>() {
                    if number <= MAX_SAFE_INTEGER {
                        return PropertyValue::Number(number);
                    }
                }
            }
            PropertyValue::Text(raw.to_owned())
        }
    }
}
/// Property lines among `lines`, in source order, with each property carrying the absolute line
/// index supplied by the caller.
pub(super) fn extract_properties<'a>(
    lines: impl Iterator<Item = (usize, &'a str)>,
) -> Vec<Property> {
    VisibleLines::new(lines)
        .filter_map(|(line, text)| {
            let (key, value, separator) = parse_property_line(text)?;
            Some(Property::new(line, key, value, text.len() - separator))
        })
        .collect()
}

pub(super) fn extract_page_properties(document: &PageDocument) -> Vec<Property> {
    let preamble = document.preamble();
    let lines = document.raw_lines(preamble);
    if lines
        .first()
        .is_some_and(|line| line.text().trim() == "---")
    {
        if let Some(end) = lines[1..]
            .iter()
            .position(|line| line.text().trim() == "---")
        {
            return lines[1..=end]
                .iter()
                .enumerate()
                .filter_map(|(index, line)| {
                    let (key, value) = line.text().split_once(':')?;
                    let key = key.trim();
                    (!key.is_empty() && !key.contains(char::is_whitespace))
                        .then(|| Property::new(index + 1, key, value.trim(), value.len() + 1))
                })
                .collect();
        }
    }
    let mut properties = extract_properties(
        lines
            .iter()
            .enumerate()
            .map(|(offset, line)| (preamble.start() + offset, line.text())),
    );
    if let Some(first) = properties.first() {
        let start = first.line;
        let group_len = properties
            .iter()
            .enumerate()
            .take_while(|(offset, property)| property.line == start + offset)
            .count();
        properties.truncate(group_len);
    }
    properties
}

/// Return the last property whose normalized key matches `key`.
///
/// A repeated key is kept in the list at every occurrence, because the file states it more than
/// once; matching takes the last one, which is what a map built by insertion holds.
pub(super) fn lookup<'a>(properties: &'a [Property], key: &str) -> Option<&'a Property> {
    let wanted = normalize_key(key.trim());
    properties
        .iter()
        .rev()
        .find(|property| property.normalized_key == wanted)
}

/// Split one line into a property key and value.
///
/// The key is the text before the first `::`, trimmed. A line is not a property line when that text
/// is empty, starts with an ASCII digit, or contains whitespace, a control character, `:`, `[`,
/// `]`, or a backtick. Logseq's documented name rule is narrower (a non-digit first character, then
/// letters, digits, `. * + ! - _ ? $ % & = < >`); rejecting only the characters that make a prose
/// line look like a property keeps non-ASCII keys such as `股票代码:: 002565` working.
fn parse_property_line(line: &str) -> Option<(&str, &str, usize)> {
    let (key, value) = line.split_once("::")?;
    let separator = key.len();
    let key = key.trim();
    let mut chars = key.chars();
    let first = chars.next()?;
    if first.is_ascii_digit()
        || key
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ':' | '[' | ']' | '`'))
    {
        return None;
    }
    Some((key, value.trim(), separator))
}

/// The property-key rule, in the one place it is defined: lowercase, `_` folded to `-`.
///
/// It is exposed to the crate because the query executor compares a key a query wrote against the
/// key the projection stored, and the projection stored this rule's answer. A second copy of the
/// rule in the executor would be a second version of it — the failure mode this repository has
/// already paid for once with page names (`domain::page_name_key`). Deliberately not
/// `page_name_key`: Logseq renames underscores in a property key and never in a page name.
pub(crate) fn normalized_property_key(key: &str) -> String {
    normalize_key(key)
}

/// Lowercase a key and replace `_` with `-`.
fn normalize_key(key: &str) -> String {
    key.chars()
        .map(|c| match c {
            '_' => '-',
            other => other.to_lowercase().next().unwrap_or(other),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{parse, PageFacts};
    fn facts(source: &str) -> PageFacts {
        let document = parse(source);
        assert_eq!(document.to_source(), source);
        PageFacts::extract(&document)
    }

    type Expected<'a> = (usize, &'a str, &'a str, PropertyValue, &'a [&'a str]);

    fn assert_interpreted(
        properties: &[Property],
        rules: &PropertyRules,
        expected: &[Expected<'_>],
    ) {
        assert_eq!(properties.len(), expected.len());
        for (property, (line, key, raw, value, refs)) in properties.iter().zip(expected) {
            assert_eq!(
                (property.line(), property.key(), property.value()),
                (*line, *key, *raw)
            );
            let typed = property.interpret(rules);
            assert_eq!(&typed.value, value, "{key}");
            assert_eq!(typed.refs, *refs, "{key}");
        }
    }

    fn text(value: &str) -> PropertyValue {
        PropertyValue::Text(value.into())
    }

    fn targets(values: &[&str]) -> PropertyValue {
        PropertyValue::Refs(values.iter().map(|value| (*value).into()).collect())
    }

    #[test]
    fn official_first_dash_and_preamble_ownership() {
        let rules = PropertyRules::default();
        let dash = facts("- title:: X\n  alias:: Y\n  custom:: [[R]]\n- b\n");
        assert!(dash.properties().is_empty());
        assert_interpreted(
            dash.blocks()[0].properties(),
            &rules,
            &[
                (0, "title", "X", text("X"), &[]),
                (1, "alias", "Y", targets(&["Y"]), &["Y"]),
                (2, "custom", "[[R]]", targets(&["R"]), &["R", "custom"]),
            ],
        );
        assert!(dash.blocks()[0].editable_text().is_empty());
        assert!(dash.blocks()[1].properties().is_empty());
        let preamble = facts("title:: X\ncustom:: [[R]]\ntype:: book\n\n- b\n");
        assert_interpreted(
            preamble.properties(),
            &rules,
            &[
                (0, "title", "X", text("X"), &[]),
                (1, "custom", "[[R]]", targets(&["R"]), &["R", "custom"]),
                (2, "type", "book", text("book"), &["type"]),
            ],
        );
        assert!(preamble.blocks()[0].properties().is_empty());
        let separated = facts("author:: first\n\ntitle:: Later\n\n- b\n");
        assert_interpreted(
            separated.properties(),
            &rules,
            &[(0, "author", "first", text("first"), &["author"])],
        );
        assert!(separated.property("title").is_none());
    }

    #[test]
    fn official_repeated_and_empty_properties() {
        let rules = PropertyRules::default();
        let repeated = facts("- a\n  k:: one\n  K:: two\n");
        let block = &repeated.blocks()[0];
        assert_interpreted(
            block.properties(),
            &rules,
            &[
                (1, "k", "one", text("one"), &["k"]),
                (2, "K", "two", text("two"), &["k"]),
            ],
        );
        assert_eq!(block.property("k").expect("last property").line(), 2);
        let empty = facts("- a\n  empty::\n");
        assert_interpreted(
            empty.blocks()[0].properties(),
            &rules,
            &[(1, "empty", "", text(""), &["empty"])],
        );
    }

    #[test]
    fn official_types_use_exact_booleans_and_safe_nonnegative_integers() {
        let typed = facts(concat!(
            "- a\n  done:: true\n  up:: TRUE\n  n:: 42\n  f:: 3.5\n",
            "  neg:: -2\n  big:: 12345678901234567890\n  ver:: 1.2.3\n",
            "  public:: false\n  safe:: 9007199254740991\n  unsafe:: 9007199254740992\n",
        ));
        assert_interpreted(
            typed.blocks()[0].properties(),
            &PropertyRules::default(),
            &[
                (1, "done", "true", PropertyValue::Boolean(true), &[]),
                (2, "up", "TRUE", text("TRUE"), &["up"]),
                (3, "n", "42", PropertyValue::Number(42), &["n"]),
                (4, "f", "3.5", text("3.5"), &["f"]),
                (5, "neg", "-2", text("-2"), &["neg"]),
                (
                    6,
                    "big",
                    "12345678901234567890",
                    text("12345678901234567890"),
                    &["big"],
                ),
                (7, "ver", "1.2.3", text("1.2.3"), &["ver"]),
                (8, "public", "false", PropertyValue::Boolean(false), &[]),
                (
                    9,
                    "safe",
                    "9007199254740991",
                    PropertyValue::Number(9_007_199_254_740_991),
                    &["safe"],
                ),
                (
                    10,
                    "unsafe",
                    "9007199254740992",
                    text("9007199254740992"),
                    &["unsafe"],
                ),
            ],
        );
    }

    #[test]
    fn official_quoted_and_configured_literal_properties_have_different_refs() {
        let quoted = facts(concat!(
            "- a\n  d:: \"[[Q]]\"\n  p:: \"plain\"\n",
            "  filters:: {\"x\" true}\n  title:: [[T]]\n  author:: [[A]]\n",
        ));
        let block = &quoted.blocks()[0];
        assert_interpreted(
            block.properties(),
            &PropertyRules::default(),
            &[
                (1, "d", r#""[[Q]]""#, text(r#""[[Q]]""#), &["d"]),
                (2, "p", r#""plain""#, text(r#""plain""#), &["p"]),
                (3, "filters", r#"{"x" true}"#, text(r#"{"x" true}"#), &[]),
                (4, "title", "[[T]]", text("[[T]]"), &[]),
                (5, "author", "[[A]]", targets(&["A"]), &["A", "author"]),
            ],
        );
        let literal = PropertyRules {
            literal_keys: ["author".into()].into(),
            ..PropertyRules::default()
        };
        assert_interpreted(
            &block.properties()[4..],
            &literal,
            &[(5, "author", "[[A]]", text("[[A]]"), &["A", "author"])],
        );
        assert!(block.content_links().page_refs().is_empty());
    }

    #[test]
    fn official_comma_lists_split_only_linkable_built_ins_and_configured_keys() {
        let comma = facts(concat!(
            "- a\n  tags:: t1, [[T 2]]\n  alias:: al1, al2\n",
            "  authors:: x, y\n  k:: m, n\n  mixed:: [[R1]], plain\n",
        ));
        let properties = comma.blocks()[0].properties();
        assert_interpreted(
            properties,
            &PropertyRules::default(),
            &[
                (
                    1,
                    "tags",
                    "t1, [[T 2]]",
                    targets(&["t1", "T 2"]),
                    &["t1", "T 2"],
                ),
                (
                    2,
                    "alias",
                    "al1, al2",
                    targets(&["al1", "al2"]),
                    &["al1", "al2"],
                ),
                (3, "authors", "x, y", text("x, y"), &["authors"]),
                (4, "k", "m, n", text("m, n"), &["k"]),
                (
                    5,
                    "mixed",
                    "[[R1]], plain",
                    targets(&["R1"]),
                    &["R1", "mixed"],
                ),
            ],
        );
        let custom = PropertyRules {
            comma_keys: ["authors".into()].into(),
            ..PropertyRules::default()
        };
        assert_interpreted(
            &properties[2..3],
            &custom,
            &[(
                3,
                "authors",
                "x, y",
                targets(&["x", "y"]),
                &["x", "y", "authors"],
            )],
        );
    }

    #[test]
    fn official_fenced_and_inline_code_are_opaque_to_property_refs() {
        let fenced = facts("- a\n  ```\n  k:: [[Fenced]]\n  ```\n  c:: `[[Inline]]`\n");
        let block = &fenced.blocks()[0];
        assert_interpreted(
            block.properties(),
            &PropertyRules::default(),
            &[(4, "c", "`[[Inline]]`", text("`[[Inline]]`"), &["c"])],
        );
        assert!(block.content_links().page_refs().is_empty());

        let linked = facts("- [[body]] #visible\n  related:: [[property]] #hidden\n");
        let content = linked.blocks()[0].content_links();
        assert_eq!(content.page_refs(), ["body"]);
        assert_eq!(content.tags(), ["visible"]);
    }

    #[test]
    fn official_property_page_settings_affect_key_refs_not_values() {
        let source = "- a\n  type:: book\n  related:: prose [[Unfiled]] #tg\n";
        let default = PropertyRules::default();
        let disabled = PropertyRules {
            key_pages: false,
            ..default.clone()
        };
        let excluded = PropertyRules {
            excluded_keys: ["type".into()].into(),
            ..default.clone()
        };
        let page = facts(source);
        for (rules, type_refs, related_refs) in [
            (&default, &["type"][..], &["Unfiled", "tg", "related"][..]),
            (&disabled, &[][..], &["Unfiled", "tg"][..]),
            (&excluded, &[][..], &["Unfiled", "tg", "related"][..]),
        ] {
            assert_interpreted(
                page.blocks()[0].properties(),
                rules,
                &[
                    (1, "type", "book", text("book"), type_refs),
                    (
                        2,
                        "related",
                        "prose [[Unfiled]] #tg",
                        targets(&["Unfiled", "tg"]),
                        related_refs,
                    ),
                ],
            );
        }
    }

    fn keys(properties: &[Property]) -> Vec<String> {
        properties
            .iter()
            .map(|property| property.key().to_owned())
            .collect()
    }

    #[test]
    fn page_properties_come_from_the_preamble_and_blocks_from_their_own_text() {
        let facts = facts(
            "title:: 首页\nDone_At:: 2026-10-29\n\n- 正文\n  id:: 11111111-2222-3333-4444-555555555555\n  collapsed:: true\n",
        );

        assert_eq!(keys(facts.properties()), vec!["title", "Done_At"]);
        assert_eq!(facts.properties()[0].value(), "首页");
        assert_eq!(facts.properties()[0].line(), 0);
        assert_eq!(facts.properties()[1].line(), 1);
        // Logseq lowercases property names and renames `_` to `-`.
        assert_eq!(facts.properties()[1].normalized_key(), "done-at");
        assert_eq!(
            facts
                .property("DONE-AT")
                .map(|property| property.value().to_owned()),
            Some("2026-10-29".to_owned())
        );

        let block = &facts.blocks()[0];
        assert_eq!(
            block.text(),
            "正文\nid:: 11111111-2222-3333-4444-555555555555\ncollapsed:: true"
        );
        assert_eq!(keys(block.properties()), vec!["id", "collapsed"]);
        assert_eq!(block.properties()[0].line(), 4);
        assert_eq!(
            block.property("collapsed").map(Property::value),
            Some("true")
        );
        // Page properties stay on the page, not on the first block.
        assert!(block.property("title").is_none());
    }

    #[test]
    fn property_values_are_raw_text() {
        // Trimming is the only change: an empty value, a value containing `::`, and a value with
        // inner spacing all survive as written.
        let page = facts("empty::\nurl:: a:: b\n  spaced::   x  y  \n");
        let values: Vec<&str> = page
            .properties()
            .iter()
            .map(|property| property.value())
            .collect();
        assert_eq!(values, vec!["", "a:: b", "x  y"]);
    }

    #[test]
    fn repeated_property_keys_keep_every_line_and_lookup_the_last() {
        let facts = facts("- 正文\n  id:: first\n  ID:: second\n");

        let block = &facts.blocks()[0];
        assert_eq!(keys(block.properties()), vec!["id", "ID"]);
        assert_eq!(block.property("id").map(Property::value), Some("second"));
    }

    #[test]
    fn property_lines_inside_code_regions_are_not_properties() {
        // A fenced block in a page preamble.
        let fenced = facts("```\nkey:: value\n```\n\n- 正文\n");
        assert!(fenced.properties().is_empty());

        // A fenced block and a `#+BEGIN_*` region inside a block's own text.
        let block = facts(
            "- 正文\n  ```\n  fake:: value\n  ```\n  #+BEGIN_SRC text\n  also-fake:: value\n  #+END_SRC\n  real:: value\n",
        );
        assert_eq!(keys(block.blocks()[0].properties()), vec!["real"]);
    }

    #[test]
    fn prose_lines_that_look_like_properties_are_rejected() {
        let prose = facts(
            "12:: 数字开头\nfoo bar:: 有空格\n[[链接:: 别名]]\na:b:: 双冒号前有冒号\n`key:: value`\nkey: value\n\n- 正文\n",
        );
        assert!(prose.properties().is_empty());

        let accepted = facts("股票代码:: 002565\n  indented:: ok\n");
        assert_eq!(keys(accepted.properties()), vec!["股票代码", "indented"]);
    }
}
