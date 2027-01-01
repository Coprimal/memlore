import type { Content, Editor } from '@tiptap/core'
import { NodeSelection, Selection, TextSelection, type EditorState } from '@tiptap/pm/state'
import type { EditorView } from '@tiptap/pm/view'

/** Whether a photo, video or audio clip is selected, as a whole. */
export function isMediaSelected({ selection }: EditorState): boolean {
  if (!(selection instanceof NodeSelection)) return false
  return ['image', 'video', 'audio'].includes(selection.node.type.name)
}

/** Where a typed letter goes with a photo, video or audio clip selected: the next text. */
export function textAfterSelection({ doc, selection }: EditorState): Selection | null {
  const $end = doc.resolve(selection.to)
  return Selection.findFrom($end, 1, true) ?? Selection.findFrom($end, -1, true)
}

/**
 * Call it before anything that replaces the selection with new content: only Backspace
 * and Delete remove a selected photo, video or audio clip. Else it disappears from the
 * entry without the user asking for it.
 *
 * The caret goes to the next text, but only to one beside the clip. In a table, list or
 * code block after it, the content would become part of that, and pasted cells would
 * overwrite the table. A new line after the clip takes it instead.
 */
export function leaveSelectedMedia(view: EditorView): void {
  if (!isMediaSelected(view.state)) return
  const { doc, schema, selection, tr } = view.state
  const $end = doc.resolve(selection.to)
  const { depth } = $end
  const next = Selection.findFrom($end, 1, true)
  const isBeside =
    next?.$from.depth === depth + 1 &&
    next.$from.start(depth) === $end.start(depth) &&
    !next.$from.parent.type.spec.code
  if (isBeside) tr.setSelection(next)
  else {
    tr.insert(selection.to, schema.nodes.paragraph.create())
    tr.setSelection(TextSelection.create(tr.doc, selection.to + 1))
  }
  // The clip can be taller than the window, and a menu may open at the caret.
  view.dispatch(tr.scrollIntoView())
}

/** Puts a template in at the caret, or fills an empty entry with it. */
export function insertTemplate(editor: Editor, content: Content): void {
  leaveSelectedMedia(editor.view)
  const chain = editor.chain().focus()
  if (editor.isEmpty) chain.setContent(content).run()
  else chain.insertContent(content).run()
}

export function insertTable(editor: Editor): void {
  leaveSelectedMedia(editor.view)
  editor.chain().focus().insertTable({ rows: 3, cols: 3, withHeaderRow: true }).run()
}
