import { Extension, type Editor } from '@tiptap/core'
import { NodeSelection, Plugin, Selection, TextSelection, type EditorState } from '@tiptap/pm/state'
import type { EditorView } from '@tiptap/pm/view'

/**
 * How the editor that can edit behaves, with no schema: never in `buildMobileExtensions`, and
 * never in a read-only editor. The selected-media and control-character parts are copied from the
 * desktop's `NodeSelectionClick.ts`, `selectedMedia.ts` and `ControlCharGuard.ts`.
 */

/** A touch that moves further is a scroll (contentPolicy.ts has the same limit). */
const TAP_SLOP_PX = 10
/** A pull that starts at the top scrolls nothing, so it has to be a clear one. */
const TOP_PULL_PX = 24
/** The text has left the top once it is under the whole top fade. */
const LEFT_TOP_PX = 12

const TAB_AND_LINE_BREAKS = [9, 10, 13]

/** A key press that would type a control character, such as Escape (27) on a hardware keyboard. */
function isControlChar(charCode: number): boolean {
  return (charCode < 32 && !TAB_AND_LINE_BREAKS.includes(charCode)) || charCode === 127
}

/** Whether a photo, video or audio clip is selected, as a whole. */
function isMediaSelected({ selection }: EditorState): boolean {
  if (!(selection instanceof NodeSelection)) return false
  return ['image', 'video', 'audio'].includes(selection.node.type.name)
}

/** The nearest place for a caret, after `pos` if there is one. Never a node. */
function textNear({ doc }: EditorState, pos: number): Selection | null {
  const $pos = doc.resolve(pos)
  return Selection.findFrom($pos, 1, true) ?? Selection.findFrom($pos, -1, true)
}

/**
 * A letter typed with a photo, video or audio clip selected goes to the start of the next
 * text, and a space goes nowhere: neither replaces the clip.
 */
function typeAfterSelectedMedia(view: EditorView, text: string): boolean {
  if (!isMediaSelected(view.state)) return false
  const next = textNear(view.state, view.state.selection.to)
  const { tr } = view.state
  if (next && text.trim()) view.dispatch(tr.setSelection(next).insertText(text).scrollIntoView())
  return true
}

/**
 * Before a paste: only Backspace and Delete remove a selected photo, video or audio clip.
 *
 * The caret goes into the paragraph right after the clip. In a heading, table, list or
 * code block there, the content would become part of that, and pasted cells would
 * overwrite the table: a new line after the clip takes it instead.
 */
export function leaveSelectedMedia(view: EditorView): void {
  if (!isMediaSelected(view.state)) return
  const { schema, selection, tr } = view.state
  const { paragraph } = schema.nodes
  if (selection.$to.nodeAfter?.type !== paragraph) tr.insert(selection.to, paragraph.create())
  tr.setSelection(TextSelection.create(tr.doc, selection.to + 1))
  view.dispatch(tr.scrollIntoView())
}

/**
 * WebKit can take the selection around a tile for a caret in the line beside it: a tap there then
 * changes nothing, and the tile stays selected. So the caret goes to the tapped place here; WebKit
 * may still correct it. Not on the desktop's `mousedown`, which a tap in the text never sends.
 */
function dropNodeSelection(view: EditorView, touch: Touch): void {
  const { selection, tr } = view.state
  if (!(selection instanceof NodeSelection)) return
  const point = { left: touch.clientX, top: touch.clientY }
  // WebKit may target the editing host instead of the node under the finger.
  const tapped = document.elementFromPoint(point.left, point.top)
  if (view.nodeDOM(selection.from)?.contains(tapped)) return
  const at = view.posAtCoords(point)
  const caret = at && textNear(view.state, at.pos)
  if (caret) view.dispatch(tr.setSelection(caret))
}

/**
 * Ticks a task while the text has no focus. TipTap's own listener focuses the editor first, which
 * raises the keyboard.
 */
function tickWithoutFocus(view: EditorView, event: Event): void {
  const box = event.target
  if (!view.editable || view.hasFocus()) return
  if (!(box instanceof HTMLInputElement) || box.type !== 'checkbox') return
  const item = box.closest('li')
  if (!item) return
  event.stopPropagation()
  const { tr, doc } = view.state
  const $inside = doc.resolve(view.posAtDOM(item, 0))
  for (let depth = $inside.depth; depth > 0; depth--) {
    const node = $inside.node(depth)
    if (node.type.name !== 'taskItem') continue
    const attrs = { ...node.attrs, checked: box.checked }
    view.dispatch(tr.setNodeMarkup($inside.before(depth), undefined, attrs))
    return
  }
}

