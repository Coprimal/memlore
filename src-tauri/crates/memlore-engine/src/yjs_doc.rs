//! Build TipTap-compatible Yjs full-state updates for imported and seeded entries.
//!
//! TipTap binds to XmlFragment `"default"`. Paragraphs are `XmlElement("paragraph")`
//! with an `XmlText` child; inline images are sibling `XmlElement("image")` nodes
//! with attributes `data-media-id` and `src` (empty string — the editor resolves
//! media via id).
//!
//! **Do not** use `get_or_insert_text("content")` — that shape is for sync test
//! helpers only and will render a blank editor.

use std::collections::HashMap;
use std::sync::Arc;

use yrs::types::xml::XmlIn;
use yrs::{Doc, ReadTxn, StateVector, Transact, XmlElementPrelim, XmlFragment, XmlTextPrelim};

/// Max grapheme-ish length for `preview_text` (char count, not bytes).
const PREVIEW_MAX_CHARS: usize = 200;

/// Ceiling on text read back from a doc; past it the caller keeps its own.
const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;

/// Encode paragraphs + optional inline media into a TipTap Yjs blob.
///
/// # Document layout
/// - All `paragraphs` are inserted in order as sibling elements under fragment
///   `"default"`.
/// - If `inline_media_ids` is non-empty and there is at least one paragraph, the
///   **first** media node is inserted immediately after the first paragraph;
///   remaining media nodes are appended after the last paragraph.
/// - If there are no paragraphs, all media nodes are appended in order.
///
/// Each media tuple is `(media_id, node_name)` — `node_name` is usually `"image"`.
///
/// Returns `(yjs_update_v1, content_text, preview_text)` where:
/// - `content_text` = paragraphs joined with `\n`, then overall-trimmed
/// - `preview_text` = first [`PREVIEW_MAX_CHARS`] chars of `content_text`
pub fn build_entry_yjs(
    paragraphs: &[&str],
    inline_media_ids: &[(&str /* media_id */, &str /* node name */)],
) -> (
    Vec<u8>,
    String, /* content_text */
    String, /* preview_text */
) {
    let content_text = paragraphs.join("\n").trim().to_string();
    let preview_text: String = content_text.chars().take(PREVIEW_MAX_CHARS).collect();

    let doc = Doc::new();
    let fragment = doc.get_or_insert_xml_fragment("default");

    {
        let mut txn = doc.transact_mut();
        let mut media = inline_media_ids.iter();

        if paragraphs.is_empty() {
            for (media_id, node_name) in media {
                push_media_node(&fragment, &mut txn, node_name, media_id);
            }
        } else {
            for (i, para) in paragraphs.iter().enumerate() {
                let prelim =
                    XmlElementPrelim::new("paragraph", [XmlIn::from(XmlTextPrelim::new(*para))]);
                fragment.push_back(&mut txn, prelim);

                // First image goes after the first paragraph.
                if i == 0 {
                    if let Some((media_id, node_name)) = media.next() {
                        push_media_node(&fragment, &mut txn, node_name, media_id);
                    }
                }
            }
            // Remaining images after all paragraphs.
            for (media_id, node_name) in media {
                push_media_node(&fragment, &mut txn, node_name, media_id);
            }
        }
    }

    let bytes = doc
        .transact()
        .encode_state_as_update_v1(&StateVector::default());

    (bytes, content_text, preview_text)
}

fn push_media_node(
    fragment: &yrs::XmlFragmentRef,
    txn: &mut yrs::TransactionMut<'_>,
    node_name: &str,
    media_id: &str,
) {
    let mut attributes = HashMap::new();
    attributes.insert(Arc::from("data-media-id"), media_id.to_string());
    // TipTap Image expects `src`; empty string — runtime resolves via data-media-id.
    attributes.insert(Arc::from("src"), String::new());
    let prelim = XmlElementPrelim {
        tag: Arc::from(node_name),
        attributes,
        children: Vec::new(),
    };
    fragment.push_back(txn, prelim);
}

/// Plain text of a TipTap Yjs blob: `(content_text, preview_text)`, or `None`
/// when the bytes do not decode.
///
/// Mirrors `extractPlainText` in `src/lib/yjs.ts` byte for byte, so a merge
/// point that re-derives the text agrees with what the editor saves. That
/// includes its quirks: `XmlText` keeps its formatting tags (`get_string`,
/// like `Y.XmlText.toString()`), and only all-lowercase block names
/// (`paragraph`, `heading`, `blockquote`) end with a newline, because the TS
/// side lowercases the node name before checking a camelCase set.
pub fn extract_entry_text(yjs_doc: &[u8]) -> Option<(String, String)> {
    use yrs::types::xml::XmlOut;
    use yrs::updates::decoder::Decode;
    use yrs::{Any, Update, Xml};

    /// Deeper than any editor document; a hostile blob nested past this
    /// would otherwise overflow the stack, so the caller keeps its own text.
    const MAX_DEPTH: usize = 256;

    // Everything is written into one buffer, so `MAX_TEXT_BYTES` bounds the
    // whole document, not each node.
    fn element_text(
        el: &yrs::XmlElementRef,
        txn: &impl ReadTxn,
        depth: usize,
        out: &mut String,
    ) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        let tag = el.tag().to_lowercase();
        if tag == "mention" {
            // A plain value only: stringifying a shared type would recurse
            // into it with no depth limit.
            if let Some(yrs::Out::Any(label)) = el.get_attribute(txn, "label") {
                if !matches!(label, Any::Null | Any::Undefined) {
                    out.push_str(&js_string(&label));
                }
            }
            return within_budget(out);
        }
        for child in el.children(txn) {
            match child {
                XmlOut::Text(text) => xml_text_string(&text, txn, out)?,
                XmlOut::Element(child) => element_text(&child, txn, depth + 1, out)?,
                XmlOut::Fragment(_) => {}
            }
        }
        if matches!(tag.as_str(), "paragraph" | "heading" | "blockquote") {
            out.push('\n');
        }
        Some(())
    }

    let update = Update::decode_v1(yjs_doc).ok()?;
    let doc = Doc::new();
    doc.transact_mut().apply_update(update).ok()?;
    let txn = doc.transact();
    // Only a TipTap doc has an XmlFragment root; anything else (e.g. a plain
    // `Text` root) has no editor text to read, so the caller keeps its own.
    let fragment = txn.get_xml_fragment("default")?;
    if fragment.len(&txn) as usize != fragment.children(&txn).count() {
        return None;
    }
    let mut text = String::new();
    for child in fragment.children(&txn) {
        match child {
            XmlOut::Text(t) => xml_text_string(&t, &txn, &mut text)?,
            XmlOut::Element(el) => element_text(&el, &txn, 1, &mut text)?,
            XmlOut::Fragment(_) => {}
        }
    }
    // JS `trim()`: Rust's whitespace set plus U+FEFF, minus U+0085.
    let content_text = text
        .trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
        .to_string();
    let preview_text = content_text.chars().take(PREVIEW_MAX_CHARS).collect();
    Some((content_text, preview_text))
}

