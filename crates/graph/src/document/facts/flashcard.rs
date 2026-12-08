//! Flashcard markers, Cloze and cards macros, and review properties written in a block.
//!
//! Logseq 0.10.9 treats a block referencing `card` through `#card`, `#[[card]]`, or `[[card]]` as a
//! flashcard. Its six built-in `card-*` properties record the review state. This layer reads those
//! facts and macro structures without applying review defaults or calculating the next review.

use jiff::Timestamp;

use super::links::inline_code;
use super::macros::macro_calls;
use super::{lookup, BlockFacts, Property, PropertyRules, VisibleLines};
use crate::domain::{page_name_key, ReviewState, FLASHCARD_PAGE_NAME};

/// The flashcard facts stated by one block.
///
/// A value exists only for a block with a direct `card` reference, including one in a property.
/// Typed accessors return `None` for both a missing property and a value that is not valid for that
/// field; [`BlockFacts::property`] retains the raw line when a caller must tell those cases apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlashcardFacts<'a> {
    block: &'a BlockFacts,
}

impl<'a> FlashcardFacts<'a> {
    pub(super) fn extract(block: &'a BlockFacts, rules: &PropertyRules) -> Option<Self> {
        // Logseq's card-block? reads :block/refs directly. Unlike path-ref queries, that set is not
        // inherited by children. Its sources are the ones the projection stores for a cards query:
        // content links plus each property's interpreted references, so a bare `tags:: card`
        // counts and a quoted `note:: "[[card]]"` does not.
        let card = page_name_key(FLASHCARD_PAGE_NAME);
        let is_card = |name: &String| page_name_key(name) == card;
        let marked = if block.properties().is_empty() {
            block.page_refs().iter().chain(block.tags()).any(is_card)
        } else {
            let content = block.content_links();
            content
                .page_refs()
                .iter()
                .chain(content.tags())
                .any(is_card)
                || block
                    .properties()
                    .iter()
                    .any(|property| property.interpret(rules).refs.iter().any(is_card))
        };
        marked.then_some(Self { block })
    }

    /// Cloze macros in this card's non-property content, in source order.
    ///
    /// Inline and fenced code are opaque. Both `{{cloze …}}` and the triple-brace spelling are
    /// read; unrelated macro arguments are not. The returned text borrows the parsed block.
    pub fn clozes(&self) -> Vec<Cloze<'a>> {
        let mut clozes = Vec::new();
        for (_, line) in VisibleLines::for_references(self.block.content_lines().enumerate()) {
            let visible = inline_code(line, true);
            for call in macro_calls(&visible) {
                if call.name(&visible) == "cloze" {
                    clozes.push(Cloze::parse(&line[call.arguments()]));
                }
            }
        }
        clozes
    }

    /// Review state with Logseq's defaults applied to missing or invalid typed properties.
    ///
    /// Use [`ReviewState::is_due_at`] for the due rule and [`ReviewState::review`] for SM-5. The
    /// typed accessors below remain available when a caller needs to distinguish missing from
    /// invalid source values instead of applying defaults.
    pub fn review_state(&self) -> ReviewState {
        ReviewState::from_optional(
            self.last_interval(),
            self.repeats(),
            self.ease_factor(),
            self.next_schedule(),
        )
    }

    /// Every `card-*` property in source order, duplicates and unknown extension keys included.
    ///
    /// Property keys use the ordinary normalized spelling, so case and `_` versus `-` do not
    /// affect membership. Other block properties are not part of this view.
    pub fn properties(&self) -> impl Iterator<Item = &'a Property> + 'a {
        let properties = self.block.properties();
        properties.iter().filter(|property| {
            property
                .normalized_key()
                .strip_prefix("card-")
                .is_some_and(|name| !name.is_empty())
        })
    }

    /// The last written `card-last-interval`, in days, when it is a finite number.
    pub fn last_interval(&self) -> Option<f64> {
        self.number("card-last-interval")
    }

    /// The last written nonnegative integer `card-repeats`.
    pub fn repeats(&self) -> Option<u64> {
        self.property("card-repeats")
            .and_then(|property| property.value().parse().ok())
    }

    /// The last written `card-ease-factor`, when it is a finite number.
    pub fn ease_factor(&self) -> Option<f64> {
        self.number("card-ease-factor")
    }

    /// The last written RFC 3339 `card-next-schedule` timestamp.
    pub fn next_schedule(&self) -> Option<Timestamp> {
        self.timestamp("card-next-schedule")
    }

    /// The last written RFC 3339 `card-last-reviewed` timestamp.
    pub fn last_reviewed(&self) -> Option<Timestamp> {
        self.timestamp("card-last-reviewed")
    }

    /// The last written integer `card-last-score` from 0 through 5.
    pub fn last_score(&self) -> Option<u8> {
        self.property("card-last-score")
            .and_then(|property| property.value().parse().ok())
            .filter(|score| *score <= 5)
    }

    fn property(&self, key: &str) -> Option<&'a Property> {
        lookup(self.block.properties(), key)
    }

    fn number(&self, key: &str) -> Option<f64> {
        self.property(key)
            .and_then(|property| property.value().parse::<f64>().ok())
            .filter(|number| number.is_finite())
    }

    fn timestamp(&self, key: &str) -> Option<Timestamp> {
        self.property(key)
            .and_then(|property| property.value().parse().ok())
    }
}

