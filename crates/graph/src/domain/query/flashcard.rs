use super::{QueryError, QueryExpr};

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
    /// Parse the body of a cards macro, not including `{{cards` or `}}`.
    ///
    /// Empty or whitespace-only input selects every card. Text beginning with `(` or `[` is parsed
    /// as the ordinary simple-query DSL; any other nonempty text is one bare page name. Dynamic
    /// `<% … %>` templates need an expander this layer does not have, so they are refused rather
    /// than executed as literal text or answered with no matches.
    pub fn parse(body: &str) -> Result<Self, QueryError> {
        let body = body.trim();
        if body.contains("<%") {
            return Err(QueryError::Unsupported {
                form: "dynamic <% … %> cards template".to_owned(),
            });
        }
        let filter = if body.is_empty() {
            None
        } else if body.starts_with(['(', '[']) {
            Some(QueryExpr::parse(body)?)
        } else {
            Some(QueryExpr::PageRef(body.to_owned()))
        };
        let expression = match filter {
            None => QueryExpr::Flashcard,
            Some(QueryExpr::Sorted { query, key, order }) => QueryExpr::Sorted {
                query: Box::new(with_card(*query)),
                key,
                order,
            },
            Some(query) => with_card(query),
        };
        Ok(Self { expression })
    }

    /// The executable expression, including the direct-card predicate and any root sort.
    pub fn expression(&self) -> &QueryExpr {
        &self.expression
    }
}

fn with_card(query: QueryExpr) -> QueryExpr {
    QueryExpr::And(vec![QueryExpr::Flashcard, query])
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