/// Every non-empty string `data-media-id` in a TipTap Yjs blob, or `None`
/// when the bytes do not decode or nest past the depth limit. Mirrors
/// `extractMediaIdsFromYDoc` in `src/lib/yjs.ts`.
pub fn extract_inline_media_ids(yjs_doc: &[u8]) -> Option<std::collections::BTreeSet<String>> {
    use yrs::types::xml::XmlOut;
    use yrs::updates::decoder::Decode;
    use yrs::{Any, Out, Update, Xml};

    const MAX_DEPTH: usize = 256;

    fn collect(
        children: impl Iterator<Item = XmlOut>,
        txn: &impl ReadTxn,
        depth: usize,
        ids: &mut std::collections::BTreeSet<String>,
    ) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        for child in children {
            if let XmlOut::Element(el) = child {
                if let Some(Out::Any(Any::String(id))) = el.get_attribute(txn, "data-media-id") {
                    if !id.is_empty() {
                        ids.insert(id.to_string());
                    }
                }
                collect(el.children(txn), txn, depth + 1, ids)?;
            }
        }
        Some(())
    }

    let update = Update::decode_v1(yjs_doc).ok()?;
    let doc = Doc::new();
    doc.transact_mut().apply_update(update).ok()?;
    let txn = doc.transact();
    let mut ids = std::collections::BTreeSet::new();
    if let Some(fragment) = txn.get_xml_fragment("default") {
        collect(fragment.children(&txn), &txn, 1, &mut ids)?;
    }
    Some(ids)
}

/// A normalised dump of a TipTap Yjs blob's structure (node names, element
/// attributes, text runs with their marks), or `None` when the bytes do not
/// decode, have no XmlFragment root, or pass the depth or size limit. Two
/// docs with the same dump show the same document, whatever their client
/// ids. Deterministic: attribute keys and marks are sorted, adjacent runs
/// with the same marks are joined, and every string is quoted and escaped,
/// so typed text can never read as structure. Read-only.
pub fn extract_structure_dump(yjs_doc: &[u8]) -> Option<String> {
    use yrs::types::xml::XmlOut;
    use yrs::updates::decoder::Decode;
    use yrs::{Update, Xml};

    const MAX_DEPTH: usize = 256;

    fn children_dump(
        children: impl Iterator<Item = XmlOut>,
        txn: &impl ReadTxn,
        depth: usize,
        out: &mut String,
    ) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        for child in children {
            match child {
                XmlOut::Text(text) => text_dump(&text, txn, out)?,
                XmlOut::Element(el) => {
                    out.push_str(&format!("<{:?}", el.tag().as_ref()));
                    let mut attrs: Vec<(String, String)> = el
                        .attributes(txn)
                        .map(|(key, value)| Some((key.to_string(), out_dump(&value)?)))
                        .collect::<Option<_>>()?;
                    attrs.sort();
                    for (key, value) in &attrs {
                        out.push_str(&format!(" {key:?}={value}"));
                    }
                    out.push('>');
                    children_dump(el.children(txn), txn, depth + 1, out)?;
                    out.push_str("</>");
                }
                XmlOut::Fragment(_) => out.push_str("<fragment/>"),
            }
            within_budget(out)?;
        }
        Some(())
    }

    let update = Update::decode_v1(yjs_doc).ok()?;
    let doc = Doc::new();
    doc.transact_mut().apply_update(update).ok()?;
    let txn = doc.transact();
    let fragment = txn.get_xml_fragment("default")?;
    if fragment.len(&txn) as usize != fragment.children(&txn).count() {
        return None;
    }
    let mut out = String::new();
    children_dump(fragment.children(&txn), &txn, 1, &mut out)?;
    Some(out)
}

/// A text node's runs for [`extract_structure_dump`]: each `[marks]"text"`,
/// adjacent runs with the same marks joined (yrs splits a run at every
/// format item, even one that changes nothing).
fn text_dump(text: &yrs::XmlTextRef, txn: &impl ReadTxn, out: &mut String) -> Option<()> {
    use yrs::types::text::YChange;
    use yrs::{Any, Out, Text};

    fn flush(pending: &mut Option<(String, String)>, out: &mut String) {
        if let Some((marks, text)) = pending.take() {
            out.push_str(&format!("[{marks}]{text:?}"));
        }
    }

    let mut pending: Option<(String, String)> = None;
    for delta in text.diff(txn, YChange::identity) {
        let mut marks: Vec<(String, String)> = delta
            .attributes
            .iter()
            .flat_map(|attrs| attrs.iter())
            .filter(|(_, value)| !matches!(value, Any::Null | Any::Undefined))
            .map(|(name, value)| Some((name.to_string(), any_dump(value, 0)?)))
            .collect::<Option<_>>()?;
        marks.sort();
        let marks = marks
            .iter()
            .map(|(name, value)| format!("{name:?}={value}"))
            .collect::<Vec<_>>()
            .join(",");
        match &delta.insert {
            Out::Any(Any::String(s)) => match &mut pending {
                Some((last, text)) if *last == marks => text.push_str(s),
                _ => {
                    flush(&mut pending, out);
                    pending = Some((marks, s.to_string()));
                }
            },
            // An embed never joins a run; a shared type is not recursed into.
            insert => {
                flush(&mut pending, out);
                let embed = match insert {
                    Out::Any(any) => any_dump(any, 0)?,
                    _ => "<shared>".into(),
                };
                out.push_str(&format!("[{marks}]#{embed}"));
            }
        }
        let pending_len = pending.as_ref().map_or(0, |(m, t)| m.len() + t.len());
        (out.len() + pending_len <= MAX_TEXT_BYTES).then_some(())?;
    }
    flush(&mut pending, out);
    within_budget(out)
}

/// An attribute value for [`extract_structure_dump`]; a shared type is a
/// fixed marker, never recursed into.
fn out_dump(value: &yrs::Out) -> Option<String> {
    match value {
        yrs::Out::Any(any) => any_dump(any, 0),
        _ => Some("<shared>".into()),
    }
}

/// A value, typed and with map keys sorted; `None` past 32 levels.
fn any_dump(value: &yrs::Any, depth: usize) -> Option<String> {
    use yrs::Any;
    if depth > 32 {
        return None;
    }
    Some(match value {
        Any::Null => "null".into(),
        Any::Undefined => "undefined".into(),
        Any::Bool(b) => b.to_string(),
        Any::Number(n) => format!("n{n}"),
        Any::BigInt(n) => format!("i{n}"),
        Any::String(s) => format!("{:?}", s.as_ref()),
        Any::Buffer(bytes) => format!("b{bytes:?}"),
        Any::Array(items) => {
            let items = items
                .iter()
                .map(|item| any_dump(item, depth + 1))
                .collect::<Option<Vec<_>>>()?;
            format!("[{}]", items.join(","))
        }
        Any::Map(map) => {
            let mut entries = map
                .iter()
                .map(|(k, v)| Some(format!("{k:?}:{}", any_dump(v, depth + 1)?)))
                .collect::<Option<Vec<_>>>()?;
            entries.sort();
            format!("{{{}}}", entries.join(","))
        }
    })
}

