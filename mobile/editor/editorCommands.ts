import type { Editor, JSONContent } from '@tiptap/core'
import type { ResolvedPos } from '@tiptap/pm/model'
import { NodeSelection, TextSelection } from '@tiptap/pm/state'
import { yDocToProsemirrorJSON } from '@tiptap/y-tiptap'
import * as Y from 'yjs'

import type { SetContentPayload } from './templateBody'

/**
 * The editor commands that write what native sends: two replace the whole
 * document (with guards against wiping it), one inserts media, one dictated
 * text. Used by `EntryEditorDom.tsx`; plain so tests can bind them.
 */

/** The media kinds with a node of the same name; a `file` shows only in the strip. */
const MEDIA_NODES = ['image', 'video', 'audio'] as const

/** `insertMedia` takes a JSON array of these. */
export type InsertMediaItem = { mediaId: string; kind: (typeof MEDIA_NODES)[number] }

/**
 * A template body (desktop Editor.tsx, without its `focus()`, which would
 * raise the keyboard). Through Collaboration, so it saves like typing.
 */
export function setContentCommand(editor: Editor, arg: string): void {
  const payload = parseSetContentPayload(arg)
  if (!payload) return
  if (payload.onlyIfEmpty && !editor.isEmpty) return
  if (payload.kind === 'html') {
    // Lenient like desktop: the schema drops what it cannot hold.
    editor.commands.setContent(payload.html, { emitUpdate: true })
  } else {
    replaceWithJson(editor, payload.doc)
  }
}

/**
 * Desktop EditorPanel's restore: the version's document (its Yjs state,
 * base64) replaces the current one as an edit, so other devices' changes
 * merge, not clobber. True when it was applied; false when refused (bytes
 * that do not decode, an empty or invalid document), the entry unchanged.
 */
export function restoreVersionCommand(editor: Editor, arg: string): boolean {
  const tmp = new Y.Doc()
  try {
    Y.applyUpdate(tmp, fromBase64(arg))
    return replaceWithJson(editor, yDocToProsemirrorJSON(tmp, 'default') as JSONContent)
  } catch {
    // Bytes that do not decode: the entry stays as it is.
    return false
  } finally {
    tmp.destroy()
  }
}

/**
 * `setContent` of a JSON document, refused whole when the schema cannot hold
 * it. Without `errorOnInvalidContent`, tiptap swaps invalid JSON for an empty
 * document and the entry would be wiped. It throws before any dispatch.
 * True when the document was replaced.
 */
function replaceWithJson(editor: Editor, doc: JSONContent): boolean {
  try {
    return editor.commands.setContent(doc, { emitUpdate: true, errorOnInvalidContent: true })
  } catch {
    // Not a document of this schema: nothing is written.
    return false
  }
}

/**
 * Media nodes as the engine writes them (`push_media_node` in yjs_doc.rs): an
 * empty `src` and the id, never a URL. All in one insert, with the caret after
 * them. Returns how many were inserted; unusable items are skipped.
 */
export function insertMediaCommand(editor: Editor, arg: string): number {
  const nodes = parseMediaItems(arg).map(({ mediaId, kind }) => ({
    type: kind,
    attrs: { src: '', 'data-media-id': mediaId },
  }))
  if (nodes.length === 0) return 0
  if (!editor.commands.insertContentAt(mediaInsertPosition(editor), nodes)) return 0
  moveCaretBelowMedia(editor, nodes[nodes.length - 1].attrs['data-media-id'])
  return nodes.length
}

/**
 * The insert can leave its last node selected, and the next key press would replace that photo.
 * The caret goes into an empty line right below it, a new paragraph unless one is there: text
 * below stays as it is, and there is always a place to write. Without `focus()`, which would raise
 * the keyboard.
 */
function moveCaretBelowMedia(editor: Editor, lastId: string): void {
  const { tr, schema } = editor.state
  let below = -1
  tr.doc.descendants((node, pos) => {
    if (node.attrs['data-media-id'] === lastId) below = pos + node.nodeSize
  })
  if (below < 0) return
  const next = tr.doc.resolve(below).nodeAfter
  const isEmptyLine = next?.isTextblock && !next.type.spec.code && next.childCount === 0
  if (!isEmptyLine) tr.insert(below, schema.nodes.paragraph.create())
  editor.view.dispatch(tr.setSelection(TextSelection.create(tr.doc, below + 1)))
}

/**
 * A single position, never a range: `insertContent` at the selection replaces
 * it, and that can be a photo the user just added or tapped. After the
 * selection, or at the end when the editor has no focus; there, inside an
 * empty last paragraph, which the media then replaces.
 */
function mediaInsertPosition(editor: Editor): number {
  const { doc, selection } = editor.state
  if (editor.isFocused) return selection.to
  const last = doc.lastChild
  const emptyParagraph = last?.type.name === 'paragraph' && last.childCount === 0
  return emptyParagraph ? doc.content.size - 1 : doc.content.size
}

/**
 * Dictated text, always as plain text, after the selection: a selected range or
 * tile stays. The caret ends after it. Without `focus()`, which would raise the
 * keyboard. True when something was inserted.
 */
