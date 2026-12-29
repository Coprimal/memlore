//! Where an entry's inline media stand between the lines of its plain text,
//! for the native stand-in the phone shows until the editor is up. Read from
//! the engine's structure dump, whose strings are all quoted and escaped, so
//! typed text never reads as structure. Read-only and best effort: a media
//! node it misses only has no box in the stand-in.

/// One media node of a document.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MediaSlot {
    pub media_id: String,
    /// The node's name: `image`, `video` or `audio`.
    pub node: String,
    /// How many lines of `content_text` come before it.
    pub line: u32,
}

/// The nodes that end with a newline in `content_text`
/// (`yjs_doc::extract_entry_text`).
const LINE_NODES: [&str; 3] = ["paragraph", "heading", "blockquote"];
const MEDIA_NODES: [&str; 3] = ["image", "video", "audio"];

/// The media nodes of a `yjs_doc::extract_structure_dump`, in order.
pub(crate) fn media_slots(dump: &str) -> Vec<MediaSlot> {
    let mut slots = Vec::new();
    // The open elements' names, innermost last.
    let mut open: Vec<&str> = Vec::new();
    // `content_text` is trimmed: newlines count from its first visible character.
    let mut started = false;
    let mut line = 0;
    let mut rest = dump;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("</>") {
            let node = open.pop().unwrap_or_default();
            if started && LINE_NODES.contains(&node) {
                line += 1;
            }
            rest = after;
        } else if rest.starts_with("<\"") {
            let (header, after) = split_at_close(&rest[1..], '>');
            let (node, attributes) = literal(header).unwrap_or(("", ""));
            open.push(node);
            // A mention adds its label to the line.
            started |= node == "mention";
            if MEDIA_NODES.contains(&node) {
                let id = attributes
                    .split_once(" \"data-media-id\"=")
                    .and_then(|(_, value)| literal(value));
                if let Some((id, _)) = id.filter(|(id, _)| !id.is_empty()) {
                    slots.push(MediaSlot {
                        media_id: id.to_string(),
                        node: node.to_string(),
                        line,
                    });
                }
            }
            rest = after;
        } else if let Some(marks) = rest.strip_prefix('[') {
            // A text run: `[marks]"text"`, or `[marks]#embed`.
            let (_, after) = split_at_close(marks, ']');
            let Some((text, after)) = literal(after) else {
                rest = after;
                continue;
            };
            let mut chars = text.chars();
            while let Some(c) = chars.next() {
                let escape = if c == '\\' { chars.next() } else { None };
                match (c, escape) {
                    (_, Some('n')) => line += u32::from(started),
                    (_, Some('t' | 'r')) => {}
                    _ => started |= !c.is_whitespace(),
                }
            }
            rest = after;
        } else {
            let mut chars = rest.chars();
            chars.next();
            rest = chars.as_str();
        }
    }
    slots
}

/// The quoted string `s` starts with, still escaped and without its quotes,
/// and what follows it.
fn literal(s: &str) -> Option<(&str, &str)> {
    let body = s.strip_prefix('"')?;
    let mut escaped = false;
    for (at, c) in body.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => return Some((&body[..at], &body[at + 1..])),
            _ => {}
        }
    }
    None
}

/// `s` split at the first `close` that is outside its quoted strings, nested
/// brackets and `<shared>` markers.
fn split_at_close(s: &str, close: char) -> (&str, &str) {
    let mut depth = 0;
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        let at = s.len() - rest.len();
        if c == close && depth == 0 {
            return (&s[..at], &rest[c.len_utf8()..]);
        }
        if c == '"' {
            match literal(rest) {
                Some((_, after)) => rest = after,
                None => break,
            }
            continue;
        }
        match c {
            '[' | '{' | '<' => depth += 1,
            ']' | '}' | '>' => depth -= 1,
            _ => {}
        }
        rest = &rest[c.len_utf8()..];
    }
    (s, "")
}