fn decode_update(yjs_doc: &[u8]) -> Result<yrs::Update, String> {
    use yrs::updates::decoder::Decode;

    yrs::Update::decode_v1(yjs_doc).map_err(|e| format!("decode document: {e}"))
}

fn load_doc(update: yrs::Update) -> Result<Doc, String> {
    let doc = Doc::new();
    doc.transact_mut()
        .apply_update(update)
        .map_err(|e| format!("apply document: {e}"))?;
    Ok(doc)
}

/// Looks at the blocks of a document while yrs decodes them. What its marks can
/// cost: how many different ones there are, and how many pieces they can cut its
/// texts into. And whether it is written in a way that no editor of ours does.
struct BlockInspector<'a> {
    decoder: yrs::updates::decoder::DecoderV1<'a>,
    /// Content kind of the block that is being decoded.
    kind: u8,
    marks: std::collections::HashSet<Arc<str>>,
    pieces: usize,
    clients: std::collections::HashSet<yrs::block::ClientID>,
    refused: Option<&'static str>,
}

type Decoded<T> = Result<T, yrs::encoding::read::Error>;

impl yrs::encoding::read::Read for BlockInspector<'_> {
    fn read_exact(&mut self, len: usize) -> Decoded<&[u8]> {
        self.decoder.read_exact(len)
    }
}

impl yrs::updates::decoder::Decoder for BlockInspector<'_> {
    fn read_info(&mut self) -> Decoded<u8> {
        use yrs::block::{
            BLOCK_ITEM_DOC_REF_NUMBER, BLOCK_ITEM_EMBED_REF_NUMBER, BLOCK_ITEM_FORMAT_REF_NUMBER,
            BLOCK_ITEM_JSON_REF_NUMBER, BLOCK_ITEM_MOVE_REF_NUMBER, BLOCK_ITEM_TYPE_REF_NUMBER,
        };
        let info = self.decoder.read_info()?;
        // The upper bits say which fields follow.
        self.kind = info & 0b1111;
        // A text goes on in one piece up to a mark or an embed.
        if matches!(
            self.kind,
            BLOCK_ITEM_EMBED_REF_NUMBER | BLOCK_ITEM_FORMAT_REF_NUMBER | BLOCK_ITEM_TYPE_REF_NUMBER
        ) {
            self.pieces += 1;
        }
        // yrs does not encode the first of them as it decoded it.
        if matches!(
            self.kind,
            BLOCK_ITEM_JSON_REF_NUMBER | BLOCK_ITEM_DOC_REF_NUMBER | BLOCK_ITEM_MOVE_REF_NUMBER
        ) {
            self.refused = Some("a kind of content that no entry has");
        }
        Ok(info)
    }

    fn read_key(&mut self) -> Decoded<Arc<str>> {
        let key = self.decoder.read_key()?;
        if self.kind == yrs::block::BLOCK_ITEM_FORMAT_REF_NUMBER {
            self.marks.insert(key.clone());
        }
        Ok(key)
    }

    /// Called for each section of blocks, not for the delete set. yrs writes one
    /// section per client: of several it would make one whose blocks have other
    /// ids, hence other parents.
    fn read_client(&mut self) -> Decoded<yrs::block::ClientID> {
        let client = self.decoder.read_client()?;
        if !self.clients.insert(client) {
            self.refused = Some("a client has several sections of blocks");
        }
        Ok(client)
    }

    fn reset_ds_cur_val(&mut self) {
        self.decoder.reset_ds_cur_val()
    }
    fn read_ds_clock(&mut self) -> Decoded<u32> {
        self.decoder.read_ds_clock()
    }
    fn read_ds_len(&mut self) -> Decoded<u32> {
        self.decoder.read_ds_len()
    }
    fn read_left_id(&mut self) -> Decoded<yrs::ID> {
        self.decoder.read_left_id()
    }
    fn read_right_id(&mut self) -> Decoded<yrs::ID> {
        self.decoder.read_right_id()
    }
    fn read_parent_info(&mut self) -> Decoded<bool> {
        self.decoder.read_parent_info()
    }
    fn read_type_ref(&mut self) -> Decoded<u8> {
        self.decoder.read_type_ref()
    }
    fn read_len(&mut self) -> Decoded<u32> {
        self.decoder.read_len()
    }
    fn read_any(&mut self) -> Decoded<yrs::Any> {
        self.decoder.read_any()
    }
    fn read_json(&mut self) -> Decoded<yrs::Any> {
        self.decoder.read_json()
    }
    fn read_to_end(&mut self) -> Decoded<&[u8]> {
        self.decoder.read_to_end()
    }
}

/// [`decode_update`], and `Err` for what [`BlockInspector`] refuses, or when the
/// marks could take more memory than the document is worth. For every piece of a text yrs copies all marks that are on
/// there, and so does [`replace_entry_body`], as blocks of the new document.
fn decode_inspected(yjs_doc: &[u8]) -> Result<yrs::Update, String> {
    use yrs::updates::decoder::Decode;

    /// The editor has about ten marks, so an entry gets here with some 100 000
    /// pieces of text. At a block each, the copy stays in the hundreds of MB.
    const MAX_MARK_COPIES: usize = 1_000_000;

    let mut inspector = BlockInspector {
        decoder: yjs_doc.into(),
        kind: 0,
        marks: Default::default(),
        pieces: 0,
        clients: Default::default(),
        refused: None,
    };
    let update = yrs::Update::decode(&mut inspector);
    if let Some(reason) = inspector.refused {
        return Err(reason.into());
    }
    let update = update.map_err(|e| format!("decode document: {e}"))?;
    if inspector.marks.len().saturating_mul(inspector.pieces) > MAX_MARK_COPIES {
        return Err("too many marks".into());
    }
    Ok(update)
}

