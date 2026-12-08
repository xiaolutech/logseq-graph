use super::parser::{trim_indent, Fence};

/// A run of ordinary text or a closed directive in a block's projected content.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContentSection<'a> {
    /// Text outside a directive.
    Text(&'a str),
    /// An opening line, a body, and a matching closing line.
    Directive(DirectiveBlock<'a>),
}

/// The kinds of `#+BEGIN_…` directives with dedicated Logseq rendering.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DirectiveKind {
    /// Quoted markup.
    Quote,
    /// A note callout.
    Note,
    /// A tip callout.
    Tip,
    /// An important callout.
    Important,
    /// A caution callout.
    Caution,
    /// A warning callout.
    Warning,
    /// A pinned callout.
    Pinned,
    /// Source code with an optional language.
    Src,
    /// Preformatted text.
    Example,
    /// Centered markup.
    Center,
    /// An advanced query.
    Query,
    /// An export snippet with an optional target format.
    Export,
    /// A hidden comment.
    Comment,
    /// Any other name, such as `VERSE`.
    Custom,
}

/// A directive borrowed from the block's projected text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DirectiveBlock<'a> {
    /// The recognized directive kind.
    pub kind: DirectiveKind,
    /// The name as written, without the opening prefix.
    pub name: &'a str,
    /// The trimmed text after the name, such as a language and its options.
    pub options: &'a str,
    /// The interior, retaining indentation, blank lines, and original line endings.
    pub body: &'a str,
    /// The entire directive, including both delimiter lines.
    pub source: &'a str,
}

/// Split already projected block text into ordinary text and closed Logseq directives.
///
/// The sections cover the original text without changing it. Names are case-insensitive, and
/// Logseq treats an end line that starts with the opening name as a match. An unmatched opener
/// stays ordinary text, as do directives inside Markdown code fences and HTML comments. This
/// display parser does not change the opaque-region rules used to project or edit documents.
pub fn content_sections(text: &str) -> impl Iterator<Item = ContentSection<'_>> {
    let mut lines = offsets(text).peekable();
    std::iter::from_fn(move || {
        let start = lines.peek()?.0;
        while let Some(&(index, raw)) = lines.peek() {
            let line = trim_indent(raw);
            if skip_html_comment(&mut lines) {
                continue;
            } else if let Some((name, options)) = opener(line) {
                let kind = kind(name);
                if let Some((end, close)) = find_closer(lines.clone(), name, kind) {
                    if index > start {
                        return Some(ContentSection::Text(&text[start..index]));
                    }
                    lines.next();
                    while lines.next_if(|(at, _)| *at <= end).is_some() {}
                    return Some(ContentSection::Directive(DirectiveBlock {
                        kind,
                        name,
                        options,
                        body: &text[index + raw.len()..end],
                        source: &text[index..end + close.len()],
                    }));
                }
            } else if let Some((end, _)) = markdown_fence(line).and_then(|fence| {
                lines.clone().skip(1).find(|(_, candidate)| {
                    fence.closes(trim_indent(candidate).trim_end_matches(['\r', '\n']))
                })
            }) {
                while lines.next_if(|(at, _)| *at <= end).is_some() {}
                continue;
            }
            lines.next();
        }
        Some(ContentSection::Text(&text[start..]))
    })
}

fn find_closer<'a>(
    mut lines: std::iter::Peekable<impl Iterator<Item = (usize, &'a str)> + Clone>,
    name: &str,
    kind: DirectiveKind,
) -> Option<(usize, &'a str)> {
    let literal = matches!(
        kind,
        DirectiveKind::Src
            | DirectiveKind::Example
            | DirectiveKind::Comment
            | DirectiveKind::Query
            | DirectiveKind::Export
    );
    lines.next();
    while lines.peek().is_some() {
        if literal || !skip_html_comment(&mut lines) {
            let (at, line) = lines.next()?;
            if closer(trim_indent(line), name) {
                return Some((at, line));
            }
        }
    }
    None
}

fn skip_html_comment<'a>(
    lines: &mut std::iter::Peekable<impl Iterator<Item = (usize, &'a str)> + Clone>,
) -> bool {
    let Some(&(start, raw)) = lines.peek() else {
        return false;
    };
    let Some(after_open) = trim_indent(raw).strip_prefix("<!--") else {
        return false;
    };
    let end = if after_open.contains("-->") {
        start
    } else if let Some((end, _)) = lines.clone().skip(1).find(|(_, raw)| raw.contains("-->")) {
        end
    } else {
        return false;
    };
    while lines.next_if(|(at, _)| *at <= end).is_some() {}
    true
}

fn offsets(text: &str) -> impl Iterator<Item = (usize, &str)> + Clone {
    text.split_inclusive('\n').scan(0, |at, line| {
        let start = *at;
        *at += line.len();
        Some((start, line))
    })
}

fn markdown_fence(line: &str) -> Option<Fence> {
    if line.starts_with(['`', '~']) {
        Fence::open(line.trim_end_matches(['\r', '\n']))
    } else {
        None
    }
}

fn opener(line: &str) -> Option<(&str, &str)> {
    let rest = strip_prefix(line, "#+BEGIN_")?;
    let name = rest.split_ascii_whitespace().next()?;
    rest.starts_with(name)
        .then(|| (name, rest[name.len()..].trim()))
}