/// The answer and optional cue stated by one `{{cloze …}}` macro.
///
/// Two backslashes separate the cue. When several separators occur, only the last one introduces
/// the cue and the preceding text remains part of the answer. With no separator the whole body is
/// the answer. With a separator, trailing answer whitespace and surrounding cue whitespace are
/// removed, matching Logseq 0.10.9.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cloze<'a> {
    answer: &'a str,
    cue: Option<&'a str>,
}

impl<'a> Cloze<'a> {
    /// Parse a macro body, without the `{{cloze` prefix or closing braces.
    pub fn parse(content: &'a str) -> Self {
        if let Some((answer, cue)) = content.rsplit_once(r"\\") {
            Self {
                answer: answer.trim_end(),
                cue: Some(cue.trim()),
            }
        } else {
            Self {
                answer: content,
                cue: None,
            }
        }
    }

    /// Text revealed as the answer.
    pub fn answer(&self) -> &'a str {
        self.answer
    }

    /// Optional hint shown while the answer is hidden; an explicitly empty cue stays `Some("")`.
    pub fn cue(&self) -> Option<&'a str> {
        self.cue
    }
}

/// One complete `{{cards …}}` macro and the query body it carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardsMacro<'a> {
    query: &'a str,
}

impl<'a> CardsMacro<'a> {
    /// Parse text containing exactly one cards macro, allowing whitespace around it.
    ///
    /// Other macros, trailing prose, and unclosed calls return `None`. An empty body is valid and
    /// means all cards. Use [`crate::domain::FlashcardQuery::parse`] to interpret the body.
    pub fn parse(text: &'a str) -> Option<Self> {
        let text = text.trim();
        let mut calls = macro_calls(text);
        let call = calls.next()?;
        (call.name(text) == "cards" && call.span() == (0..text.len()) && calls.next().is_none())
            .then(|| Self {
                query: &text[call.arguments()],
            })
    }

    pub(super) fn extract(block: &'a BlockFacts) -> Vec<Self> {
        let mut macros = Vec::new();
        for (_, line) in VisibleLines::for_references(block.content_lines().enumerate()) {
            let visible = inline_code(line, true);
            for call in macro_calls(&visible) {
                if call.name(&visible) == "cards" {
                    macros.push(Self {
                        query: &line[call.arguments()],
                    });
                }
            }
        }
        macros
    }

    /// The unexpanded query body, empty for `{{cards}}`.
    ///
    /// Dynamic `<% … %>` templates remain verbatim here. Use
    /// [`crate::domain::FlashcardQuery::parse_with`] with an explicit template context to expand
    /// them, or [`crate::domain::FlashcardQuery::parse`] for a static body.
    pub fn query(&self) -> &'a str {
        self.query
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{parse, PageFacts};

    fn facts(source: &str) -> PageFacts {
        PageFacts::extract(&parse(source))
    }

