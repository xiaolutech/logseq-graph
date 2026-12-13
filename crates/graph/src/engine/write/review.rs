use jiff::ZonedDateTime;

use super::WriteError;
use crate::document::{BlockLocator, EditOutcome, PageDocument};
use crate::domain::{OfMatrix, PageVersion, Read, ReviewOutcome, SrsConfig};
use crate::engine::snapshot::{page_version, snapshot_from_text};
use crate::engine::{EngineError, Graph};
use crate::source::{content_fingerprint, ReviewIntent, ScanLock, SourceError};

impl Graph {
    /// Read Logseq's current OF matrix for a scheduling preview.
    ///
    /// A missing file has no learned entries. A malformed file is reported, not reset.
    pub fn card_review_matrix(&self) -> Result<OfMatrix, EngineError> {
        Ok(self.source.read_review_matrix()?.0)
    }

    /// Review a direct flashcard in the exact page version supplied by the caller.
    ///
    /// The path is the zero-based child path returned by the page or subtree snapshot. Under the
    /// write lock, the page version is checked before reading the live OF matrix and computing the
    /// outcome. All six properties are installed by one page replacement. The graph also updates
    /// Logseq's `logseq/srs-of-matrix.edn`; if interrupted between the two replacements, the next
    /// graph open finishes the matrix update before serving reads, or refuses an external conflict.
    pub fn review_card(
        &mut self,
        page: &str,
        path: &[u32],
        version: &PageVersion,
        score: u8,
        config: SrsConfig,
        now: &ZonedDateTime,
    ) -> Result<Read<ReviewOutcome>, WriteError> {
        let lock = self.begin_write()?;
        if self.journal.is_present()? {
            return Err(WriteError::ReviewPending {
                reason: "a cross-page move is pending".into(),
            });
        }
        let file = self.locate_page(page)?;
        let original = file.read_text()?;
        if page_version(&original) != *version {
            return Err(WriteError::StaleVersion {
                page: file.name().to_owned(),
                base_version: version.clone(),
                current: Box::new(snapshot_from_text(file.name(), &original)),
            });
        }
        let document = PageDocument::parse(&original);
        let locator = BlockLocator::Indices(path);
        let state = document.card_review_state(&locator, self.source.property_rules())?;
        let (matrix, matrix_before) = self.source.read_review_matrix()?;
        let review = state
            .review_in_zone(score, &matrix, config, now.timestamp(), now.time_zone())
            .map_err(WriteError::Review)?;
        let candidate = document.write_card_review_text(locator, &review)?;
        let intent = ReviewIntent::new(
            file.relative_path().to_owned(),
            &original,
            &candidate,
            matrix_before,
            review.of_matrix(),
        );
        let edit = EditOutcome::unchanged(&document, candidate)?;
        intent.write(&lock).map_err(|error| match error {
            SourceError::Committed { .. } => review_pending(error),
            _ => error.into(),
        })?;
        let (metadata, observed, _) = self
            .commit_page_edit_observed(&file, intent.page_before, edit)
            .map_err(review_pending)?;
        if content_fingerprint(&observed) != intent.page_after {
            return Err(review_pending("page changed during a card review"));
        }
        self.source
            .install_review_matrix(&intent)
            .map_err(review_pending)?;
        ReviewIntent::clear(&lock).map_err(review_pending)?;
        Ok(Read::new(review, self.read_meta(metadata, self.is_stale())))
    }

    pub(crate) fn recover_card_review(&self, lock: &ScanLock) -> Result<bool, EngineError> {
        let ScanLock::Held(lock) = lock else {
            crate::source::require_no_pending_review(&self.write_lock_dir)?;
            return Ok(false);
        };
        let Some(intent) = ReviewIntent::read(lock)? else {
            return Ok(false);
        };
        let fail = |message: &str| SourceError::Io {
            path: self.source.root().join(&intent.page),
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, message.to_owned()),
        };
        crate::source::require_no_pending_rename(&self.write_lock_dir)?;
        if self.journal.is_present()? {
            return Err(fail("both a move and a card review are pending").into());
        }
        let file = self
            .source
            .page_at(&intent.page)?
            .ok_or_else(|| fail("the page of a pending card review is missing"))?;
        let observed = content_fingerprint(&file.read_text()?);
        if observed == intent.page_after {
            self.source.install_review_matrix(&intent)?;
        } else if observed != intent.page_before {
            return Err(fail("the page of a pending card review changed externally").into());
        }
        ReviewIntent::clear(lock)?;
        Ok(observed == intent.page_after)
    }
}

