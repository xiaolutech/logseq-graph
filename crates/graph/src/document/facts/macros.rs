use std::ops::Range;

/// One syntactically complete `{{name …}}` or `{{{name …}}}` call on one line.
///
/// The ranges point into the line passed to [`macro_calls`]. Keeping positions rather than only
/// strings lets a caller scan an inline-code-masked line and read the corresponding source bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MacroCall {
    name: Range<usize>,
    arguments: Range<usize>,
    span: Range<usize>,
}

impl MacroCall {
    pub(super) fn name<'a>(&self, line: &'a str) -> &'a str {
        &line[self.name.clone()]
    }

    pub(super) fn arguments(&self) -> Range<usize> {
        self.arguments.clone()
    }

    pub(super) fn span(&self) -> Range<usize> {
        self.span.clone()
    }
}

/// Read macro calls without interpreting their arguments.
///
/// This is the single lexical rule used by link masking, Cloze extraction, and cards queries.
/// A backslash-escaped opener, an unclosed call, whitespace before the name, or an empty/invalid
/// name is left as ordinary text.
/// Macro arguments do not nest: the first matching close delimiter ends the call, as it did in the
/// link scanner this rule replaces.
pub(super) fn macro_calls(line: &str) -> impl Iterator<Item = MacroCall> + '_ {
    MacroCalls { line, rest: line }
}

struct MacroCalls<'a> {
    line: &'a str,
    rest: &'a str,
}

impl Iterator for MacroCalls<'_> {
    type Item = MacroCall;

    fn next(&mut self) -> Option<Self::Item> {
        while let Some(start) = self.rest.find("{{") {
            let offset = self.line.len() - self.rest.len() + start;
            let escaped = self.line[..offset]
                .bytes()
                .rev()
                .take_while(|&byte| byte == b'\\')
                .count()
                % 2
                != 0;
            let after = &self.rest[start + 2..];
            let (body, close, opener_len) = after
                .strip_prefix('{')
                .map_or((after, "}}", 2), |body| (body, "}}}", 3));
            self.rest = body;
            if escaped {
                continue;
            }
            let Some((call, after)) = body.split_once(close) else {
                continue;
            };
            let name = call.split_ascii_whitespace().next().unwrap_or_default();
            if name.is_empty() || !call.starts_with(name) || name.contains(['{', '}', '\0']) {
                continue;
            }
            let body_start = offset + opener_len;
            let after_name = &call[name.len()..];
            let arguments_text = after_name.trim_start();
            let arguments_start = body_start + name.len() + after_name.len() - arguments_text.len();
            self.rest = after;
            return Some(MacroCall {
                name: body_start..body_start + name.len(),
                arguments: arguments_start..arguments_start + arguments_text.len(),
                span: offset..self.line.len() - after.len(),
            });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_keep_their_source_ranges_and_skip_escaped_or_unclosed_openers() {
        let line = r"\{{cloze no}} {{cloze yes \\ hint}} {{{embed [[page]]}}} {{broken";
        let calls = macro_calls(line).collect::<Vec<_>>();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name(line), "cloze");
        assert_eq!(&line[calls[0].arguments()], r"yes \\ hint");
        assert_eq!(&line[calls[0].span()], r"{{cloze yes \\ hint}}");
        assert_eq!(calls[1].name(line), "embed");
        assert_eq!(&line[calls[1].arguments()], "[[page]]");
    }

    #[test]
    fn whitespace_before_the_name_is_not_a_call() {
        assert_eq!(
            macro_calls("{{ example [[Math]] }} {{{ embed x}}}").count(),
            0
        );
    }

    #[test]
    fn inline_code_nul_padding_does_not_change_macro_positions() {
        let source = "é {{cloze answer}}";
        let masked = source.replace('é', "\0\0");
        let calls = macro_calls(&masked).collect::<Vec<_>>();
        assert_eq!(&source[calls[0].span()], "{{cloze answer}}");
    }
}