fn closer(line: &str, name: &str) -> bool {
    strip_prefix(line, "#+END_")
        .and_then(|rest| strip_prefix(rest, name))
        .is_some()
}

fn strip_prefix<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    let (head, tail) = line.split_at_checked(prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then_some(tail)
}

fn kind(name: &str) -> DirectiveKind {
    use DirectiveKind::*;
    [
        ("QUOTE", Quote),
        ("NOTE", Note),
        ("TIP", Tip),
        ("IMPORTANT", Important),
        ("CAUTION", Caution),
        ("WARNING", Warning),
        ("PINNED", Pinned),
        ("SRC", Src),
        ("EXAMPLE", Example),
        ("CENTER", Center),
        ("QUERY", Query),
        ("EXPORT", Export),
        ("COMMENT", Comment),
    ]
    .into_iter()
    .find_map(|(keyword, kind)| name.eq_ignore_ascii_case(keyword).then_some(kind))
    .unwrap_or(Custom)
}

#[cfg(test)]
mod tests {
    use super::{content_sections, ContentSection, DirectiveBlock, DirectiveKind};

    #[test]
    fn sections_preserve_names_options_interiors_and_surrounding_text() {
        let quote = "  #+bEgIn_quote\r\n正文 [[page]]\r\n\r\n  - indented\r\n#+END_QUOTE\r\n";
        let src = "#+BEGIN_SRC rust :results\n  # comment\n#+end_src";
        let text = format!("before\n{quote}between\n{src}");
        assert_eq!(
            content_sections(&text).collect::<Vec<_>>(),
            [
                ContentSection::Text("before\n"),
                ContentSection::Directive(DirectiveBlock {
                    kind: DirectiveKind::Quote,
                    name: "quote",
                    options: "",
                    body: "正文 [[page]]\r\n\r\n  - indented\r\n",
                    source: quote,
                }),
                ContentSection::Text("between\n"),
                ContentSection::Directive(DirectiveBlock {
                    kind: DirectiveKind::Src,
                    name: "SRC",
                    options: "rust :results",
                    body: "  # comment\n",
                    source: src,
                }),
            ]
        );
    }

    #[test]
    fn only_matching_closers_end_a_directive() {
        let literal = "#+BEGIN_QUOTE\nnot closed\n#+END_TIP\n";
        let directive = "#+BEGIN_verse\nverse\n#+end_Verse_suffix\n";
        let text = format!("{literal}{directive}");
        let mut sections = content_sections(&text);
        assert_eq!(sections.next(), Some(ContentSection::Text(literal)));
        assert_eq!(
            sections.next(),
            Some(ContentSection::Directive(DirectiveBlock {
                kind: DirectiveKind::Custom,
                name: "verse",
                options: "",
                body: "verse\n",
                source: directive,
            }))
        );
        assert_eq!(sections.next(), None);
    }

    #[test]
    fn directives_inside_markdown_fences_stay_literal() {
        let literal = "```text\n#+BEGIN_QUOTE\nplain\n#+END_QUOTE\n```\n";
        assert_eq!(
            content_sections(literal).collect::<Vec<_>>(),
            [ContentSection::Text(literal)]
        );
    }

    #[test]
    fn directives_inside_html_comments_stay_literal() {
        let literal = "  <!--\n#+BEGIN_TIP\nsecret\n#+END_TIP\n  -->\n";
        let visible = "#+BEGIN_TIP\nvisible\n#+END_TIP\n";
        let text = format!("{literal}{visible}");
        let mut sections = content_sections(&text);
        assert_eq!(sections.next(), Some(ContentSection::Text(literal)));
        assert!(matches!(
            sections.next(),
            Some(ContentSection::Directive(DirectiveBlock { source, .. })) if source == visible
        ));
        assert_eq!(sections.next(), None);
    }

    #[test]
    fn closer_inside_html_comment_stays_in_directive_body() {
        let body = "<!--\n#+END_QUOTE\n-->\nvisible\n";
        let text = format!("#+BEGIN_QUOTE\n{body}#+END_QUOTE\nafter");
        let mut sections = content_sections(&text);
        assert!(matches!(
            sections.next(),
            Some(ContentSection::Directive(DirectiveBlock { body: actual, .. })) if actual == body
        ));
        assert_eq!(sections.next(), Some(ContentSection::Text("after")));
        assert_eq!(sections.next(), None);
    }

    #[test]
    fn literal_comment_markers_do_not_hide_directive_closers() {
        for name in ["SRC", "EXAMPLE", "COMMENT", "QUERY", "EXPORT"] {
            let directive = format!("#+BEGIN_{name}\n<!--\n#+END_{name}\n");
            let text = format!("{directive}-->\nafter");
            let mut sections = content_sections(&text);
            assert!(
                matches!(
                    sections.next(),
                    Some(ContentSection::Directive(DirectiveBlock { body: "<!--\n", source, .. }))
                        if source == directive
                ),
                "{name}"
            );
            assert_eq!(sections.next(), Some(ContentSection::Text("-->\nafter")));
            assert_eq!(sections.next(), None);
        }
    }
}