fn review_pending(error: impl std::fmt::Display) -> WriteError {
    WriteError::ReviewPending {
        reason: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::write::{test_support::Fixture, TestFault};

    const PAGE: &str = "pages/Deck.md";
    const MATRIX: &str = "logseq/srs-of-matrix.edn";
    const CARD: &str = "\u{feff}- parent\r\n  - prompt #card\r\n    CARD_REPEATS:: 0\r\n    custom:: kept\r\n    - answer";

    fn time() -> ZonedDateTime {
        "2026-12-08T12:00:00Z[UTC]".parse().expect("review time")
    }

    fn version(graph: &mut Graph) -> PageVersion {
        graph
            .page_snapshot("Deck")
            .expect("read page")
            .into_value()
            .expect("page")
            .version()
            .clone()
    }

    #[test]
    fn review_replaces_all_properties_together_and_rejects_the_stale_version() {
        let fixture = Fixture::new("card-review");
        fixture.write(PAGE, CARD);
        let mut graph = fixture.open(None);
        let base = version(&mut graph);
        let revision = graph.metadata().expect("metadata").meta().revision();
        let review = graph
            .review_card("Deck", &[0, 0], &base, 1, SrsConfig::default(), &time())
            .expect("review succeeds");
        assert_eq!(review.meta().revision(), revision + 1);
        let written = fixture.read(PAGE);
        assert_eq!(
            written,
            concat!(
                "\u{feff}- parent\r\n  - prompt #card\r\n",
                "    CARD_REPEATS:: 1\r\n    custom:: kept\r\n",
                "    card-last-interval:: -1\r\n",
                "    card-ease-factor:: 2.5\r\n",
                "    card-next-schedule:: 2026-12-09T00:00:00.000Z\r\n",
                "    card-last-reviewed:: 2026-12-08T12:00:00.000Z\r\n",
                "    card-last-score:: 1\r\n    - answer"
            )
        );
        let matrix = fixture.read(MATRIX);
        assert_eq!(
            graph.card_review_matrix().expect("persisted matrix"),
            *review.value().of_matrix()
        );
        assert!(matches!(
            graph.review_card("Deck", &[0, 0], &base, 5, SrsConfig::default(), &time()),
            Err(WriteError::StaleVersion { .. })
        ));
        assert_eq!(fixture.read(PAGE), written);
        assert_eq!(fixture.read(MATRIX), matrix);
    }

    #[test]
    fn review_writes_logseq_timestamp_and_number_bytes() {
        let fixture = Fixture::new("card-review-format");
        fixture.write(
            PAGE,
            concat!(
                "- remembered #card\n",
                "  card-next-schedule:: 2026-12-01T00:00:00.123456789Z\n",
                "- forgotten #card\n",
                "  card-ease-factor:: 0.00000012345678901234567\n"
            ),
        );
        let mut graph = fixture.open(None);
        let now = "2026-12-08T12:00:00.913960161+08:00[Asia/Shanghai]"
            .parse()
            .expect("review time");
        let base = version(&mut graph);
        graph
            .review_card("Deck", &[0], &base, 5, SrsConfig::default(), &now)
            .expect("review succeeds");
        let base = version(&mut graph);
        graph
            .review_card("Deck", &[1], &base, 1, SrsConfig::default(), &now)
            .expect("review succeeds");
        assert_eq!(
            fixture.read(PAGE),
            concat!(
                "- remembered #card\n",
                "  card-next-schedule:: 2026-12-12T04:00:00.913Z\n",
                "  card-last-interval:: 4\n",
                "  card-repeats:: 1\n",
                "  card-ease-factor:: 2.6\n",
                "  card-last-reviewed:: 2026-12-08T04:00:00.913Z\n",
                "  card-last-score:: 5\n",
                "- forgotten #card\n",
                "  card-ease-factor:: 1.2345678901234566e-7\n",
                "  card-last-interval:: -1\n",
                "  card-repeats:: 1\n",
                "  card-next-schedule:: 2026-12-08T16:00:00.000Z\n",
                "  card-last-reviewed:: 2026-12-08T04:00:00.913Z\n",
                "  card-last-score:: 1\n"
            )
        );
    }

    #[test]
    fn opening_completes_a_review_interrupted_after_the_page_write() {
        let fixture = Fixture::new("card-review-recovery");
        fixture.write(PAGE, CARD);
        let mut graph = fixture.open(Some(TestFault::ReReadAfterWrite));
        let base = version(&mut graph);
        assert!(matches!(
            graph.review_card("Deck", &[0, 0], &base, 5, SrsConfig::default(), &time()),
            Err(WriteError::ReviewPending { .. })
        ));
        assert!(fixture.read(PAGE).contains("card-last-score:: 5"));
        assert!(!fixture.graph_root.join(MATRIX).exists());
        assert!(graph
            .review_card("Deck", &[0, 0], &base, 5, SrsConfig::default(), &time())
            .is_err());
        drop(graph);
        let mut reopened = Graph::open(
            crate::engine::OpenOptions::new(&fixture.graph_root, &fixture.index_path)
                .with_startup_scan(false),
        )
        .expect("recover review");
        assert_eq!(
            reopened
                .card_review_matrix()
                .expect("recovered matrix")
                .factor(0, 2.5),
            Some(4.14)
        );
        assert_ne!(version(&mut reopened), base);
    }
}
