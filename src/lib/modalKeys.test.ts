import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { holdEditorsBehind, isTabKey } from './modalKeys'

describe('isTabKey', () => {
  it.each([
    { name: 'Tab', key: 'Tab', code: 'Tab', keyCode: 9, expected: true },
    // Shift+Tab on Linux; missing it let the focus leave the dialog.
    { name: 'WebKitGTK Shift+Tab', key: 'Unidentified', code: 'Tab', keyCode: 0, expected: true },
    { name: 'Tab by key code', key: 'Unidentified', code: '', keyCode: 9, expected: true },
    { name: 'another unknown key', key: 'Unidentified', code: 'F20', keyCode: 0, expected: false },
    {
      name: 'a Tab key remapped to Escape',
      key: 'Escape',
      code: 'Tab',
      keyCode: 27,
      expected: false,
    },
  ])('$name: $expected', ({ key, code, keyCode, expected }) => {
    expect(isTabKey({ key, code, keyCode })).toBe(expected)
  })
})

// Letters typed in a dialog went into the entry behind it (WebKit).
describe('holdEditorsBehind', () => {
  const get = (id: string) => document.getElementById(id)!
  const inert = () => Array.from(document.querySelectorAll('[inert]')).map((el) => el.id)

  beforeEach(() => {
    document.body.innerHTML = `
      <div id="entry" contenteditable="true">
        <div contenteditable="false"><p id="nested" contenteditable="true"></p></div>
      </div>
      <button id="opener"></button>
      <div id="lower"><div id="comment" contenteditable="true"></div></div>
      <div id="upper"></div>`
  })
  afterEach(() => {
    document.body.innerHTML = ''
  })

  it('holds only the editors behind the dialog, and gives the focus back', () => {
    const release = holdEditorsBehind(get('lower'))
    expect(inert()).toEqual(['entry'])
    release(get('opener'))
    expect(inert()).toEqual([])
    expect(document.activeElement).toBe(get('opener'))
  })

  it.each([
    { name: 'the upper dialog closes first', upperFirst: true, between: ['entry'] },
    { name: 'the lower dialog closes first', upperFirst: false, between: ['entry', 'comment'] },
  ])('keeps holding while another dialog is open: $name', ({ upperFirst, between }) => {
    const releaseLower = holdEditorsBehind(get('lower'))
    const releaseUpper = holdEditorsBehind(get('upper'))
    expect(inert()).toEqual(['entry', 'comment'])
    const [first, second] = upperFirst ? [releaseUpper, releaseLower] : [releaseLower, releaseUpper]
    first(null)
    expect(inert()).toEqual(between)
    second(null)
    expect(inert()).toEqual([])
  })

  // WebKit drops it when the focus moves within the dialog; typing then went nowhere.
  it.each([
    { name: 'gives back a lost caret', lost: true, focusBack: null, times: 1 },
    { name: 'leaves a caret that is still there', lost: false, focusBack: null, times: 0 },
    { name: 'never takes the focus from its owner', lost: true, focusBack: 'opener', times: 0 },
  ])('$name', ({ lost, focusBack, times }) => {
    const focus = vi.fn()
    Object.assign(get('entry'), { editor: { view: { focus } } })
    document.getSelection()!.collapse(get('nested'), 0)
    const release = holdEditorsBehind(get('lower'))
    if (lost) document.getSelection()!.removeAllRanges()
    release(focusBack ? get(focusBack) : null)
    expect(focus).toHaveBeenCalledTimes(times)
  })
})