    #[test]
    fn direct_card_references_mark_only_their_own_block() {
        for source in [
            "- question #card\n",
            "- question #[[CARD]]\n",
            "- question [[card]]\n",
            "- question [[Card|alias]]\n",
            "- question\n  note:: [[card]]\n",
            "- question\n  tags:: card\n",
            "- question\n  tags:: math, Card\n",
        ] {
            let page = facts(source);
            assert!(
                page.blocks()[0]
                    .flashcard(&PropertyRules::default())
                    .is_some(),
                "not recognized: {source:?}"
            );
        }

        for source in [
            "- question #cardiology\n",
            "- question\n  card-repeats:: 0\n",
            "- `#card`\n",
            "- {{cloze #card}}\n",
            "- question\n  note:: \"[[card]]\"\n",
            "- question\n  note:: card\n",
        ] {
            let page = facts(source);
            assert!(
                page.blocks()[0]
                    .flashcard(&PropertyRules::default())
                    .is_none(),
                "false marker: {source:?}"
            );
        }

        let page = facts("- parent\n  - child #card\n");
        assert!(page.blocks()[0]
            .flashcard(&PropertyRules::default())
            .is_none());
        assert!(page.blocks()[1]
            .flashcard(&PropertyRules::default())
            .is_some());
    }

    #[test]
    fn review_timestamps_read_zero_to_nanosecond_precision() {
        for time in [
            "2026-12-08T12:00:00Z",
            "2026-12-08T12:00:00.913Z",
            "2026-12-08T12:00:00.913960161Z",
        ] {
            let page = facts(&format!(
                "- card #card\n  card-next-schedule:: {time}\n  card-last-reviewed:: {time}\n"
            ));
            let card = page.blocks()[0]
                .flashcard(&PropertyRules::default())
                .expect("card marker");
            let expected = Some(time.parse().expect("valid timestamp"));
            assert_eq!(card.next_schedule(), expected);
            assert_eq!(card.last_reviewed(), expected);
        }
    }

    #[test]
    fn built_in_fields_are_typed_and_extension_properties_remain_available() {
        let page = facts(concat!(
            "- what's logseq? #card\n",
            "  card-last-interval:: 28.3\n",
            "  card-repeats:: 4\n",
            "  card-ease-factor:: 2.66\n",
            "  card-next-schedule:: 2021-11-08T19:18:29.363Z\n",
            "  card-last-reviewed:: 2021-10-11T12:18:29.363+08:00\n",
            "  card-last-score:: 5\n",
            "  card-fsrs-metadata:: {\"stability\":28.3}\n",
            "  unrelated:: 7\n",
        ));
        let block = &page.blocks()[0];
        let card = block
            .flashcard(&PropertyRules::default())
            .expect("card marker");
        assert_eq!(card.last_interval(), Some(28.3));
        assert_eq!(card.repeats(), Some(4));
        assert_eq!(card.ease_factor(), Some(2.66));
        assert_eq!(
            card.next_schedule(),
            Some("2021-11-08T19:18:29.363Z".parse().expect("valid timestamp"))
        );
        assert_eq!(
            card.last_reviewed(),
            Some(
                "2021-10-11T12:18:29.363+08:00"
                    .parse()
                    .expect("valid timestamp")
            )
        );
        assert_eq!(card.last_score(), Some(5));
        assert_eq!(
            card.properties()
                .map(Property::normalized_key)
                .collect::<Vec<_>>(),
            [
                "card-last-interval",
                "card-repeats",
                "card-ease-factor",
                "card-next-schedule",
                "card-last-reviewed",
                "card-last-score",
                "card-fsrs-metadata",
            ]
        );
        assert_eq!(
            block.property("card-fsrs-metadata").map(Property::value),
            Some("{\"stability\":28.3}")
        );
    }