/// `Err` when `yjs_doc` does not load whole, is not written as our editors write
/// one ([`BlockInspector`]), has too many marks, or nests deeper
/// than 256 levels in any root, or when its body (the `default` fragment) is
/// none that [`replace_entry_body`] can copy or remove: a nested fragment, a
/// node that is not XML, or a shared type as an attribute or inside a text. A
/// document without a body passes.
///
/// yrs removes a node with a call per level, and a deep one overflows the stack,
/// which aborts the app. So this goes level by level instead, and leaves out the
/// document's own deletions, which yrs would apply while it loads: what they
/// delete has to pass too. A document that refers to blocks it lacks is refused,
/// for yrs sets those that depend on them aside, where nothing sees them until
/// another document brings what is missing.
pub fn check_entry_body(yjs_doc: &[u8]) -> Result<(), String> {
    use yrs::branch::{Branch, BranchPtr};
    use yrs::types::text::YChange;
    use yrs::types::xml::XmlOut;
    use yrs::updates::encoder::Encode;
    use yrs::{Map, MapRef, Out, Text, TextRef, Xml};

    /// Deeper than any editor document.
    const MAX_DEPTH: usize = 256;

    fn children(of: &impl XmlFragment, txn: &impl ReadTxn) -> Result<Vec<XmlOut>, String> {
        let nodes: Vec<XmlOut> = of.children(txn).collect();
        // `children` stops at the first node that is not XML.
        if nodes.len() != of.len(txn) as usize {
            return Err("a node is not XML".into());
        }
        Ok(nodes)
    }

    fn check_attributes(node: &impl Xml, txn: &impl ReadTxn) -> Result<(), String> {
        let plain = |(_, value)| matches!(value, Out::Any(_));
        if node.attributes(txn).all(plain) {
            Ok(())
        } else {
            Err("an attribute holds a shared type".into())
        }
    }

    /// Adds the shared types right inside `of` to `below`. Whatever type a
    /// branch says it is, it can hold both keys and a sequence, and seen as a
    /// text it shows every type in the latter.
    fn add_nested(
        of: BranchPtr,
        txn: &impl ReadTxn,
        below: &mut Vec<BranchPtr>,
    ) -> Result<(), String> {
        let mut add = |value: &Out| below.extend(value.try_branch().map(BranchPtr::from));
        let map = MapRef::from(of);
        for key in map.keys(txn) {
            // yrs's iterators over values make a call for each such key.
            let value = map.get(txn, key).ok_or("a key has no value")?;
            add(&value);
        }
        for run in TextRef::from(of).diff(txn, YChange::identity) {
            add(&run.insert);
        }
        Ok(())
    }

    let update = decode_inspected(yjs_doc)?;
    // An update ends with its delete set. 0 is an empty one.
    let mut blocks = update.encode_v1();
    blocks.truncate(blocks.len() - update.delete_set().encode_v1().len());
    blocks.push(0);
    let without_deletions = decode_update(&blocks)?;
    // What passes is `yjs_doc`, so what is checked has to be the same blocks.
    if without_deletions.insertions(true) != update.insertions(true) {
        return Err("the document has other blocks once encoded again".into());
    }
    let doc = load_doc(without_deletions)?;

    let txn = doc.transact();
    let state = txn.state_vector();
    let deletes_unknown = update
        .delete_set()
        .iter()
        .any(|(client, ranges)| ranges.iter().any(|range| range.end > state.get(client)));
    if txn.has_missing_updates() || deletes_unknown {
        return Err("the document lacks blocks it refers to".into());
    }

    let mut level: Vec<BranchPtr> = txn
        .root_refs()
        .filter_map(|(_, root)| root.try_branch().map(|root: &Branch| root.into()))
        .collect();
    // The roots are above the first level.
    for _ in 0..=MAX_DEPTH {
        let mut below = Vec::new();
        for branch in level {
            add_nested(branch, &txn, &mut below)?;
        }
        level = below;
    }
    if !level.is_empty() {
        return Err(format!("nested deeper than {MAX_DEPTH} levels"));
    }

    let Some(body) = txn.get_xml_fragment("default") else {
        return Ok(());
    };
    let mut level = children(&body, &txn)?;
    while !level.is_empty() {
        let mut below = Vec::new();
        for node in &level {
            match node {
                XmlOut::Text(text) => {
                    check_attributes(text, &txn)?;
                    let runs = text.diff(&txn, YChange::identity);
                    if runs.iter().any(|run| !matches!(run.insert, Out::Any(_))) {
                        return Err("a text holds a shared type".into());
                    }
                }
                XmlOut::Element(el) => {
                    check_attributes(el, &txn)?;
                    below.extend(children(el, &txn)?);
                }
                XmlOut::Fragment(_) => return Err("a fragment is nested in the body".into()),
            }
        }
        level = below;
    }
    Ok(())
}

/// The full state of `stored` after an edit that replaces its whole body (the
/// `default` fragment) with a copy of `source`'s. The result descends from
/// `stored`, so a peer that holds `stored` ends with the new body alone, where
/// the document `source` itself would add a second one beside the old.
///
/// `Err` when either document fails [`check_entry_body`]. Other roots of
/// `source` (an Apple Journal import's provenance) are not copied.
pub fn replace_entry_body(stored: &[u8], source: &[u8]) -> Result<Vec<u8>, String> {
    use yrs::branch::BranchPtr;
    use yrs::types::text::YChange;
    use yrs::types::xml::XmlOut;
    use yrs::types::Delta;
    use yrs::{Out, Text, TextRef, TransactionMut, Xml};

    fn copy_attributes(
        from: &impl Xml,
        from_txn: &impl ReadTxn,
        to: &impl Xml,
        txn: &mut TransactionMut<'_>,
    ) {
        for (key, value) in from.attributes(from_txn) {
            // `check_entry_body` refused every other kind.
            if let Out::Any(value) = value {
                to.insert_attribute(txn, key, value);
            }
        }
    }

    /// Puts copies of `from`'s children before those of `to`. Returns how many.
    ///
    /// yrs finds an index from the first sibling on, so an insert per child
    /// takes a time that grows with their square, and at index 0 it lets the
    /// client ids decide on which side of the old nodes a new one goes. Seen as
    /// a text, the siblings take all of them in one pass, in order.
    fn copy_children(
        from: &impl XmlFragment,
        from_txn: &impl ReadTxn,
        to: &impl XmlFragment,
        txn: &mut TransactionMut<'_>,
    ) -> u32 {
        let nodes: Vec<XmlOut> = from.children(from_txn).collect();
        let empty_copies = nodes.iter().map(|node| {
            let copy = match node {
                XmlOut::Element(el) => XmlElementPrelim::empty(el.tag().clone()).into(),
                _ => XmlIn::from(XmlTextPrelim::new("")),
            };
            Delta::Inserted(copy, None)
        });
        TextRef::from(BranchPtr::from(to.as_ref())).apply_delta(txn, empty_copies);
        let copies: Vec<XmlOut> = to.children(&*txn).take(nodes.len()).collect();
        for pair in nodes.iter().zip(&copies) {
            match pair {
                (XmlOut::Text(text), XmlOut::Text(copy)) => {
                    let runs = text.diff(from_txn, YChange::identity);
                    let runs = runs.into_iter().filter_map(|run| match run.insert {
                        Out::Any(insert) => Some(Delta::Inserted(insert, run.attributes)),
                        _ => None,
                    });
                    copy.apply_delta(txn, runs);
                    copy_attributes(text, from_txn, copy, txn);
                }
                (XmlOut::Element(el), XmlOut::Element(copy)) => {
                    copy_attributes(el, from_txn, copy, txn);
                    copy_children(el, from_txn, copy, txn);
                }
                _ => {}
            }
        }
        nodes.len() as u32
    }

    check_entry_body(source)?;
    check_entry_body(stored)?;
    let source = load_doc(decode_update(source)?)?;
    let doc = load_doc(decode_update(stored)?)?;
    let body = doc.get_or_insert_xml_fragment("default");
    {
        let source_txn = source.transact();
        let mut txn = doc.transact_mut();
        let old_len = body.len(&txn);
        // An entry without a body has no fragment.
        let new_len = source_txn
            .get_xml_fragment("default")
            .map_or(0, |from| copy_children(&from, &source_txn, &body, &mut txn));
        if old_len > 0 {
            body.remove_range(&mut txn, new_len, old_len);
        }
    }
    // After the commit, which drops the content of what was removed.
    let state = doc
        .transact()
        .encode_state_as_update_v1(&StateVector::default());
    Ok(state)
}

