import { afterEach, describe, expect, it, vi } from 'vitest'
import { Editor } from '@tiptap/core'
import { buildSharedExtensions } from '../sharedExtensions'
import { dropNodeSelectionOnClick, NodeSelectionClick } from './NodeSelectionClick'

// WebKit: Play on a video, a click on the empty line after it, a letter: the
// video was replaced, because the click did not take the selection off it.
describe('dropNodeSelectionOnClick', () => {
  let editor: Editor
  afterEach(() => {
    editor.destroy()
    document.body.innerHTML = ''
  })

  // <p>Hello</p>(0-7) <video/>(7-8) <p></p>(8-10)
  it.each([
    { on: 'the empty line', at: 8, dropped: true },
    { on: 'the clip itself', at: 7, dropped: false },
    { on: 'the empty line, with Shift', at: 8, shiftKey: true, dropped: false },
    { on: 'the empty line, right button', at: 8, button: 2, dropped: false },
    { on: 'the empty line, with the caret in text', at: 8, caret: true, dropped: false },
  ])('$on: $dropped', ({ at, button = 0, shiftKey = false, caret, dropped }) => {
    editor = new Editor({
      element: document.body,
      extensions: buildSharedExtensions(),
      content: '<p>Hello</p><video src="x"></video><p></p>',
    })
    if (caret) editor.commands.setTextSelection(3)
    else editor.commands.setNodeSelection(7)
    const { view } = editor
    const selection = document.getSelection()!
    selection.setBaseAndExtent(view.dom, 1, view.dom, 2)
    dropNodeSelectionOnClick(view, { target: view.nodeDOM(at), button, shiftKey } as never)
    expect(selection.rangeCount).toBe(dropped ? 0 : 1)
  })
})

// WebKit: a cancelled `mouseup` leaves the slider of the native controls held, so it
// follows the mouse and takes every later click.
it('selects a clicked video and leaves the whole click to its controls', () => {
  const editor = new Editor({
    element: document.body,
    extensions: [...buildSharedExtensions(), NodeSelectionClick],
    content: '<p>Hello</p><video src="x"></video><p></p>',
  })
  const { view } = editor
  // jsdom has no layout.
  vi.spyOn(view, 'posAtCoords').mockReturnValue({ pos: 7, inside: 7 })
  const video = view.nodeDOM(7) as HTMLVideoElement
  video.className = 'media-node' // from the node view, which needs React
  for (let i = 0; i < 2; i++) {
    for (const type of ['mousedown', 'mouseup', 'click']) {
      const event = new MouseEvent(type, { bubbles: true, cancelable: true })
      video.dispatchEvent(event)
      expect(event.defaultPrevented).toBe(false)
    }
    expect(editor.state.selection.toJSON()).toEqual({ type: 'node', anchor: 7 })
  }
  editor.destroy()
})