export function insertTextCommand(editor: Editor, arg: string): boolean {
  const piece = plainText(arg.replace(/\p{Cc}/gu, ' '))
  if (piece === '') return false
  const { doc, schema, selection, tr } = editor.state
  let pos = selection.to
  if (selection instanceof NodeSelection && isMediaNode(selection.node.type.name)) {
    // The place of `leaveSelectedMedia` (behaviour.ts), which always scrolls: change both together.
    const { paragraph } = schema.nodes
    if (selection.$to.nodeAfter?.type !== paragraph) tr.insert(pos, paragraph.create())
    pos += 1
  } else if (!selection.$to.parent.isTextblock) {
    tr.insert(doc.content.size, schema.nodes.paragraph.create())
    pos = doc.content.size + 1
  }
  const text = withSpaces(piece, tr.doc.resolve(pos))
  tr.insertText(text, pos)
  tr.setSelection(TextSelection.create(tr.doc, pos + text.length))
  if (editor.isFocused) tr.scrollIntoView()
  editor.view.dispatch(tr)
  return true
}

// --- Copied from src/lib/dictation.ts: change both sides together ---------

/** Han, kana, Thai, Lao, Khmer, Myanmar, CJK punctuation and full-width forms. */
const UNSPACED =
  '[\\p{sc=Han}\\p{sc=Thai}\\p{sc=Lao}\\p{sc=Khmer}\\p{sc=Myanmar}\\u3000-\\u30ff\\uff00-\\uff9f]'
const STARTS_UNSPACED = new RegExp(`^${UNSPACED}`, 'u')
const ENDS_UNSPACED = new RegExp(`${UNSPACED}$`, 'u')

/** The start of a block, whitespace, or an opening bracket or quote. A straight
 *  quote opens when nothing but one of these is before it. */
const NO_SPACE_AFTER = /(?:^|[\s\p{Ps}\p{Pi}\u00bf\u00a1])["']?$/u
/** The end of a block, whitespace, or closing punctuation. */
const NO_SPACE_BEFORE = /^(?:["']?(?:$|[\s\p{Pe}\p{Pf}.,;:!?\u2026]))/u

function plainText(text: string): string {
  // The recognizer adds the dots when the speaker stops within a sentence.
  return text
    .replace(/\s+/g, ' ')
    .replace(/ ?(?:\.{3}|\u2026) ?$/, '')
    .trim()
}

function withSpaces(text: string, { parent, parentOffset }: ResolvedPos): string {
  const textOf = (from: number, to: number) =>
    parent.textBetween(from, to, null, (leaf) => (leaf.type.name === 'hardBreak' ? '\n' : '\ufffc'))
  const before = textOf(0, parentOffset)
  const after = textOf(parentOffset, parent.content.size)
  const joinsBefore =
    NO_SPACE_AFTER.test(before) || ENDS_UNSPACED.test(before) || STARTS_UNSPACED.test(text)
  const joinsAfter =
    NO_SPACE_BEFORE.test(after) || STARTS_UNSPACED.test(after) || ENDS_UNSPACED.test(text)
  return `${joinsBefore ? '' : ' '}${text}${joinsAfter ? '' : ' '}`
}

// ---------------------------------------------------------------------------

/** The usable items of the `insertMedia` argument: it comes from native as any string. */
function parseMediaItems(arg: string): InsertMediaItem[] {
  let value: unknown
  try {
    value = JSON.parse(arg)
  } catch {
    return []
  }
  return Array.isArray(value) ? value.filter(isMediaItem) : []
}

function isMediaNode(name: unknown): boolean {
  return MEDIA_NODES.some((media) => media === name)
}

function isMediaItem(item: unknown): item is InsertMediaItem {
  if (typeof item !== 'object' || item === null) return false
  const { mediaId, kind } = item as Record<string, unknown>
  return typeof mediaId === 'string' && mediaId !== '' && MEDIA_NODES.some((name) => name === kind)
}

/** The `setContent` argument, checked: it comes from native as any string. */
function parseSetContentPayload(arg: string): SetContentPayload | null {
  let value: unknown
  try {
    value = JSON.parse(arg)
  } catch {
    return null
  }
  if (typeof value !== 'object' || value === null) return null
  const { kind, html, doc, onlyIfEmpty } = value as Record<string, unknown>
  if (typeof onlyIfEmpty !== 'boolean') return null
  // An empty string would parse to an empty document and wipe the entry.
  if (kind === 'html' && typeof html === 'string' && html.trim() !== '') {
    return { kind, html, onlyIfEmpty }
  }
  if (kind === 'doc' && typeof doc === 'object' && doc !== null && !Array.isArray(doc)) {
    return { kind, doc: doc as JSONContent, onlyIfEmpty }
  }
  return null
}

/** base64 to bytes (no `Uint8Array.fromBase64` on the iOS 17 WebView). */
export function fromBase64(b64: string): Uint8Array {
  const binary = atob(b64)
  const bytes = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i)
  return bytes
}
