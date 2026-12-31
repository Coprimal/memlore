import { Extension } from '@tiptap/core'
import { NodeSelection, Plugin } from '@tiptap/pm/state'
import type { EditorView } from '@tiptap/pm/view'

/**
 * WebKit takes the selection around a selected video or audio clip for a caret
 * in an empty line right after it. A click on that line then changes nothing and
 * fires no `selectionchange`, so the clip stayed selected and the next typed
 * letter replaced it. Without the old DOM selection the click sets a new one.
 * (ProseMirror works around the same thing, but only for Chrome.)
 */
export function dropNodeSelectionOnClick(view: EditorView, event: MouseEvent): void {
  const { selection } = view.state
  if (event.button !== 0 || event.shiftKey || !(selection instanceof NodeSelection)) return
  if (view.nodeDOM(selection.from)?.contains(event.target as Node)) return
  view.dom.ownerDocument.getSelection()?.removeAllRanges()
}

export const NodeSelectionClick = Extension.create({
  name: 'nodeSelectionClick',

  addProseMirrorPlugins() {
    return [
      new Plugin({
        props: {
          handleDOMEvents: {
            mousedown: (view, event) => {
              dropNodeSelectionOnClick(view, event)
              return false
            },
          },
        },
      }),
    ]
  },
})
