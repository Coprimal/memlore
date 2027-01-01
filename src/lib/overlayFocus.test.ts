import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { closeOnEscape, holdPageBehind, isTabKey, rememberPlaces, trapTab } from './overlayFocus'

describe('isTabKey', () => {
  it.each([
    { name: 'Tab', key: 'Tab', code: 'Tab', keyCode: 9, expected: true },
    // Shift+Tab on Linux; missing it let the focus leave the overlay.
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

const get = (id: string) => document.getElementById(id)!

beforeEach(() => {
  vi.useFakeTimers()
  document.body.innerHTML = `
    <div id="entry" contenteditable="true">
      <div contenteditable="false"><p id="nested" contenteditable="true"></p></div>
    </div>
    <button id="opener"></button>
    <input id="title" />
    <div id="lower">
      <button id="first"></button><button id="middle"></button><button id="last"></button>
      <div id="comment" contenteditable="true"></div>
    </div>
    <div id="upper" tabindex="-1"><input id="field" /></div>`
})
afterEach(() => {
  vi.runAllTimers()
  vi.useRealTimers()
  document.body.innerHTML = ''
  vi.restoreAllMocks()
})

// Letters typed in a dialog went into the entry behind it (WebKit), and letters
// typed after closing one went nowhere.
describe('holdPageBehind', () => {
  const inert = () => Array.from(document.querySelectorAll('[inert]')).map((el) => el.id)
  /** Opens an overlay as `useOverlayFocus` does; `field` gets the focus first, as `autoFocus` would. */
  const openOverlay = (id: string, field?: string) => {
    const places = rememberPlaces()
    if (field) get(field).focus()
    return holdPageBehind(get(id), places)
  }
  /** The focus goes back once the event that closed the overlay is over. */
  const close = (...releases: (() => void)[]) => {
    releases.forEach((release) => release())
    vi.runAllTimers()
  }
  const giveEntryAnEditor = () => {
    const focus = vi.fn(() => get('entry').focus())
    const dom = get('entry')
    const view = { dom, focus, editable: true, hasFocus: () => document.activeElement === dom }
    Object.assign(dom, { editor: { view } })
    get('entry').tabIndex = 0
    document.getSelection()!.collapse(get('nested'), 0)
    return focus
  }

  // WebKit scrolls to the text after a selected video as the entry gets the focus: the
  // video was out of sight after its enlarged view closed, and the next letter replaced it.
  it('leaves the entry where it was scrolled to', () => {
    const scroller = document.createElement('div')
    scroller.toggleAttribute('data-editor-scroll-container')
    get('entry').replaceWith(scroller)
    scroller.innerHTML = '<div id="entry" contenteditable="true"><p id="nested"></p></div>'
    const focus = giveEntryAnEditor()
    focus.mockImplementation(() => {
      get('entry').focus()
      scroller.scrollTop = 1496
    })
    scroller.scrollTop = 330
    close(openOverlay('upper', 'field'))
    expect(document.activeElement).toBe(get('entry'))
    expect(scroller.scrollTop).toBe(330)
  })

  it.each([
    { name: 'the upper overlay closes first', upperFirst: true, between: ['entry'] },
    { name: 'the lower overlay closes first', upperFirst: false, between: ['entry', 'comment'] },
  ])('holds the editors behind while any overlay is open: $name', ({ upperFirst, between }) => {
    const releaseLower = holdPageBehind(get('lower'), [])
    expect(inert()).toEqual(['entry'])
    const releaseUpper = holdPageBehind(get('upper'), [])
    expect(inert()).toEqual(['entry', 'comment'])
    const [first, second] = upperFirst ? [releaseUpper, releaseLower] : [releaseLower, releaseUpper]
    close(first)
    expect(inert()).toEqual(between)
    close(second)
    expect(inert()).toEqual([])
  })

  it('gives the focus back to the entry although a field of the overlay had autoFocus', () => {
    const focus = giveEntryAnEditor()
    get('entry').focus()
    close(openOverlay('upper', 'field'))
    expect(focus).toHaveBeenCalledOnce()
    expect(document.activeElement).toBe(get('entry'))
  })

  it.each([
    { by: 'a click (button focused, Linux)', focused: 'opener', visible: false, back: 'entry' },
    { by: 'a click (nothing focused, macOS)', focused: null, visible: false, back: 'entry' },
    { by: 'the keyboard', focused: 'opener', visible: true, back: 'opener' },
    { by: 'a shortcut in the title', focused: 'title', visible: true, back: 'title' },
  ])('opened from a button by $by: back to $back', ({ focused, visible, back }) => {
    giveEntryAnEditor()
    if (focused) {
      get(focused).focus()
      vi.spyOn(get(focused), 'matches').mockReturnValue(visible)
      // jsdom moves the caret with the focus; browsers leave it in the entry.
      document.getSelection()!.collapse(get('nested'), 0)
    }
    close(openOverlay('upper', 'field'))
    expect(document.activeElement).toBe(get(back))
  })

  // The photo selected in the entry was replaced by the Escape that closed a search:
  // WebKit follows the keydown with a keypress on what has the focus by then.
  it.each([
    { key: 'Escape', consumed: true },
    { key: 'Enter', consumed: false },
  ])('never lets the $key that closes the overlay reach the entry', ({ key, consumed }) => {
    const focus = giveEntryAnEditor()
    get('entry').focus()
    const release = openOverlay('upper', 'field')
    const e = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true })
    const onKeyDown = (e: KeyboardEvent) =>
      e.key === 'Enter' ? release() : closeOnEscape(e, release)
    document.addEventListener('keydown', onKeyDown)
    get('field').dispatchEvent(e)
    document.removeEventListener('keydown', onKeyDown)
    expect(e.defaultPrevented).toBe(consumed)
    expect(focus).not.toHaveBeenCalled()
    expect(inert()).toContain('entry')
    vi.runAllTimers()
    expect(document.activeElement).toBe(get('entry'))
    expect(inert()).toEqual([])
  })

  // A template picked in a dialog: the editor takes the focus in the next frame.
  it.each([
    { by: 'the mouse', key: 'a', isOver: true },
    { by: 'Enter on its button', key: 'Enter', isOver: false },
  ])('frees the entry at once after a click by $by', ({ key, isOver }) => {
    get('title').focus()
    const release = openOverlay('upper', 'field')
    get('field').dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }))
    if (isOver) vi.runAllTimers()
    get('field').click()
    release()
    expect(inert()).toEqual([])
    expect(document.activeElement).toBe(get('title'))
  })

  // Typing was lost after search was opened with its button from the entry's title.
  describe('opened with a button from the title', () => {
    const pressOpener = (focused: boolean) => {
      get('title').focus()
      get('opener').dispatchEvent(new MouseEvent('mousedown', { bubbles: true }))
      if (!focused) return get('title').blur()
      get('opener').focus()
      vi.spyOn(get('opener'), 'matches').mockReturnValue(false)
    }

    it.each([
      { on: 'Linux', focused: true },
      { on: 'macOS', focused: false },
    ])('gives the focus back to the title on $on', ({ focused }) => {
      pressOpener(focused)
      close(openOverlay('upper', 'field'))
      expect(document.activeElement).toBe(get('title'))
    })

    it('forgets the title at the next key', () => {
      pressOpener(false)
      document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', bubbles: true }))
      close(openOverlay('upper', 'field'))
      expect(document.activeElement).not.toBe(get('title'))
    })
  })

  it('gives the focus back when an overlay opened from another one outlives it', () => {
    get('title').focus()
    const releaseLower = openOverlay('lower', 'first')
    const releaseUpper = openOverlay('upper', 'field')
    get('lower').remove()
    close(releaseLower)
    expect(document.activeElement).toBe(get('field'))
    close(releaseUpper)
    expect(document.activeElement).toBe(get('title'))
  })

  // Search, its date range dialog opened from a menu that is gone, Cancel.
  it('leaves the page behind alone while another overlay is still open', () => {
    get('title').focus()
    const releaseLower = openOverlay('lower', 'first')
    const releaseUpper = openOverlay('upper', 'field')
    get('first').remove()
    get('upper').remove()
    close(releaseUpper)
    expect(document.activeElement).not.toBe(get('title'))
    close(releaseLower)
    expect(document.activeElement).toBe(get('title'))
  })

  it('goes to the first focus of the overlay underneath when the opener is gone', () => {
    get('title').focus()
    const releaseLower = openOverlay('lower', 'first')
    get('middle').focus()
    const releaseUpper = openOverlay('upper', 'field')
    get('middle').remove()
    get('upper').remove()
    close(releaseUpper)
    expect(document.activeElement).toBe(get('first'))
    close(releaseLower)
  })

  it.each([true, false])(
    'gives the focus back to the entry when two overlays close together (upper first: %s)',
    (upperFirst) => {
      giveEntryAnEditor()
      get('opener').focus()
      vi.spyOn(get('opener'), 'matches').mockReturnValue(false)
      document.getSelection()!.collapse(get('nested'), 0)
      const releases = [openOverlay('lower', 'first'), openOverlay('upper', 'field')]
      get('lower').remove()
      get('upper').remove()
      if (upperFirst) releases.reverse()
      close(...releases)
      expect(document.activeElement).toBe(get('entry'))
    },
  )

  it('gives the focus back when a click on a button behind closed the overlay', () => {
    giveEntryAnEditor()
    get('entry').focus()
    const release = openOverlay('upper', 'field')
    get('opener').focus()
    vi.spyOn(get('opener'), 'matches').mockReturnValue(false)
    close(release)
    expect(document.activeElement).toBe(get('entry'))
  })

  it('never takes the focus from something else that got it meanwhile', () => {
    get('opener').focus()
    const release = openOverlay('upper', 'field')
    get('title').focus()
    close(release)
    expect(document.activeElement).toBe(get('title'))
  })
})

