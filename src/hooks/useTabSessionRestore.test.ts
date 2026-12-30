import { act, renderHook } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { registerEditorFlush } from '../lib/editorFlush'
import { osTraits } from '../lib/platform'
import { REQUEST_QUIT_EVENT } from '../lib/requestCloseActiveTab'
import { makeDefaultTab, useTabStore } from '../stores/tabStore'
import type { Tab } from '../stores/tabStore'
import {
  flushTabSession,
  useFlushTabSessionOnClose,
  useTabSessionHydrated,
} from './useTabSessionRestore'

type CloseHandler = (event: { preventDefault: () => void }) => void | Promise<void>

const { closeHandlers, unlistenClose } = vi.hoisted(() => ({
  closeHandlers: [] as CloseHandler[],
  unlistenClose: vi.fn(),
}))

vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({
    onCloseRequested: (handler: CloseHandler) => {
      closeHandlers.push(handler)
      return Promise.resolve(() => {
        unlistenClose()
      })
    },
  }),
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

function readStoredSession(): { tabs: { id: string }[]; activeTabId: string } | null {
  const stored = localStorage.getItem('memlore-tabs')
  if (!stored) return null
  const parsed = JSON.parse(stored) as {
    state: { tabs: { id: string }[]; activeTabId: string }
  }
  return parsed.state
}

beforeEach(() => {
  closeHandlers.length = 0
  unlistenClose.mockClear()
  seedStore([makeTab({ id: 'tab-1' })], 'tab-1')
  localStorage.clear()
})

afterEach(() => {
  vi.restoreAllMocks()
  localStorage.clear()
  Object.defineProperty(document, 'visibilityState', {
    configurable: true,
    get: () => 'visible',
  })
})

describe('useTabSessionHydrated', () => {
  it('flips to true when onFinishHydration fires after a false start', () => {
    vi.spyOn(useTabStore.persist, 'hasHydrated').mockReturnValue(false)
    let finish: (() => void) | undefined
    vi.spyOn(useTabStore.persist, 'onFinishHydration').mockImplementation((cb) => {
      finish = () => cb(useTabStore.getState())
      return vi.fn()
    })

    const { result } = renderHook(() => useTabSessionHydrated())
    expect(result.current).toBe(false)

    act(() => {
      finish?.()
    })
    expect(result.current).toBe(true)
  })

  it('is true after rehydrate of corrupt memlore-tabs JSON', async () => {
    localStorage.setItem('memlore-tabs', '{not json')
    await useTabStore.persist.rehydrate()
    const { result } = renderHook(() => useTabSessionHydrated())
    expect(useTabStore.persist.hasHydrated()).toBe(true)
    expect(result.current).toBe(true)
  })

  it('is true after rehydrate when persisted tabs is not an array', async () => {
    localStorage.setItem(
      'memlore-tabs',
      JSON.stringify({ state: { tabs: null, activeTabId: 'x' }, version: 0 }),
    )
    await useTabStore.persist.rehydrate()
    const { result } = renderHook(() => useTabSessionHydrated())
    expect(useTabStore.persist.hasHydrated()).toBe(true)
    expect(result.current).toBe(true)
  })
})

describe('flushTabSession', () => {
  it('writes current tabs and activeTabId to the memlore-tabs key', () => {
    const tab = makeTab({ id: 'flush-tab' })
    seedStore([tab], 'flush-tab')
    localStorage.clear()
    expect(localStorage.getItem('memlore-tabs')).toBeNull()

    flushTabSession()

    const stored = localStorage.getItem('memlore-tabs')
    expect(stored).not.toBeNull()
    const parsed = JSON.parse(stored!) as {
      state: { tabs: { id: string }[]; activeTabId: string }
    }
    expect(parsed.state.tabs[0].id).toBe('flush-tab')
    expect(parsed.state.activeTabId).toBe('flush-tab')
  })

  it('does not persist the seed tab over a still-unread session', () => {
    const unread = makeTab({ id: 'unread-tab', activeView: 'calendar' })
    seedStore([makeTab({ id: 'seed-tab' })], 'seed-tab')
    localStorage.setItem(
      'memlore-tabs',
      JSON.stringify({ state: { tabs: [unread], activeTabId: 'unread-tab' }, version: 0 }),
    )
    vi.spyOn(useTabStore.persist, 'hasHydrated').mockReturnValue(false)

    flushTabSession()

    const parsed = readStoredSession()
    expect(parsed?.tabs[0].id).toBe('unread-tab')
    expect(parsed?.activeTabId).toBe('unread-tab')
  })
})

