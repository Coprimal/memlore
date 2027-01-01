import type { Editor } from '@tiptap/core'
import { NodeSelection, Selection } from '@tiptap/pm/state'
import { leaveSelectedMedia } from './selectedMedia'

export interface InlineMediaItem {
  type: 'image' | 'video' | 'audio'
  src: string
  mediaId: string
}

/**
 * The node that shows an inline media row, or null for a file the editor cannot
 * show (a PDF, a text file). A backup imported by an older version marked such
 * files as inline: put in the text as a picture, one is a broken picture, and
 * deleting that picture deletes the file.
 */
export function inlineMediaNodeType(fileType: string): InlineMediaItem['type'] | null {
  if (fileType.startsWith('video/')) return 'video'
  if (fileType.startsWith('audio/')) return 'audio'
  return fileType.startsWith('image/') ? 'image' : null
}

/**
 * Insert the media items of one user action, in order, at the selection (or at
 * the end of the entry), and leave the caret behind them. Every inline media
 * insert goes through here: `insertContent` leaves its last node selected, so
 * the next insert or key press would replace it, and the replaced media is
 * deleted when the entry is left (`inlineMediaDeletionTracker`). Media that is
 * selected before the insert stays as well.
 */
export function insertMediaNodes(editor: Editor, items: InlineMediaItem[], position?: 'end'): void {
  if (items.length === 0) return
  if (!position) leaveSelectedMedia(editor.view)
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
