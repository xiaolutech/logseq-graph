use super::{page_name_key, push_unique, Embed, Links};

pub(super) fn collect(line: &str, links: &mut Links) {
    if !line.contains("](") {
        super::collect_block_refs(line, &mut links.block_refs);
        collect_embeds(line, links);
        return;
    }
    let bytes = line.as_bytes();
    let mut openers = Vec::new();
    let mut at = 0;
    let mut exposed = 0;
    while let Some(byte) = bytes.get(at) {
        match byte {
            b'\\' if bytes.get(at + 1).is_some_and(u8::is_ascii_punctuation) => at += 1,
            b'[' => openers.push(at),
            b']' => {
                if let Some(open) = openers.pop() {
                    if let Some(after_open) = line[at + 1..].strip_prefix('(') {
                        if let Some((target, len)) = destination(after_open) {
                            if open >= exposed {
                                super::collect_block_refs(
                                    &line[exposed..open],
                                    &mut links.block_refs,
                                );
                                collect_embeds(&line[exposed..open], links);
                            }
                            if let Some(uuid) = target
                                .strip_prefix("((")
                                .and_then(|target| target.strip_suffix("))"))
                                .filter(|target| super::is_uuid(target))
                            {
                                push_unique(&mut links.block_refs, &uuid.to_ascii_lowercase());
                            } else if let Some(path) = relative_path(target) {
                                let assets = &mut links.targets.get_or_insert_default().assets;
                                if !assets.iter().any(|known| known == path) {
                                    assets.push(path.to_owned());
                                }
                            }
                            at += 1 + len;
                            exposed = at + 1;
                        }
                    }
                }
            }
            _ => {}
        }
        at += 1;
    }
    super::collect_block_refs(&line[exposed..], &mut links.block_refs);
    collect_embeds(&line[exposed..], links);
}

fn collect_embeds(line: &str, links: &mut Links) {
    let mut rest = line;
    while let Some(start) = rest.find("{{") {
        let escaped = rest[..start]
            .bytes()
            .rev()
            .take_while(|&byte| byte == b'\\')
            .count()
            % 2
            != 0;
        let after = &rest[start + 2..];
        let (body, close) = after
            .strip_prefix('{')
            .map_or((after, "}}"), |body| (body, "}}}"));
        rest = body;
        let Some(argument) = body.strip_prefix("embed ") else {
            continue;
        };
        let Some((argument, after)) = argument.split_once(close) else {
            break;
        };
        rest = after;
        let argument = argument.trim();
        let embed = if escaped || argument.contains('\0') {
            None
        } else if let Some(target) = argument
            .strip_prefix("((")
            .and_then(|target| target.strip_suffix("))"))
            .filter(|target| super::is_uuid(target))
        {
            let uuid = target.to_ascii_lowercase();
            push_unique(&mut links.page_refs, &uuid);
            push_unique(&mut links.block_refs, &uuid);
            Some(Embed::Block(uuid))
        } else {
            page_target(argument).map(|target| Embed::Page(page_name_key(target)))
        };
        if let Some(embed) = embed {
            let embeds = &mut links.targets.get_or_insert_default().embeds;
            if !embeds.contains(&embed) {
                embeds.push(embed);
            }
        }
    }
}

fn page_target(argument: &str) -> Option<&str> {
    let target = argument.strip_prefix("[[")?.strip_suffix("]]")?;
    let mut depth = 0;
    let mut end = target.len();
    let mut bytes = target.bytes().peekable();
    while let Some(byte) = bytes.next() {
        match (byte, bytes.peek()) {
            (b'[', Some(b'[')) => {
                bytes.next();
                depth += 1;
            }
            (b']', Some(b']')) if depth > 0 => {
                bytes.next();
                depth -= 1;
            }
            (b'|', _) | (b']', Some(b'[')) if depth == 0 => {
                end = target.len() - bytes.len() - 1;
                break;
            }
            (b']', Some(b']')) => return None,
            _ => {}
        }
    }
    let name = target[..end].trim();
    (depth == 0 && !name.is_empty()).then_some(name)
}

fn destination(tail: &str) -> Option<(&str, usize)> {
    let rest = tail.trim_start();
    let (target, after) = if let Some(inner) = rest.strip_prefix('<') {
        inner.split_once('>')?
    } else {
        let mut depth = 0;
        let end = rest.find(|ch: char| match ch {
            '(' => {
                depth += 1;
                false
            }
            ')' if depth > 0 => {
                depth -= 1;
                false
            }
            ')' => true,
            ch => ch.is_whitespace(),
        })?;
        if depth != 0 {
            return None;
        }
        rest.split_at(end)
    };
    let closing = if let Some(after) = after.strip_prefix(')') {
        after
    } else {
        let title = after.trim_start();
        if title.len() == after.len() {
            return None;
        }
        let title_end = match title.as_bytes().first()? {
            b'\'' => '\'',
            b'"' => '"',
            b'(' => ')',
            _ => {
                return title
                    .strip_prefix(')')
                    .map(|s| (target, tail.len() - s.len()))
            }
        };
        title[1..]
            .split_once(title_end)?
            .1
            .trim_start()
            .strip_prefix(')')?
    };
    Some((target, tail.len() - closing.len()))
}

fn relative_path(target: &str) -> Option<&str> {
    let path = target.split(['?', '#']).next()?;
    (!path.is_empty()
        && !path.starts_with('/')
        && !path.contains(['\\', ':', '<', '>'])
        && !path.chars().any(char::is_control)
        && !path.split('/').any(encoded_path_syntax))
    .then_some(path)
}

fn encoded_path_syntax(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    let reserved_separator = |part: &[u8]| {
        [b"%00", b"%2f", b"%5c"]
            .iter()
            .any(|syntax| part.eq_ignore_ascii_case(*syntax))
    };
    let encoded_dot = |part: &[u8]| part.eq_ignore_ascii_case(b"%2e");
    bytes.windows(3).any(reserved_separator)
        || encoded_dot(bytes)
        || [bytes.strip_prefix(b"."), bytes.strip_suffix(b".")]
            .into_iter()
            .flatten()
            .any(encoded_dot)
        || (bytes.len() == 6 && bytes.chunks(3).all(encoded_dot))
}