describe('useFlushTabSessionOnClose', () => {
  const macChrome = osTraits.windowChrome
  const preventDefault = vi.fn()
  const onRequestQuit = vi.fn()

  // Linux and Windows close the window; the macOS test sets its own traits.
  beforeEach(() => {
    osTraits.windowChrome = 'custom-controls'
    preventDefault.mockReset()
    onRequestQuit.mockReset()
    window.addEventListener(REQUEST_QUIT_EVENT, onRequestQuit)
  })

  afterEach(() => {
    osTraits.windowChrome = macChrome
    window.removeEventListener(REQUEST_QUIT_EVENT, onRequestQuit)
  })

  it('on macOS keeps the window and asks to quit instead of storing and closing', async () => {
    osTraits.windowChrome = 'overlay-traffic-lights'
    const flush = vi.fn(() => Promise.resolve())
    const unregister = registerEditorFlush(flush)
    renderHook(() => useFlushTabSessionOnClose())

    await closeHandlers[0]({ preventDefault })
    unregister()

    expect(preventDefault).toHaveBeenCalledTimes(1)
    expect(onRequestQuit).toHaveBeenCalledTimes(1)
    expect(onRequestQuit.mock.calls[0][0].detail).toEqual({ reason: 'window' })
    expect(flush).not.toHaveBeenCalled()
  })

  it('flushes when the Tauri close handler fires', async () => {
    seedStore([makeTab({ id: 'close-tab' })], 'close-tab')
    renderHook(() => useFlushTabSessionOnClose())
    await act(async () => {
      await Promise.resolve()
    })
    localStorage.clear()

    expect(closeHandlers.length).toBeGreaterThan(0)
    act(() => {
      closeHandlers[0]({ preventDefault })
    })

    const parsed = readStoredSession()
    expect(parsed?.tabs[0].id).toBe('close-tab')
    expect(parsed?.activeTabId).toBe('close-tab')
  })

  // Tauri destroys the window once the handler settles, so pending means "stays open".
  describe('with unsaved editor text', () => {
    let unregister = () => {}

    afterEach(() => {
      vi.useRealTimers()
      unregister()
    })

    it('stores the tabs, then keeps the window open until the editors are stored', async () => {
      seedStore([makeTab({ id: 'close-tab' })], 'close-tab')
      renderHook(() => useFlushTabSessionOnClose())
      localStorage.clear()
      let saved = () => {}
      let tabAtFlush: string | undefined
      unregister = registerEditorFlush(() => {
        tabAtFlush = readStoredSession()?.tabs[0].id
        return new Promise<void>((resolve) => {
          saved = resolve
        })
      })

      let closed = false
      const closing = Promise.resolve(closeHandlers[0]({ preventDefault })).then(() => {
        closed = true
      })
      await new Promise((resolve) => setTimeout(resolve))
      expect(tabAtFlush).toBe('close-tab')
      expect(closed).toBe(false)

      saved()
      await closing
      expect(closed).toBe(true)
      expect(preventDefault).not.toHaveBeenCalled()
      expect(onRequestQuit).not.toHaveBeenCalled()
    })

    it.each([
      ['fails', () => Promise.reject(new Error('disk full'))],
      ['never settles', () => new Promise<void>(() => {})],
    ])('still closes, with a warning, when a save %s', async (_, flush) => {
      const warned = vi.spyOn(console, 'warn').mockImplementation(() => {})
      renderHook(() => useFlushTabSessionOnClose())
      vi.useFakeTimers()
      unregister = registerEditorFlush(flush)

      const closing = Promise.resolve(closeHandlers[0]({ preventDefault }))
      await vi.advanceTimersByTimeAsync(3000)

      await expect(closing).resolves.toBeUndefined()
      expect(warned).toHaveBeenCalledTimes(1)
    })
  })

  it('flushes on pagehide', () => {
    seedStore([makeTab({ id: 'hide-tab' })], 'hide-tab')
    renderHook(() => useFlushTabSessionOnClose())
    localStorage.clear()

    act(() => {
      window.dispatchEvent(new Event('pagehide'))
    })

    const parsed = readStoredSession()
    expect(parsed?.tabs[0].id).toBe('hide-tab')
  })

  it('flushes on visibilitychange when the document is hidden', () => {
    seedStore([makeTab({ id: 'hidden-tab' })], 'hidden-tab')
    renderHook(() => useFlushTabSessionOnClose())
    localStorage.clear()

    Object.defineProperty(document, 'visibilityState', {
      configurable: true,
      get: () => 'hidden',
    })
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })

    const parsed = readStoredSession()
    expect(parsed?.tabs[0].id).toBe('hidden-tab')
  })
})
