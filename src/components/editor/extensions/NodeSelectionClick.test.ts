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

describe('a press on a video', () => {
  let editor: Editor
  afterEach(() => {
    editor.destroy()
    document.body.innerHTML = ''
  })

  // <p>Hello</p>(0-7) <img/>(7-8) <video/>(8-9) <p></p>(9-11)
  const setUp = () => {
    editor = new Editor({
      element: document.body,
      extensions: [...buildSharedExtensions(), NodeSelectionClick],
      content: '<p>Hello</p><img src="x"><video src="x"></video><p></p>',
    })
    // jsdom has no layout.
    vi.spyOn(editor.view, 'posAtCoords').mockReturnValue({ pos: 8, inside: 8 })
    const video = editor.view.nodeDOM(8) as HTMLVideoElement
    video.className = 'media-node' // from the node view, which needs React
    return (type: string, clientX = 0, clientY = 0) => {
      const event = new MouseEvent(type, { bubbles: true, cancelable: true, clientX, clientY })
      video.dispatchEvent(event)
      return event
    }
  }

  // WebKit: a cancelled `mouseup` leaves the slider of the native controls held, so it
  // follows the mouse and takes every later click.
  it('selects the clicked video and leaves the whole click to its controls', () => {
    const fire = setUp()
    for (const type of ['mousedown', 'mouseup', 'click', 'mousedown', 'mouseup', 'click']) {
      expect(fire(type, 4, 4).defaultPrevented).toBe(false)
    }
    expect(editor.state.selection.toJSON()).toEqual({ type: 'node', anchor: 8 })
  })

  // Backspace after moving the slider deleted the video.
  it.each([
    { x: 4, y: 4, selected: true },
    { x: 5, y: 0, selected: false },
    { x: 0, y: -5, selected: false },
  ])('released $x, $y px away: selected $selected', ({ x, y, selected }) => {
    const fire = setUp()
    editor.commands.setTextSelection(3)
    fire('mousedown')
    fire('mouseup', x, y)
    fire('click', x, y)
    expect(editor.state.selection.toJSON()).toEqual(
      selected ? { type: 'node', anchor: 8 } : { type: 'text', anchor: 3, head: 3 },
    )
  })

  // The slider released elsewhere: the photo looked unselected, and the next insert replaced it.
  it('takes the selection off another photo or video', () => {
    const fire = setUp()
    editor.commands.setNodeSelection(7)
    fire('mousedown')
    expect(editor.state.selection.toJSON()).toEqual({ type: 'text', anchor: 10, head: 10 })
  })
})
