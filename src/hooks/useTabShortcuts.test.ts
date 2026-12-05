import { describe, it, expect, beforeEach, vi, afterEach } from 'vitest'
import { renderHook } from '@testing-library/react'
import { makeDefaultTab, useTabStore } from '../stores/tabStore'
import type { Tab } from '../stores/tabStore'
import { useTabShortcuts } from './useTabShortcuts'

// Same answer as the suite-wide Mac pin (src/test/setup.ts) unless a case changes
// it; the factory reads a hoisted holder so a re-imported hook sees the change.
const osPlugin = vi.hoisted(() => ({ platform: (): string => 'macos' }))
vi.mock('@tauri-apps/plugin-os', () => ({
  platform: () => osPlugin.platform(),
  arch: () => 'aarch64',
}))

function seedStore(tabs: Tab[], activeTabId: string) {
  useTabStore.setState({ tabs, activeTabId })
}

function makeTab(overrides: Partial<Tab> = {}): Tab {
  return {
    ...makeDefaultTab(),
    id: 'tab-1',
    dirty: false,
    ...overrides,
  }
}

function fireKey(
  key: string,
  opts: { metaKey?: boolean; ctrlKey?: boolean; shiftKey?: boolean; target?: EventTarget } = {},
) {
  const event = new KeyboardEvent('keydown', {
    key,
    metaKey: opts.metaKey ?? false,
    ctrlKey: opts.ctrlKey ?? false,
    shiftKey: opts.shiftKey ?? false,
    bubbles: true,
    cancelable: true,
  })
  if (opts.target) {
    Object.defineProperty(event, 'target', { value: opts.target, configurable: true })
  }
  window.dispatchEvent(event)
  return event
}

const addedElements: HTMLElement[] = []

function makeFocusedInput(
  tag: 'input' | 'textarea' | 'div',
  contenteditable?: boolean,
): HTMLElement {
  const el = document.createElement(tag)
  if (contenteditable) {
    el.setAttribute('contenteditable', 'true')
  }
  document.body.appendChild(el)
  addedElements.push(el)
  el.focus()
  return el
}

beforeEach(() => {
  addedElements.length = 0
  seedStore([makeTab({ id: 'tab-1' }), makeTab({ id: 'tab-2' })], 'tab-1')
})

afterEach(async () => {
  // Clean up any elements added to body
  for (const el of addedElements) {
    el.remove()
  }
  addedElements.length = 0
  // Flush requestCloseActiveTab's same-tick gate between tests.
  await Promise.resolve()
})

describe('useTabShortcuts', () => {
  describe('⌘T — new tab', () => {
    // Text-input guard removed in Chunk D: ⌘-prefixed shortcuts don't
    // conflict with normal typing and users expect them to work even while
    // writing in the TipTap editor (which is a contenteditable). Mirror
    // browser behavior — ⌘T opens a tab from anywhere.
    it('⌘T DOES fire when an <input> has focus', () => {
      renderHook(() => useTabShortcuts())
      const input = makeFocusedInput('input')
      fireKey('t', { metaKey: true, target: input })
      expect(useTabStore.getState().tabs).toHaveLength(3)
    })

    it('⌘T DOES fire when a <textarea> has focus', () => {
      renderHook(() => useTabShortcuts())
      const textarea = makeFocusedInput('textarea')
      fireKey('t', { metaKey: true, target: textarea })
      expect(useTabStore.getState().tabs).toHaveLength(3)
    })

    it('⌘T DOES fire when a [contenteditable] (TipTap editor) has focus', () => {
      renderHook(() => useTabShortcuts())
      const div = makeFocusedInput('div', true)
      fireKey('t', { metaKey: true, target: div })
      expect(useTabStore.getState().tabs).toHaveLength(3)
    })
  })

  describe('⌘W — close tab', () => {
    it('closes the active tab on ⌘W', () => {
      renderHook(() => useTabShortcuts())
      fireKey('w', { metaKey: true })
      expect(useTabStore.getState().tabs).toHaveLength(1)
    })

    it('⌘W on the last tab dispatches request-quit (does not drop the tab)', () => {
      seedStore([makeTab({ id: 'only' })], 'only')
      const handler = vi.fn()
      window.addEventListener('memlore:request-quit', handler)
      renderHook(() => useTabShortcuts())
      fireKey('w', { metaKey: true })
      expect(useTabStore.getState().tabs).toHaveLength(1)
      expect(handler).toHaveBeenCalledTimes(1)
      window.removeEventListener('memlore:request-quit', handler)
    })
  })

  describe('⌘1..9 — switch by index', () => {
    it('⌘2 switches to the second tab (index 1)', () => {
      seedStore([makeTab({ id: 'tab-1' }), makeTab({ id: 'tab-2' })], 'tab-1')
      renderHook(() => useTabShortcuts())
      fireKey('2', { metaKey: true })
      expect(useTabStore.getState().activeTabId).toBe('tab-2')
    })
  })

  describe('⌘Shift+Arrow — prev/next tab', () => {
    it('⌘Shift+Arrow wraps from first to last', () => {
      seedStore(
        [makeTab({ id: 'tab-1' }), makeTab({ id: 'tab-2' }), makeTab({ id: 'tab-3' })],
        'tab-1',
      )
      renderHook(() => useTabShortcuts())
      fireKey('ArrowLeft', { metaKey: true, shiftKey: true })
      expect(useTabStore.getState().activeTabId).toBe('tab-3')
    })

    it('⌘Shift+Arrow wraps from last to first', () => {
      seedStore(
        [makeTab({ id: 'tab-1' }), makeTab({ id: 'tab-2' }), makeTab({ id: 'tab-3' })],
        'tab-3',
      )
      renderHook(() => useTabShortcuts())
      fireKey('ArrowRight', { metaKey: true, shiftKey: true })
      expect(useTabStore.getState().activeTabId).toBe('tab-1')
    })
  })
})

// Seam contract ("Shortcut labels"): on the desktop app off macOS, tabs move with
// Ctrl+PageUp/PageDown and Ctrl+Shift+←/→ stays word selection in the editor.
describe.each(['linux', 'windows'])('desktop app on %s (Ctrl keys)', (os) => {
  async function loadOn() {
    vi.resetModules()
    osPlugin.platform = () => os
    const store = await import('../stores/tabStore')
    const hook = await import('./useTabShortcuts')
    store.useTabStore.setState({
      tabs: ['tab-1', 'tab-2', 'tab-3'].map((id) => makeTab({ id })),
      activeTabId: 'tab-1',
    })
    renderHook(() => hook.useTabShortcuts())
    return store.useTabStore
  }

  afterEach(() => {
    vi.resetModules()
    osPlugin.platform = () => 'macos'
  })

  it('Ctrl+PageUp/PageDown step through tabs with wrap-around', async () => {
    const tabStore = await loadOn()
    fireKey('PageUp', { ctrlKey: true })
    expect(tabStore.getState().activeTabId).toBe('tab-3')
    fireKey('PageDown', { ctrlKey: true })
    expect(tabStore.getState().activeTabId).toBe('tab-1')
  })

  it('Ctrl+Shift+Arrow is left to the editor', async () => {
    const tabStore = await loadOn()
    const event = fireKey('ArrowRight', { ctrlKey: true, shiftKey: true })
    expect(event.defaultPrevented).toBe(false)
    expect(tabStore.getState().activeTabId).toBe('tab-1')
  })
})
