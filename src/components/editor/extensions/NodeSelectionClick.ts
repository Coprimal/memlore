import { Extension } from '@tiptap/core'
import { NodeSelection, Plugin, Selection, TextSelection, type EditorState } from '@tiptap/pm/state'
import type { EditorView } from '@tiptap/pm/view'
import { focusInPlace } from '../../../lib/overlayFocus'

/**
 * A plain press on the picture or the controls of a video. ProseMirror must not
 * handle it: it cancels the `mouseup` as it selects the video, and WebKit's slider
 * then never ends its drag. It followed the mouse with no button pressed and took
 * the next clicks, also the one on Play of another video. A press on a selected
 * video also made the whole block draggable, so moving the slider dragged it.
 */
const isVideoPress = (event: MouseEvent) =>
  event.button === 0 && !event.shiftKey && event.target instanceof HTMLVideoElement

/**
 * A press on a button or slider in a photo, video or audio clip, also on the icon in the
 * button. TipTap hides only the button itself from ProseMirror, which then selected a
 * voice memo at a click on the icon of its Play, and the next letter replaced the memo.
 */
const isControlPress = (event: MouseEvent) =>
  !!(event.target as Element).closest('.media-node button, .media-node input')

/**
 * WebKit takes the selection around a selected video or audio clip for a caret
 * in an empty line right after it. A click on that line then changes nothing and
 * fires no `selectionchange`, so the clip stayed selected and the next typed
 * letter replaced it. Without the old DOM selection the click sets a new one.
 * (ProseMirror works around the same thing, but only for Chrome.)
 *
 * A press on a video may never become a click on it (its slider released elsewhere).
 * The editor's own selection then has to leave the other clip as well: that clip no
 * longer looks selected, and the next insert would replace it. The caret goes to the
 * end of the next text: at its start, Backspace would delete the clip before it.
 */
export function dropNodeSelectionOnClick(view: EditorView, event: MouseEvent): void {
  const { selection } = view.state
  if (event.button !== 0 || event.shiftKey || !(selection instanceof NodeSelection)) return
  if (view.nodeDOM(selection.from)?.contains(event.target as Node)) return
  view.dom.ownerDocument.getSelection()?.removeAllRanges()
  if (!isVideoPress(event)) return
  const { tr, doc } = view.state
  const $end = doc.resolve(selection.to)
  const text = Selection.findFrom($end, 1, true) ?? Selection.findFrom($end, -1, true)
  if (text) view.dispatch(tr.setSelection(TextSelection.create(doc, text.$head.end())))
}

/** Whether a photo, video or audio clip is selected, as a whole. */
export function isMediaSelected({ selection }: EditorState): boolean {
  if (!(selection instanceof NodeSelection)) return false
  return ['image', 'video', 'audio'].includes(selection.node.type.name)
}

/** Where text and pastes go with a photo, video or audio clip selected: the next text. */
function textAfterSelection({ doc, selection }: EditorState): Selection | null {
  const $end = doc.resolve(selection.to)
  return Selection.findFrom($end, 1, true) ?? Selection.findFrom($end, -1, true)
}

/**
 * A letter typed with a photo, video or audio clip selected goes to the start of the next
 * text, and a space goes nowhere: neither replaces the clip.
 */
function typeAfterSelectedMedia(view: EditorView, text: string): boolean {
  if (!isMediaSelected(view.state)) return false
  const next = textAfterSelection(view.state)
  const { tr } = view.state
  if (next && text.trim()) view.dispatch(tr.setSelection(next).insertText(text).scrollIntoView())
  return true
}

/**
 * A paste does not replace the clip either. The caret moves before anything reads the
 * clipboard, so every kind of paste finds it there, also a picture that is saved first.
 */
function pasteAfterSelectedMedia(view: EditorView): void {
  if (!view.editable || !isMediaSelected(view.state)) return
  const next = textAfterSelection(view.state)
  if (next) view.dispatch(view.state.tr.setSelection(next))
}

/**
 * The controls keep the focus after a drag of a slider, and keys then pass by
 * ProseMirror: at the start of a line, WebKit's own Backspace deleted every photo and
 * video above it at once. The button can be released anywhere, or never here: a native
 * menu takes the release, and that of a later click must not take the focus.
 */
function giveFocusBackOnRelease(view: EditorView): void {
  const doc = view.dom.ownerDocument
  const onEnd = (event: MouseEvent) => {
    doc.removeEventListener('mouseup', onEnd)
    doc.removeEventListener('mousedown', onEnd, true)
    if (event.type === 'mouseup' && !view.isDestroyed) focusInPlace(view)
  }
  doc.addEventListener('mouseup', onEnd)
  doc.addEventListener('mousedown', onEnd, true)
}

/**
 * Selects the clicked video once its controls had the click. Not after a drag of a
 * slider, which ends in a click as well: the next Backspace would delete the video.
 * The limit is ProseMirror's own for a click.
 */
function selectVideoOnClick(view: EditorView, event: MouseEvent, press: MouseEvent | null): void {
  const block = (event.target as Element).closest('.media-node')
  if (!isVideoPress(event) || !block || !press) return
  if (Math.abs(event.clientX - press.clientX) > 4) return
  if (Math.abs(event.clientY - press.clientY) > 4) return
  focusInPlace(view)
  const { tr, doc, selection } = view.state
  const video = NodeSelection.create(doc, view.posAtDOM(block, 0))
  if (!selection.eq(video)) view.dispatch(tr.setSelection(video))
}

export const NodeSelectionClick = Extension.create({
  name: 'nodeSelectionClick',

  addProseMirrorPlugins() {
    let press: MouseEvent | null = null
    return [
      new Plugin({
        // Not a prop: TipTap hides a press on a button from those. WebKitGTK focuses the
        // button, and an input method then has no caret to type at.
        view: (view) => {
          const { dom } = view
          const onPress = (event: MouseEvent) => {
            if (event.button === 0 && isControlPress(event)) giveFocusBackOnRelease(view)
          }
          dom.addEventListener('mousedown', onPress, true)
          return { destroy: () => dom.removeEventListener('mousedown', onPress, true) }
        },
        props: {
          handleTextInput: (view, _from, _to, text) => typeAfterSelectedMedia(view, text),
          handleClickOn: (view, _pos, node, _nodePos, event) => {
            if (event.button === 0 && node.isAtom) focusInPlace(view)
            return false
          },
          handleDOMEvents: {
            mousedown: (view, event) => {
              press = event
              if (isControlPress(event)) return true
              dropNodeSelectionOnClick(view, event)
              if (!isVideoPress(event)) return false
              giveFocusBackOnRelease(view)
              return true
            },
            click: (view, event) => {
              selectVideoOnClick(view, event, press)
              return false
            },
            paste: (view) => {
              pasteAfterSelectedMedia(view)
              return false
            },
          },
        },
      }),
    ]
  },
})
