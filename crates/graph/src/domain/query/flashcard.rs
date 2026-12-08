use super::{flashcard_template, parse, CardsQueryContext, JournalDate, QueryError, QueryExpr};

/// A parsed `{{cards …}}` body: an optional simple query intersected with direct card references.
///
/// Unlike an ordinary [`QueryExpr::PageRef`], the card predicate does not include descendants of a
/// referencing block or every block on the `card` page. This is the extra condition Logseq's
/// flashcard query adds to its ordinary query DSL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlashcardQuery {
    expression: QueryExpr,
}

impl FlashcardQuery {
    /// Parse the static body of a cards macro, not including `{{cards` or `}}`.
    ///
    /// Empty or whitespace-only input selects every card. Text beginning with `(` or `[` is parsed
    /// as the ordinary simple-query DSL; any other nonempty text is one bare page name. Dynamic
    /// `<% … %>` templates need an explicit clock, current page and journal title format, so this
    /// method refuses them; use [`parse_with`](Self::parse_with) when the body may contain them.
    pub fn parse(body: &str) -> Result<Self, QueryError> {
        if body.contains("<%") {
            return Err(QueryError::Unsupported {
                form: "dynamic <% … %> cards template without a CardsQueryContext".to_owned(),
            });
        }
        Self::parse_static(body)
    }

    /// Expand dynamic templates and parse a cards body using Logseq 0.10.9's replacement rules.
    ///
    /// `journal_title` supplies the graph's configured title for a day. It is a callback because a
    /// graph can reload that configuration during the freshness scan immediately before this call.
    /// Built-in variables are trimmed and case-insensitive; blank templates disappear, `time` is
    /// 24-hour `HH:mm`, and `current page` falls back to today's journal. Other templates are
    /// parsed as English natural-language dates, with unrecognised text preserved after trimming.
    /// Expansion is single-pass, then the result follows exactly the same query grammar as
    /// [`parse`](Self::parse).
    pub fn parse_with(
        body: &str,
        context: &CardsQueryContext,
        journal_title: impl FnMut(JournalDate) -> String,
    ) -> Result<Self, QueryError> {
        let expanded = flashcard_template::expand(body, context, journal_title)?;
        Self::parse_static(&expanded)
    }

    fn parse_static(body: &str) -> Result<Self, QueryError> {
        let body = body.trim();
        let expression = if body.is_empty() {
            QueryExpr::Flashcard
        } else if body.starts_with(['(', '[']) {
            parse::parse_with(body, Some(QueryExpr::Flashcard))?
        } else {
            QueryExpr::And(vec![
                QueryExpr::Flashcard,
                QueryExpr::PageRef(body.to_owned()),
            ])
        };
        Ok(Self { expression })
    }

    /// The executable expression, including the direct-card predicate and any root sort.
    pub fn expression(&self) -> &QueryExpr {
        &self.expression
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::SortOrder;

    #[test]
    fn empty_and_bare_bodies_follow_the_cards_query_surface() {
        assert_eq!(
            FlashcardQuery::parse(" \n ")
                .expect("all cards")
                .expression(),
            &QueryExpr::Flashcard
        );
        assert_eq!(
            FlashcardQuery::parse(" linear algebra ")
                .expect("bare page")
                .expression(),
            &QueryExpr::And(vec![
                QueryExpr::Flashcard,
                QueryExpr::PageRef("linear algebra".to_owned()),
            ])
        );
    }

    #[test]
    fn a_root_sort_stays_outside_the_added_card_predicate() {
        let query = FlashcardQuery::parse("(task TODO) (sort-by card-repeats asc)")
            .expect("filtered and sorted cards");
        let QueryExpr::Sorted { query, key, order } = query.expression() else {
            panic!("root sort was lost")
        };
        assert_eq!(key, "card-repeats");
        assert_eq!(*order, SortOrder::Ascending);
        assert!(
            matches!(query.as_ref(), QueryExpr::And(children) if children[0] == QueryExpr::Flashcard)
        );
    }

    #[test]
    fn a_sort_alone_orders_every_card() {
        let query = FlashcardQuery::parse("(sort-by card-repeats asc)").expect("sorted cards");
        assert_eq!(
            query.expression(),
            &QueryExpr::Sorted {
                query: Box::new(QueryExpr::Flashcard),
                key: "card-repeats".to_owned(),
                order: SortOrder::Ascending,
            }
        );
        assert!(matches!(
            QueryExpr::parse("(sort-by card-repeats asc)"),
            Err(QueryError::Syntax { .. })
        ));
    }

    #[test]
    fn invalid_queries_and_dynamic_templates_are_refused() {
        assert!(matches!(
            FlashcardQuery::parse("(and)"),
            Err(QueryError::Syntax { .. })
        ));
        assert!(matches!(
            FlashcardQuery::parse("[:find ?b :where]"),
            Err(QueryError::Unsupported { .. })
        ));
        assert!(matches!(
            FlashcardQuery::parse("(page <% today %>)"),
            Err(QueryError::Unsupported { .. })
        ));
    }
}