/// `None` once the text read back from a doc passes [`MAX_TEXT_BYTES`].
fn within_budget(out: &str) -> Option<()> {
    (out.len() <= MAX_TEXT_BYTES).then_some(())
}

/// `Y.XmlText.toString()` appended to `out`: each run wrapped in its marks as
/// tags, mark names and attribute keys sorted (yrs `get_string` keeps HashMap
/// order, so a link would come out in a different shape on every run).
fn xml_text_string(text: &yrs::XmlTextRef, txn: &impl ReadTxn, out: &mut String) -> Option<()> {
    use yrs::types::text::YChange;
    use yrs::{Any, Out, Text};

    for delta in text.diff(txn, YChange::identity) {
        let mut marks: Vec<(String, Vec<(String, String)>)> = delta
            .attributes
            .iter()
            .flat_map(|attrs| attrs.iter())
            .filter(|(_, value)| !matches!(value, Any::Null | Any::Undefined))
            .map(|(name, value)| {
                // `for…in` over a mark's value: an object lists its keys, a
                // `true` flag (bold, italic) lists none.
                let mut attrs: Vec<(String, String)> = match value {
                    Any::Map(map) => map.iter().map(|(k, v)| (k.clone(), js_string(v))).collect(),
                    _ => Vec::new(),
                };
                attrs.sort();
                (name.to_string(), attrs)
            })
            .collect();
        marks.sort();
        for (name, attrs) in &marks {
            out.push('<');
            out.push_str(name);
            for (key, value) in attrs {
                out.push_str(&format!(" {key}=\"{value}\""));
            }
            out.push('>');
        }
        // A shared-type embed is skipped: stringifying it would recurse into
        // it with no depth limit, and the editor never puts one in text.
        if let Out::Any(any) = &delta.insert {
            out.push_str(&js_string(any));
        }
        for (name, _) in marks.iter().rev() {
            out.push_str(&format!("</{name}>"));
        }
        // Every run repeats its tags, so a blob that toggles many marks per
        // run would grow the text far past its own size.
        within_budget(out)?;
    }
    Some(())
}

/// A value as JS template-literal interpolation prints it.
fn js_string(value: &yrs::Any) -> String {
    js_string_at(value, 0)
}

