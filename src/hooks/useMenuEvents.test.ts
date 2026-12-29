import { renderHook } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { registerEditorFlush } from '../lib/editorFlush'
import { makeDefaultTab, useTabStore } from '../stores/tabStore'
import { useMenuEvents } from './useMenuEvents'

const { menuHandlers, invoke } = vi.hoisted(() => ({
  menuHandlers: new Map<string, () => void>(),
  invoke: vi.fn(),
}))

vi.mock('@tauri-apps/api/core', () => ({ invoke }))

vi.mock('@tauri-apps/api/event', () => ({
  listen: (event: string, handler: () => void) => {
    menuHandlers.set(event, handler)
    return Promise.resolve(() => {})
  },
}))

vi.mock('./useSync', () => ({ useSync: () => ({ syncNow: vi.fn() }) }))

// Rust ends the process on `quit_app` without unmounting React.
describe('menu:quit', () => {
  let unregister = () => {}

  beforeEach(() => {
    menuHandlers.clear()
    invoke.mockReset().mockResolvedValue(null)
  })

  afterEach(() => {
    vi.useRealTimers()
    vi.restoreAllMocks()
    unregister()
    localStorage.clear()
  })

  it('stores the tabs, then quits only once the editors are stored', async () => {
    useTabStore.setState({
      tabs: [{ ...makeDefaultTab(), id: 'quit-tab' }],
      activeTabId: 'quit-tab',
    })
    renderHook(() => useMenuEvents())
    localStorage.clear()
    let saved = () => {}
    unregister = registerEditorFlush(
      () =>
        new Promise<void>((resolve) => {
          saved = resolve
        }),
    )

    menuHandlers.get('menu:quit')?.()
    await new Promise((resolve) => setTimeout(resolve))
    expect(localStorage.getItem('memlore-tabs')).toContain('quit-tab')
    expect(invoke).not.toHaveBeenCalled()

    saved()
    await vi.waitFor(() => expect(invoke.mock.calls).toEqual([['quit_app']]))
  })

  it.each([
    ['fails', () => Promise.reject(new Error('disk full'))],
    ['never settles', () => new Promise<void>(() => {})],
  ])('still quits when a save %s', async (_, flush) => {
    vi.spyOn(console, 'warn').mockImplementation(() => {})
    renderHook(() => useMenuEvents())
    vi.useFakeTimers()
    unregister = registerEditorFlush(flush)

    menuHandlers.get('menu:quit')?.()
    await vi.advanceTimersByTimeAsync(3000)

    expect(invoke.mock.calls).toEqual([['quit_app']])
  })

  it('still stores the editors and quits when the tabs cannot be stored', async () => {
    vi.spyOn(console, 'warn').mockImplementation(() => {})
    renderHook(() => useMenuEvents())
    const flush = vi.fn(() => Promise.resolve())
    unregister = registerEditorFlush(flush)
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('quota exceeded')
    })

    menuHandlers.get('menu:quit')?.()

    await vi.waitFor(() => expect(invoke.mock.calls).toEqual([['quit_app']]))
    expect(flush).toHaveBeenCalledTimes(1)
  })
})
