import type { Editor, JSONContent } from '@tiptap/core'
import { Selection, TextSelection } from '@tiptap/pm/state'
import { yDocToProsemirrorJSON } from '@tiptap/y-tiptap'
import * as Y from 'yjs'

import type { SetContentPayload } from './templateBody'

/**
 * The editor commands that write what native sends: two replace the whole
 * document (with guards against wiping it), one inserts media. Used by
 * `EntryEditorDom.tsx`; plain so tests can bind them.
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
  moveCaretAfterMedia(editor)
  return nodes.length
}

/**
 * The insert can leave its last node selected, and the next key press would
 * replace that photo. The caret goes to the next text position, in a new
 * paragraph when there is none. Without `focus()`, which would raise the keyboard.
 */
function moveCaretAfterMedia(editor: Editor): void {
  const { tr, selection, schema } = editor.state
  if (selection instanceof TextSelection) return
  const after = selection.to
  if (!Selection.findFrom(tr.doc.resolve(after), 1, true)) {
    tr.insert(after, schema.nodes.paragraph.create())
  }
  const caret = Selection.findFrom(tr.doc.resolve(after), 1, true)
  if (caret) editor.view.dispatch(tr.setSelection(caret))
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