fn js_string_at(value: &yrs::Any, depth: usize) -> String {
    use yrs::Any;
    match value {
        Any::Null => "null".into(),
        Any::Undefined => "undefined".into(),
        Any::Bool(b) => b.to_string(),
        Any::Number(n) => n.to_string(),
        Any::BigInt(n) => n.to_string(),
        Any::String(s) => s.to_string(),
        // `join` prints null and undefined items as empty.
        Any::Array(_) if depth >= 32 => String::new(),
        Any::Array(items) => items
            .iter()
            .map(|item| match item {
                Any::Null | Any::Undefined => String::new(),
                item => js_string_at(item, depth + 1),
            })
            .collect::<Vec<_>>()
            .join(","),
        Any::Buffer(bytes) => bytes
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(","),
        Any::Map(_) => "[object Object]".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yrs::types::xml::XmlOut;
    use yrs::updates::decoder::Decode;
    use yrs::{Any, GetString, Out, ReadTxn, Update, Xml};

    fn apply_update(bytes: &[u8]) -> Doc {
        let update = Update::decode_v1(bytes).expect("decode yjs update v1");
        let doc = Doc::new();
        {
            let mut txn = doc.transact_mut();
            txn.apply_update(update).expect("apply update");
        }
        doc
    }

    fn attr_string(elem: &yrs::XmlElementRef, txn: &impl ReadTxn, name: &str) -> Option<String> {
        match elem.get_attribute(txn, name)? {
            Out::Any(Any::String(s)) => Some(s.to_string()),
            other => Some(other.to_string(txn)),
        }
    }

    fn paragraph_text(elem: &yrs::XmlElementRef, txn: &impl ReadTxn) -> String {
        let mut out = String::new();
        for child in elem.children(txn) {
            if let XmlOut::Text(text) = child {
                out.push_str(&text.get_string(txn));
            }
        }
        out
    }

    #[test]
    fn encode_paragraphs_only_roundtrips_fragment_shape() {
        let paras = ["Hello world", "Second line"];
        let (bytes, content_text, preview_text) = build_entry_yjs(&paras, &[]);

        assert!(!bytes.is_empty());
        assert_eq!(content_text, "Hello world\nSecond line");
        assert_eq!(preview_text, content_text);

        let doc = apply_update(&bytes);
        let fragment = doc.get_or_insert_xml_fragment("default");
        let txn = doc.transact();

        assert_eq!(fragment.len(&txn), 2, "two paragraph siblings");

        let children: Vec<XmlOut> = fragment.children(&txn).collect();
        assert_eq!(children.len(), 2);

        match &children[0] {
            XmlOut::Element(el) => {
                assert_eq!(el.tag().as_ref(), "paragraph");
                assert_eq!(paragraph_text(el, &txn), "Hello world");
            }
            other => panic!("expected paragraph element, got {other:?}"),
        }
        match &children[1] {
            XmlOut::Element(el) => {
                assert_eq!(el.tag().as_ref(), "paragraph");
                assert_eq!(paragraph_text(el, &txn), "Second line");
            }
            other => panic!("expected paragraph element, got {other:?}"),
        }
    }

    #[test]
    fn encode_with_image_sets_data_media_id() {
        let media_id = "media-uuid-abc";
        let (bytes, _, _) = build_entry_yjs(&["Caption para", "More text"], &[(media_id, "image")]);

        let doc = apply_update(&bytes);
        let fragment = doc.get_or_insert_xml_fragment("default");
        let txn = doc.transact();

        // Layout: para0, image, para1
        assert_eq!(fragment.len(&txn), 3);

        let children: Vec<XmlOut> = fragment.children(&txn).collect();
        match &children[0] {
            XmlOut::Element(el) => assert_eq!(el.tag().as_ref(), "paragraph"),
            _ => panic!("child 0 should be paragraph"),
        }
        match &children[1] {
            XmlOut::Element(el) => {
                assert_eq!(el.tag().as_ref(), "image");
                assert_eq!(
                    attr_string(el, &txn, "data-media-id").as_deref(),
                    Some(media_id)
                );
                assert_eq!(attr_string(el, &txn, "src").as_deref(), Some(""));
            }
            _ => panic!("child 1 should be image"),
        }
        match &children[2] {
            XmlOut::Element(el) => {
                assert_eq!(el.tag().as_ref(), "paragraph");
                assert_eq!(paragraph_text(el, &txn), "More text");
            }
            _ => panic!("child 2 should be paragraph"),
        }
    }

    #[test]
    fn content_text_and_preview_text_shape() {
        let long = "a".repeat(250);
        let (bytes, content_text, preview_text) =
            build_entry_yjs(&["  line one  ", long.as_str()], &[]);

        // join with `\n` then overall trim of the joined string.
        let expected = format!("  line one  \n{long}").trim().to_string();
        assert_eq!(content_text, expected);
        assert_eq!(preview_text.chars().count(), PREVIEW_MAX_CHARS);
        assert!(content_text.starts_with(&preview_text));
        assert!(!bytes.is_empty());
    }

    #[test]
    fn multiple_images_first_after_first_para_rest_at_end() {
        let (bytes, _, _) = build_entry_yjs(
            &["P1", "P2"],
            &[("m1", "image"), ("m2", "image"), ("m3", "image")],
        );
        let doc = apply_update(&bytes);
        let fragment = doc.get_or_insert_xml_fragment("default");
        let txn = doc.transact();
        // P1, m1, P2, m2, m3
        assert_eq!(fragment.len(&txn), 5);

        let tags: Vec<String> = fragment
            .children(&txn)
            .map(|c| match c {
                XmlOut::Element(el) => el.tag().to_string(),
                _ => "other".into(),
            })
            .collect();
        assert_eq!(
            tags,
            vec!["paragraph", "image", "paragraph", "image", "image"]
        );

        let children: Vec<XmlOut> = fragment.children(&txn).collect();
        if let XmlOut::Element(el) = &children[1] {
            assert_eq!(
                attr_string(el, &txn, "data-media-id").as_deref(),
                Some("m1")
            );
        }
        if let XmlOut::Element(el) = &children[3] {
            assert_eq!(
                attr_string(el, &txn, "data-media-id").as_deref(),
                Some("m2")
            );
        }
        if let XmlOut::Element(el) = &children[4] {
            assert_eq!(
                attr_string(el, &txn, "data-media-id").as_deref(),
                Some("m3")
            );
        }
    }

    #[test]
    fn media_only_without_paragraphs() {
        let (bytes, content_text, preview_text) = build_entry_yjs(&[], &[("solo-media", "image")]);
        assert_eq!(content_text, "");
        assert_eq!(preview_text, "");

        let doc = apply_update(&bytes);
        let fragment = doc.get_or_insert_xml_fragment("default");
        let txn = doc.transact();
        assert_eq!(fragment.len(&txn), 1);
        match fragment.get(&txn, 0) {
            Some(XmlOut::Element(el)) => {
                assert_eq!(el.tag().as_ref(), "image");
                assert_eq!(
                    attr_string(&el, &txn, "data-media-id").as_deref(),
                    Some("solo-media")
                );
            }
            other => panic!("expected image element, got {other:?}"),
        }
    }

    /// Fixture encoded by yjs and read by `extractPlainText` (src/lib/yjs.ts):
    /// heading, a bold run, a mention, a link (mark with attributes), marks
    /// with nested values, an empty paragraph, a nested bullet list, an image
    /// and trailing spaces. The Rust side must match exactly,
    /// or every merge would rewrite `content_text` in another shape.
    #[test]
    fn extract_entry_text_matches_the_typescript_extractor() {
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode("ASbw5cCYCgAHAQdkZWZhdWx0AwdoZWFkaW5nBwDw5cCYCgAGBADw5cCYCgELVGnDqnUgxJHhu4EoAPDlwJgKAAVsZXZlbAF3ATKH8OXAmAoAAwlwYXJhZ3JhcGgHAPDlwJgKCgYEAPDlwJgKCwRYaW4ghvDlwJgKDwRib2xkBHRydWWE8OXAmAoQBWNow6BvhvDlwJgKFARib2xkBG51bGzE8OXAmAoU8OXAmAoVByBi4bqhbiCH8OXAmAoLAwdtZW50aW9uKADw5cCYChsCaWQBdwJlMSgA8OXAmAobBWxhYmVsAXcISMO0bSBxdWGH8OXAmAobBgQA8OXAmAoeBiBuaMOpIIbw5cCYCiMEbGlua2F7ImhyZWYiOiJodHRwczovL3gudm4vYT9iPTEiLCJ0YXJnZXQiOiJfYmxhbmsiLCJyZWwiOiJub29wZW5lciBub3JlZmVycmVyIG5vZm9sbG93IiwiY2xhc3MiOm51bGx9hvDlwJgKJAZpdGFsaWMEdHJ1ZYTw5cCYCiUEc2l0ZYbw5cCYCikEbGluawRudWxshvDlwJgKKgZpdGFsaWMEbnVsbITw5cCYCisDIG49hvDlwJgKLgRjb2RlBHRydWWG8OXAmAovCXRleHRTdHlsZRx7ImNvbG9yIjoiI2YwMCIsInNpemUiOjEyLjV9hPDlwJgKMAEyhvDlwJgKMQRjb2RlBG51bGyG8OXAmAoyCXRleHRTdHlsZQRudWxsh/DlwJgKCgMJcGFyYWdyYXBoh/DlwJgKNAMKYnVsbGV0TGlzdAcA8OXAmAo1AwhsaXN0SXRlbQcA8OXAmAo2AwlwYXJhZ3JhcGgHAPDlwJgKNwYEAPDlwJgKOAVt4buZdIfw5cCYCjUDBWltYWdlKADw5cCYCjwNZGF0YS1tZWRpYS1pZAF3Am0xh/DlwJgKPAMJcGFyYWdyYXBoBwDw5cCYCj4GBADw5cCYCj8IY3Xhu5FpICAA")
            .unwrap();
        let (content, preview) = extract_entry_text(&bytes).expect("decodes");
        assert_eq!(
            content,
            "Tiêu đề\nXin <bold>chào bạn </bold>Hôm qua nhé <italic><link class=\"null\" href=\"https://x.vn/a?b=1\" rel=\"noopener noreferrer nofollow\" target=\"_blank\">site</link></italic> n=<code><textStyle color=\"#f00\" size=\"12.5\">2</textStyle></code>\n\nmột\ncuối"
        );
        assert_eq!(
            preview,
            content.chars().take(PREVIEW_MAX_CHARS).collect::<String>()
        );
    }

    #[test]
    fn extract_entry_text_gives_up_past_the_depth_cap() {
        let nested = |levels: usize| {
            let mut node =
                XmlElementPrelim::new("paragraph", [XmlIn::from(XmlTextPrelim::new("x"))]);
            for _ in 0..levels {
                node = XmlElementPrelim::new("blockquote", [XmlIn::from(node)]);
            }
            let doc = Doc::new();
            doc.get_or_insert_xml_fragment("default")
                .push_back(&mut doc.transact_mut(), node);
            let bytes = doc
                .transact()
                .encode_state_as_update_v1(&StateVector::default());
            bytes
        };
        assert!(extract_entry_text(&nested(10)).is_some());
        assert!(extract_entry_text(&nested(300)).is_none());
    }

    #[test]
    fn extract_entry_text_gives_up_past_the_size_budget() {
        let chunk = "a".repeat(MAX_TEXT_BYTES / 4);
        let paragraphs = [chunk.as_str(); 5];
        let (bytes, _, _) = build_entry_yjs(&paragraphs, &[]);
        assert!(extract_entry_text(&bytes).is_none());
        let (bytes, _, _) = build_entry_yjs(&paragraphs[..3], &[]);
        assert!(extract_entry_text(&bytes).is_some());
    }

    #[test]
    fn extract_entry_text_caps_preview_and_rejects_garbage() {
        let long = "a".repeat(PREVIEW_MAX_CHARS + 50);
        let (bytes, _, _) = build_entry_yjs(&[long.as_str()], &[]);
        let (content, preview) = extract_entry_text(&bytes).unwrap();
        assert_eq!(content, long);
        assert_eq!(preview.chars().count(), PREVIEW_MAX_CHARS);
        assert!(extract_entry_text(&[0xff, 0x00, 0x13]).is_none());

        // A plain `Text` root (sync test helpers) is not editor content.
        let doc = Doc::new();
        {
            use yrs::Text;
            doc.get_or_insert_text("default")
                .push(&mut doc.transact_mut(), "plain");
        }
        let bytes = doc
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        assert!(extract_entry_text(&bytes).is_none());
    }

    /// The dump is the same for the same document whatever its edit
    /// history (client ids, attribute insertion order, runs split by
    /// format items), and differs for any node, attribute or mark change.
    #[test]
    fn extract_structure_dump_normalises_history_only() {
        use yrs::types::Attrs;
        use yrs::Text;

        fn bold() -> Attrs {
            Attrs::from([("bold".into(), Any::Bool(true))])
        }
        fn link(href: &str) -> Attrs {
            let href = Any::from(std::collections::HashMap::from([(
                "href".to_string(),
                Any::from(href),
            )]));
            Attrs::from([("link".into(), href)])
        }
        /// "Hello" in one block: `(tag, [(attr, value)], [(start, len, marks)])`.
        fn doc(tag: &str, attrs: &[(&str, Any)], formats: &[(u32, u32, Attrs)]) -> Vec<u8> {
            let doc = Doc::new();
            let fragment = doc.get_or_insert_xml_fragment("default");
            let mut txn = doc.transact_mut();
            let block = fragment.push_back(&mut txn, XmlElementPrelim::empty(tag));
            for (key, value) in attrs {
                block.insert_attribute(&mut txn, *key, value.clone());
            }
            let text = block.push_back(&mut txn, XmlTextPrelim::new("Hello"));
            for (start, len, marks) in formats {
                text.format(&mut txn, *start, *len, marks.clone());
            }
            drop(txn);
            let blob = doc
                .transact()
                .encode_state_as_update_v1(&StateVector::default());
            blob
        }
        /// "Hello" bolded as "Hel" and "lo" by two concurrent clients: yrs
        /// reads it back as two bold runs.
        fn concurrent_bold() -> Vec<u8> {
            let base = doc("paragraph", &[], &[]);
            let (one, two) = (Doc::with_client_id(1), Doc::with_client_id(2));
            for (peer, start, len) in [(&one, 0, 3), (&two, 3, 2)] {
                let mut txn = peer.transact_mut();
                txn.apply_update(Update::decode_v1(&base).unwrap()).unwrap();
                let fragment = txn.get_xml_fragment("default").unwrap();
                let Some(XmlOut::Element(block)) = fragment.get(&txn, 0) else {
                    unreachable!()
                };
                let Some(XmlOut::Text(text)) = block.get(&txn, 0) else {
                    unreachable!()
                };
                text.format(&mut txn, start, len, bold());
            }
            let update = two
                .transact()
                .encode_state_as_update_v1(&one.transact().state_vector());
            one.transact_mut()
                .apply_update(Update::decode_v1(&update).unwrap())
                .unwrap();
            let blob = one
                .transact()
                .encode_state_as_update_v1(&StateVector::default());
            blob
        }
        let level = |n: f64| ("level", Any::Number(n));
        let align = ("textAlign", Any::from("center"));

        for (case, a, b, same) in [
            (
                "attribute order",
                doc("heading", &[level(2.0), align.clone()], &[]),
                doc("heading", &[align.clone(), level(2.0)], &[]),
                true,
            ),
            (
                "split runs",
                concurrent_bold(),
                doc("paragraph", &[], &[(0, 5, bold())]),
                true,
            ),
            (
                "node name",
                doc("heading", &[], &[]),
                doc("paragraph", &[], &[]),
                false,
            ),
            (
                "attribute value",
                doc("heading", &[level(2.0)], &[]),
                doc("heading", &[level(3.0)], &[]),
                false,
            ),
            (
                "mark",
                doc("paragraph", &[], &[(0, 5, bold())]),
                doc("paragraph", &[], &[]),
                false,
            ),
            (
                "mark attribute",
                doc("paragraph", &[], &[(0, 5, link("https://a"))]),
                doc("paragraph", &[], &[(0, 5, link("https://b"))]),
                false,
            ),
        ] {
            let (a, b) = (
                extract_structure_dump(&a).unwrap(),
                extract_structure_dump(&b).unwrap(),
            );
            assert_eq!(a == b, same, "{case}: {a} / {b}");
        }
        assert!(extract_structure_dump(&[0xff, 0x00, 0x13]).is_none());
    }

    /// The document of the golden archive's entry with headings, marks, lists,
    /// tasks and a photo.
    fn golden_rich_doc() -> Vec<u8> {
        use base64::Engine as _;
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/transfer/golden-v2.memlore.zip");
        let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
        let lines = std::io::read_to_string(archive.by_name("entries.jsonl").unwrap()).unwrap();
        let rich = lines
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .find(|entry| entry["title"] == "Along the river")
            .unwrap();
        base64::engine::general_purpose::STANDARD
            .decode(rich["yjs_doc_b64"].as_str().unwrap())
            .unwrap()
    }

    /// The replaced body is the source's, node for node, and a peer that still
    /// holds the old document ends with it too. A fresh document under an old
    /// id would show both bodies there.
    #[test]
    fn replace_entry_body_shows_the_source_once_on_every_peer() {
        use crate::sync::entry_sync::merge_yjs_full_state_updates;

        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let read = |name: &str| std::fs::read(fixtures.join(name)).unwrap();
        let sources = [
            ("golden", golden_rich_doc()),
            (
                "apple",
                read("apple-journal/expected/rich-entry.update.bin"),
            ),
            ("mobile", read("mobile-editor/append-paragraph.update.bin")),
            ("empty", vec![0, 0]),
        ];
        let (stored, _, _) = build_entry_yjs(&["Old text.", "More."], &[("old-photo", "image")]);
        for (name, source) in &sources {
            let wanted = extract_structure_dump(source).unwrap_or_default();

            let replaced = replace_entry_body(&stored, source).unwrap();

            for (holder, doc) in [
                ("here", replaced.clone()),
                (
                    "peer",
                    merge_yjs_full_state_updates(&stored, &replaced).unwrap(),
                ),
            ] {
                assert_eq!(
                    extract_structure_dump(&doc).as_deref(),
                    Some(wanted.as_str()),
                    "{name}, {holder}"
                );
            }
        }
    }

    /// The new nodes keep their order and end alone, whichever client wrote the
    /// old body: where yrs puts a node of another client depends on the ids. Many
    /// nodes side by side take no time that grows with their square.
    #[test]
    fn replace_entry_body_copies_a_long_flat_body_in_order_and_in_time() {
        const NODES: u32 = 100_000;
        let flat = |client: u64| {
            let doc = Doc::with_client_id(client);
            let fragment = doc.get_or_insert_xml_fragment("default");
            {
                let mut txn = doc.transact_mut();
                for n in (0..NODES).rev() {
                    let block = fragment.push_front(&mut txn, XmlElementPrelim::empty("p"));
                    block.insert_attribute(&mut txn, "n", i64::from(n));
                }
            }
            let update = doc
                .transact()
                .encode_state_as_update_v1(&StateVector::default());
            update
        };
        let source = flat(2);
        let wanted = extract_structure_dump(&source).unwrap();
        for old_client in [1, u64::from(u32::MAX)] {
            let stored = flat(old_client);
            let started = std::time::Instant::now();

            let replaced = replace_entry_body(&stored, &source).unwrap();

            let took = started.elapsed();
            assert!(took.as_secs() < 20, "took {took:?}");
            assert!(
                extract_structure_dump(&replaced).as_ref() == Some(&wanted),
                "old client {old_client}: another body"
            );
        }
    }

    /// What the copy cannot reproduce is refused, never dropped in silence.
    #[test]
    fn replace_entry_body_refuses_what_it_cannot_copy() {
        use yrs::{MapPrelim, Text, TextPrelim, XmlFragmentPrelim};

        fn source(
            fill: impl FnOnce(&yrs::XmlFragmentRef, &mut yrs::TransactionMut<'_>),
        ) -> Vec<u8> {
            let doc = Doc::new();
            let fragment = doc.get_or_insert_xml_fragment("default");
            fill(&fragment, &mut doc.transact_mut());
            let update = doc
                .transact()
                .encode_state_as_update_v1(&StateVector::default());
            update
        }
        let (stored, _, _) = build_entry_yjs(&["Old text."], &[]);
        for (case, source) in [
            (
                "shared type in an attribute",
                source(|fragment, txn| {
                    let block = fragment.push_back(txn, XmlElementPrelim::empty("paragraph"));
                    block.insert_attribute(txn, "data", MapPrelim::default());
                }),
            ),
            (
                "shared type in a text",
                source(|fragment, txn| {
                    let block = fragment.push_back(txn, XmlElementPrelim::empty("paragraph"));
                    let text = block.push_back(txn, XmlTextPrelim::new("Hello"));
                    text.insert_embed(txn, 5, TextPrelim::new("inner"));
                }),
            ),
            (
                "fragment in an element",
                source(|fragment, txn| {
                    let block = fragment.push_back(txn, XmlElementPrelim::empty("paragraph"));
                    block.push_back(txn, XmlIn::Fragment(XmlFragmentPrelim::default()));
                }),
            ),
            (
                "past the depth limit",
                source(|fragment, txn| {
                    let mut block = fragment.push_back(txn, XmlElementPrelim::empty("blockquote"));
                    for _ in 0..256 {
                        block = block.push_back(txn, XmlElementPrelim::empty("blockquote"));
                    }
                }),
            ),
            ("not a document", vec![0xff, 0x00, 0x13]),
        ] {
            assert!(replace_entry_body(&stored, &source).is_err(), "{case}");
        }
    }

    /// Every element in document order: tag plus its attributes, sorted.
    fn element_attrs(doc: &Doc) -> Vec<(String, Vec<(String, String)>)> {
        fn walk(
            el: &yrs::XmlElementRef,
            txn: &impl ReadTxn,
            out: &mut Vec<(String, Vec<(String, String)>)>,
        ) {
            let mut attrs: Vec<(String, String)> = el
                .attributes(txn)
                .map(|(k, v)| (k.to_string(), v.to_string(txn)))
                .collect();
            attrs.sort();
            out.push((el.tag().to_string(), attrs));
            for child in el.children(txn) {
                if let XmlOut::Element(child) = child {
                    walk(&child, txn, out);
                }
            }
        }
        let fragment = doc.get_or_insert_xml_fragment("default");
        let txn = doc.transact();
        let mut out = Vec::new();
        for child in fragment.children(&txn) {
            if let XmlOut::Element(el) = child {
                walk(&el, &txn, &mut out);
            }
        }
        out
    }

    /// Phase 15.3 test 3: the full state the MOBILE editor saved after
    /// appending a paragraph to the desktop rich entry (frozen fixture, made
    /// by `mobile/scripts/gen-mobile-editor-fixture.ts`) merges into the
    /// original desktop document without losing any node or attribute.
    #[test]
    fn mobile_editor_update_merges_into_desktop_doc() {
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let original_bytes =
            std::fs::read(fixtures.join("apple-journal/expected/rich-entry.update.bin")).unwrap();
        let mobile_bytes =
            std::fs::read(fixtures.join("mobile-editor/append-paragraph.update.bin")).unwrap();

        let original = apply_update(&original_bytes);
        let before = element_attrs(&original);
        assert!(before.len() > 3, "fixture has a rich structure: {before:?}");
        original
            .transact_mut()
            .apply_update(Update::decode_v1(&mobile_bytes).unwrap())
            .unwrap();
        let after = element_attrs(&original);

        // Every original element, with all its attributes, in the same
        // order; then exactly one new element.
        assert_eq!(after.len(), before.len() + 1, "{after:?}");
        assert_eq!(&after[..before.len()], &before[..]);
        let fragment = original.get_or_insert_xml_fragment("default");
        let txn = original.transact();
        match fragment.children(&txn).last() {
            Some(XmlOut::Element(el)) => {
                assert_eq!(el.tag().as_ref(), "paragraph");
                assert_eq!(paragraph_text(&el, &txn), "mobile edit");
            }
            other => panic!("expected the appended paragraph last, got {other:?}"),
        }
    }
}
