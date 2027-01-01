import { NodeSelection, Selection, type EditorState } from '@tiptap/pm/state'
import type { EditorView } from '@tiptap/pm/view'

/** Whether a photo, video or audio clip is selected, as a whole. */
export function isMediaSelected({ selection }: EditorState): boolean {
  if (!(selection instanceof NodeSelection)) return false
  return ['image', 'video', 'audio'].includes(selection.node.type.name)
}

/** Where new content goes with a photo, video or audio clip selected: the next text. */
export function textAfterSelection({ doc, selection }: EditorState): Selection | null {
  const $end = doc.resolve(selection.to)
  return Selection.findFrom($end, 1, true) ?? Selection.findFrom($end, -1, true)
}

/**
 * Call it before anything that replaces the selection with new content: only Backspace
 * and Delete remove a selected photo, video or audio clip. A replaced one is deleted for
 * good when the entry is left (`inlineMediaDeletionTracker`).
 */
export function leaveSelectedMedia(view: EditorView): void {
  if (!isMediaSelected(view.state)) return
  const next = textAfterSelection(view.state)
  if (next) view.dispatch(view.state.tr.setSelection(next))
}
