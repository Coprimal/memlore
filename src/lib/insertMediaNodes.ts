import type { Editor } from '@tiptap/core'
import { NodeSelection, Selection } from '@tiptap/pm/state'

export interface InlineMediaItem {
  type: 'image' | 'video' | 'audio'
  src: string
  mediaId: string
}

/**
 * Insert the media items of one user action, in order, at the selection (or at
 * the end of the entry), and leave the caret behind them. Every inline media
 * insert goes through here: `insertContent` leaves its last node selected, so
 * the next insert or key press would replace it, and the replaced media is
 * deleted when the entry is left (`inlineMediaDeletionTracker`).
 */
export function insertMediaNodes(editor: Editor, items: InlineMediaItem[], position?: 'end'): void {
  if (items.length === 0) return
  // One insert for all items, or each would replace the one before.
  editor
    .chain()
    .focus(position)
    .insertContent(
      items.map(({ type, src, mediaId }) => ({ type, attrs: { src, 'data-media-id': mediaId } })),
    )
    .run()
  // Not in the chain: the trailing paragraph is only added once it has run.
  const { doc, selection } = editor.state
  if (!(selection instanceof NodeSelection)) return
  const next = Selection.findFrom(doc.resolve(selection.to), 1, true)
  if (next) editor.commands.setTextSelection(next.from)
}