    #[test]
    fn normalized_keys_and_last_one_wins_match_ordinary_properties() {
        let page = facts(concat!(
            "- question #card\n",
            "  CARD_LAST_INTERVAL:: 1\n",
            "  card-last-interval:: 2.5\n",
            "  Card_Repeats:: 3\n",
        ));
        let card = page.blocks()[0]
            .flashcard(&PropertyRules::default())
            .expect("card marker");
        assert_eq!(card.last_interval(), Some(2.5));
        assert_eq!(card.repeats(), Some(3));
        assert_eq!(card.properties().count(), 3);
    }

    #[test]
    fn missing_and_invalid_values_do_not_invent_review_state() {
        let page = facts("- question #card\n");
        let card = page.blocks()[0]
            .flashcard(&PropertyRules::default())
            .expect("card marker");
        assert_eq!(card.last_interval(), None);
        assert_eq!(card.repeats(), None);
        assert_eq!(card.ease_factor(), None);
        assert_eq!(card.next_schedule(), None);
        assert_eq!(card.last_reviewed(), None);
        assert_eq!(card.last_score(), None);
        assert_eq!(card.review_state(), ReviewState::default());

        let page = facts(concat!(
            "- question #card\n",
            "  card-last-interval:: NaN\n",
            "  card-repeats:: -1\n",
            "  card-ease-factor:: inf\n",
            "  card-next-schedule:: tomorrow\n",
            "  card-last-reviewed:: 2026-13-01T00:00:00Z\n",
            "  card-last-score:: 6\n",
        ));
        let block = &page.blocks()[0];
        let card = block
            .flashcard(&PropertyRules::default())
            .expect("card marker");
        assert_eq!(card.last_interval(), None);
        assert_eq!(card.repeats(), None);
        assert_eq!(card.ease_factor(), None);
        assert_eq!(card.next_schedule(), None);
        assert_eq!(card.last_reviewed(), None);
        assert_eq!(card.last_score(), None);
        assert_eq!(card.review_state(), ReviewState::default());
        assert_eq!(card.properties().count(), 6);
        assert_eq!(
            block.property("card-last-interval").map(Property::value),
            Some("NaN")
        );
    }

    #[test]
    fn clozes_split_at_the_last_cue_separator_and_skip_opaque_regions() {
        let page = facts(concat!(
            "- geography {{cloze Paris   \\\\  capital of France  }} #card\n",
            "  and {{cloze one \\\\ two \\\\ last cue}}\n",
            "  and {{cloze without a cue}} and `{{cloze code}}`\n",
            "  note:: {{cloze property}}\n",
            "  ```\n",
            "  {{cloze fenced}}\n",
            "  ```\n",
            "  {{{cloze triple}}}\n",
        ));
        let card = page.blocks()[0]
            .flashcard(&PropertyRules::default())
            .expect("card marker");
        let clozes = card.clozes();
        assert_eq!(
            clozes
                .iter()
                .map(|cloze| (cloze.answer(), cloze.cue()))
                .collect::<Vec<_>>(),
            [
                ("Paris", Some("capital of France")),
                (r"one \\ two", Some("last cue")),
                ("without a cue", None),
                ("triple", None),
            ]
        );
        assert_eq!(Cloze::parse(r"answer \\").cue(), Some(""));
    }

    #[test]
    fn cards_macros_are_read_from_visible_non_property_content() {
        let page = facts(concat!(
            "- {{cards}} then {{cards [[math]] (sort-by card-repeats asc)}}\n",
            "  note:: {{cards (page ignored)}}\n",
            "  `{{cards inline}}`\n",
            "  #+BEGIN_SRC text\n",
            "  {{cards fenced}}\n",
            "  #+END_SRC\n",
        ));
        let block = &page.blocks()[0];
        assert_eq!(
            block
                .cards_queries()
                .iter()
                .map(|cards| cards.query())
                .collect::<Vec<_>>(),
            ["", "[[math]] (sort-by card-repeats asc)"]
        );
        assert_eq!(
            CardsMacro::parse(" {{cards (task TODO)}} ").map(|m| m.query()),
            Some("(task TODO)")
        );
        assert!(CardsMacro::parse("{{cards}} trailing").is_none());
        assert!(CardsMacro::parse("{{query (task TODO)}}").is_none());
        assert!(CardsMacro::parse("{{cards").is_none());
    }
}
