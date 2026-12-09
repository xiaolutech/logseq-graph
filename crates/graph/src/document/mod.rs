//! Lossless, line-oriented Markdown document model.
//!
//! The model keeps every source line and its original line ending, so parsing and rendering are
//! byte-exact inverses. It records outliner structure as half-open line spans and extracts content
//! facts (block text, properties, refs, tags) as pure functions of the parsed text. Block identity
//! and edits belong to later layers.

mod content;
mod edit;
mod facts;
mod line;
mod parser;

pub use content::{content_sections, ContentSection, DirectiveBlock, DirectiveKind};
pub(crate) use edit::{BlockLineage, EditOutcome, COLLAPSED_PROPERTY, COLLAPSED_TRUE};
pub use edit::{BlockLocator, EditError, MoveTarget};
pub(crate) use facts::normalized_property_key;
pub(crate) use facts::RenameDocument;
pub use facts::{
    extract_block_refs, extract_links, extract_page_refs, extract_tags, BlockFacts,
    BlockTimestamps, CardsMacro, ClockEntry, Cloze, Embed, FlashcardFacts, Links, PageFacts,
    Property, PropertyFacts, PropertyRules, PropertyValue, StructuredClockEntry, TaskTimestamp,
};
pub use line::{LineEnding, LineSpan, SourceLine};
pub use parser::{parse, Block, PageDocument};