export const EditorBehaviour = Extension.create({
  name: 'editorBehaviour',

  addProseMirrorPlugins() {
    // Copied: Safari may reuse a touch object for the next event.
    let start: { x: number; y: number } | null = null
    return [
      new Plugin({
        // Not a prop: those run after TipTap's listener on the checkbox itself.
        view: (view) => {
          const onChange = (event: Event) => tickWithoutFocus(view, event)
          view.dom.addEventListener('change', onChange, true)
          return { destroy: () => view.dom.removeEventListener('change', onChange, true) }
        },
        props: {
          // ProseMirror puts the character of any key press in the place of a selected tile.
          handleKeyPress: (_view, event) => isControlChar(event.charCode),
          handleTextInput: (view, _from, _to, text) => typeAfterSelectedMedia(view, text),
          handleDOMEvents: {
            // A suggestion, a swiped word and dictation come with no key press.
            beforeinput: (view, event) => {
              if (event.inputType !== 'insertText' || !event.cancelable || !event.data) return false
              if (!typeAfterSelectedMedia(view, event.data)) return false
              event.preventDefault()
              return true
            },
            // Composed text cannot be refused: the caret has to be elsewhere before it comes.
            compositionstart: (view) => {
              if (!isMediaSelected(view.state)) return false
              const next = textNear(view.state, view.state.selection.to)
              if (next) view.dispatch(view.state.tr.setSelection(next))
              return false
            },
            // Before anything reads the clipboard: every kind of paste then finds the caret there.
            paste: (view, event) => {
              const data = event.clipboardData
              const isEmpty = !data?.types.length && !data?.items.length
              if (view.editable && !isEmpty) leaveSelectedMedia(view)
              return false
            },
            touchstart: (_view, event) => {
              const touch = event.touches.length === 1 ? event.touches[0] : undefined
              start = touch ? { x: touch.clientX, y: touch.clientY } : null
              return false
            },
            touchend: (view, event) => {
              const from = start
              const to = event.changedTouches[0]
              start = null
              if (!from || !to) return false
              const moved = Math.hypot(to.clientX - from.x, to.clientY - from.y)
              if (moved <= TAP_SLOP_PX) dropNodeSelection(view, to)
              return false
            },
          },
        },
      }),
    ]
  },
})

/**
 * Tells native when the user brings the text back to its top while writing, and when it leaves the
 * top again: the title rows open and fold on it. Only a finger's pull counts as a return, also one
 * at the top of a text too short to scroll: neither the caret's own scrolling nor the scroll a fold
 * causes can open them. Nothing is said while the finger is down: the page would move under it.
 */
export function watchTop(editor: Editor, report: (atTop: boolean) => void) {
  /** What native was last told; null after a focus, when native may have forgotten it. */
  let told: boolean | null = false
  let touching = false
  let start = { x: 0, y: 0, height: 0, below: false, focused: false }
  /** One finger that has not moved the caret or a selection handle. */
  let plain = false
  /** The last touch pulled the text down; its scroll may still run on. */
  let pulled = false

  const check = () => {
    if (touching) return
    if (pulled && window.scrollY <= 0 && editor.isFocused) {
      pulled = false
      told = true
      report(true)
    } else if (told !== false && window.scrollY > LEFT_TOP_PX) {
      told = false
      report(false)
    }
  }
  const onTouchStart = (event: TouchEvent) => {
    touching = true
    pulled = false
    plain = event.touches.length === 1
    const { clientX: x, clientY: y } = event.touches[0]
    const { innerHeight: height, scrollY } = window
    start = { x, y, height, below: scrollY > 0, focused: editor.isFocused }
  }
  const onTouchEnd = (event: TouchEvent) => {
    if (event.touches.length > 0) return
    touching = false
    const { clientX, clientY } = event.changedTouches[0]
    const down = clientY - start.y
    const far = start.below
      ? down > TAP_SLOP_PX
      : start.focused && down > TOP_PULL_PX && down > Math.abs(clientX - start.x)
    // Rows that fold or open during the touch move the page under a finger that is still.
    pulled = plain && far && window.innerHeight === start.height
    check()
  }
  const onFocus = () => {
    told = null
    pulled = false
  }
  const onSelection = () => {
    if (touching) plain = false
  }
  // Typing ends the pull: a scroll after it is the caret's.
  const onUpdate = () => {
    pulled = false
  }
  document.addEventListener('touchstart', onTouchStart, { passive: true })
  document.addEventListener('touchend', onTouchEnd)
  document.addEventListener('touchcancel', onTouchEnd)
  window.addEventListener('scroll', check, { passive: true })
  editor.on('focus', onFocus)
  editor.on('selectionUpdate', onSelection)
  editor.on('update', onUpdate)
  return {
    /** The user brought the top back and it is still there. */
    atTop: () => told === true,
    touching: () => touching,
    stop: () => {
      document.removeEventListener('touchstart', onTouchStart)
      document.removeEventListener('touchend', onTouchEnd)
      document.removeEventListener('touchcancel', onTouchEnd)
      window.removeEventListener('scroll', check)
      editor.off('focus', onFocus)
      editor.off('selectionUpdate', onSelection)
      editor.off('update', onUpdate)
    },
  }
}
