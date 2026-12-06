use crate::channel::OutboundMessage;

// Even control characters escaped inside the JSON card fit the 30 KB message limit.
const MAX_CARD_CHARS: usize = 4000;

fn push(parts: &mut Vec<OutboundMessage>, text: &str, markdown: bool) {
    parts.push(OutboundMessage {
        markdown,
        ..OutboundMessage::text(text)
    });
}

// Prefer a complete line; split an oversized line only at a Unicode scalar boundary.
fn take_chunk(text: &str, limit: usize) -> (&str, &str) {
    let Some((end, _)) = text.char_indices().nth(limit) else {
        return (text, "");
    };
    let end = text[..end].rfind('\n').map_or(end, |i| i + 1);
    text.split_at(end)
}

fn fence(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_start_matches(' ');
    let mark = *line.as_bytes().first()?;
    if !matches!(mark, b'`' | b'~') {
        return None;
    }
    let width = line.bytes().take_while(|&b| b == mark).count();
    (width >= 3).then(|| line.split_at(width))
}

pub(crate) fn split_reply(mut text: &str, limit: usize) -> Vec<OutboundMessage> {
    let limit = if limit == 0 {
        MAX_CARD_CHARS
    } else {
        limit.min(MAX_CARD_CHARS)
    };
    let mut parts = Vec::new();
    while !text.is_empty() {
        let (chunk, rest) = take_chunk(text, limit);
        if rest.is_empty() {
            push(&mut parts, text, true);
            break;
        }
        // If this boundary falls inside a code fence, move the whole block to the
        // next card, or wrap each piece with the same language and fence width.
        let mut open = None;
        let mut offset = 0;
        for line in text.split_inclusive('\n') {
            if offset >= chunk.len() {
                break;
            }
            if let Some((mark, info)) = fence(line) {
                match open {
                    None => open = Some((offset, line, mark)),
                    Some((_, _, start))
                        if mark.starts_with(start)
                            && info.trim().is_empty()
                            && offset + line.len() <= chunk.len() =>
                    {
                        open = None
                    }
                    _ => {}
                }
            }
            offset += line.len();
        }
        let Some((start, opener, mark)) = open else {
            push(&mut parts, chunk, true);
            text = rest;
            continue;
        };
        if start > 0 {
            push(&mut parts, &text[..start], true);
            text = &text[start..];
            continue;
        }
        let body = &text[opener.len()..];
        let mut body_len = 0;
        let mut block_len = text.len();
        for line in body.split_inclusive('\n') {
            if fence(line).is_some_and(|(m, info)| m.starts_with(mark) && info.trim().is_empty()) {
                block_len = opener.len() + body_len + line.len();
                break;
            }
            body_len += line.len();
        }
        let mut code = &body[..body_len];
        let room = limit.saturating_sub(opener.chars().count() + 1 + mark.len());
        if room == 0 || code.is_empty() {
            // The configured limit cannot even fit a fenced snippet. Keep its source intact.
            let mut block = &text[..block_len];
            while !block.is_empty() {
                let (part, rest) = take_chunk(block, limit);
                push(&mut parts, part, false);
                block = rest;
            }
        } else {
            while !code.is_empty() {
                let (part, rest) = take_chunk(code, room);
                let newline = if part.ends_with('\n') { "" } else { "\n" };
                push(&mut parts, &format!("{opener}{part}{newline}{mark}"), true);
                code = rest;
            }
        }
        text = &text[block_len..];
    }
    parts
}