// Linux: after a click on a button that then goes away, Shift+Tab left the dialog.
describe('trapTab', () => {
  const press = (focused: string | null, pressed: Element | null, shiftKey: boolean) => {
    ;(document.activeElement as HTMLElement).blur()
    if (focused) get(focused).focus()
    const e = new KeyboardEvent('keydown', { key: 'Tab', shiftKey, cancelable: true })
    trapTab(get('lower'), e, pressed)
    return e.defaultPrevented ? document.activeElement?.id : 'browser'
  }
  beforeEach(() => get('comment').remove())

  it.each([
    { name: 'wraps at the end', focused: 'last', shift: false, to: 'first' },
    { name: 'wraps at the start', focused: 'first', shift: true, to: 'last' },
    { name: 'leaves the rest to the browser', focused: 'middle', shift: true, to: 'browser' },
    { name: 'goes on from a click', pressed: 'middle', shift: false, to: 'last' },
    { name: 'goes back from a click', pressed: 'middle', shift: true, to: 'first' },
    {
      name: 'stays inside when the clicked button is gone',
      pressed: 'gone',
      shift: true,
      to: 'last',
    },
  ])('$name', ({ focused = null, pressed, shift, to }) => {
    const release = holdPageBehind(get('lower'), [])
    const gone = document.createElement('button')
    expect(press(focused, pressed === 'gone' ? gone : pressed ? get(pressed) : null, shift)).toBe(
      to,
    )
    release()
  })

  it('leaves Tab to the overlay on top when nothing is focused', () => {
    const releases = [holdPageBehind(get('lower'), []), holdPageBehind(get('upper'), [])]
    expect(press(null, null, false)).toBe('browser')
    releases.forEach((release) => release())
  })
})
