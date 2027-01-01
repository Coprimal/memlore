/**
 * Tests for `useUninstall`.
 *
 * Project rule: never call the real backend — the `../lib/tauri` wrappers are
 * mocked. `uninstallApp` is genuinely destructive, so the mock is the only
 * thing standing between this suite and the developer's own vault.
 */
import { act, renderHook } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type * as TauriModule from '../lib/tauri'
import type { UninstallPreview } from '../lib/tauri'

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }))

vi.mock('../lib/tauri', async () => {
  const actual = await vi.importActual<typeof TauriModule>('../lib/tauri')
  return { ...actual, uninstallPreview: vi.fn(), uninstallApp: vi.fn() }
})

import * as tauri from '../lib/tauri'
import { useUninstall } from './useUninstall'

const PREVIEW: UninstallPreview = {
  paths: [
    '/Users/tester/Library/Application Support/app.memlore',
    '/Users/tester/Library/Caches/app.memlore',
  ],
  skipped: [],
  dataKept: null,
  totalBytes: 1_234_567,
  appPath: '/Applications/Memlore.app',
  appRemovable: true,
  platform: 'macos',
}

describe('useUninstall', () => {
  beforeEach(() => {
    vi.mocked(tauri.uninstallPreview).mockReset()
    vi.mocked(tauri.uninstallApp).mockReset()
  })

  // Unconditional: an assertion that throws inside a fake-timer test would
  // otherwise leak fake timers into every later file in this worker.
  afterEach(() => {
    vi.useRealTimers()
  })

  it.each([
    { dataKept: null, eraseData: true },
    { dataKept: 'store_version', eraseData: false },
    { dataKept: 'installer_version', eraseData: false },
    { dataKept: 'unknown', eraseData: false },
  ] as const)(
    'asks to erase the data only when the preview said so ($dataKept)',
    async ({ dataKept, eraseData }) => {
      vi.mocked(tauri.uninstallPreview).mockResolvedValue({ ...PREVIEW, dataKept })
      vi.mocked(tauri.uninstallApp).mockResolvedValue(undefined)
      const { result } = renderHook(() => useUninstall())
      await act(async () => {
        await result.current.load()
      })

      for (const removeAppBundle of [true, false]) {
        await act(async () => {
          await result.current.run(removeAppBundle)
        })
        expect(tauri.uninstallApp).toHaveBeenLastCalledWith(removeAppBundle, eraseData)
      }
    },
  )

  it('flags a stall when the app fails to quit, so the modal can release the user', async () => {
    vi.useFakeTimers()
    vi.mocked(tauri.uninstallApp).mockReturnValue(new Promise<void>(() => {}))
    const { result } = renderHook(() => useUninstall())

    act(() => {
      void result.current.run(true)
    })
    act(() => {
      vi.advanceTimersByTime(10_000)
    })

    expect(result.current.stalled).toBe(true)
    expect(result.current.running).toBe(true)
  })

  it.each([
    // Cancel in the native OS confirmation: not an error to show.
    { refusal: 'uninstall: cancelled', error: null },
    { refusal: 'uninstall: nothing to remove', error: 'uninstall: nothing to remove' },
  ])(
    'cancels the stall watchdog when the backend refuses ($refusal)',
    async ({ refusal, error }) => {
      vi.useFakeTimers()
      vi.mocked(tauri.uninstallApp).mockRejectedValue(refusal)
      const { result } = renderHook(() => useUninstall())

      await act(async () => {
        await result.current.run(true)
      })
      act(() => {
        vi.advanceTimersByTime(30_000)
      })

      // No preview was loaded, so nothing told the user that data goes: never ask to erase.
      expect(tauri.uninstallApp).toHaveBeenLastCalledWith(true, false)
      expect(result.current.stalled).toBe(false)
      expect(result.current.running).toBe(false)
      expect(result.current.error).toBe(error)
    },
  )

  it('surfaces skipped paths so an incomplete wipe is visible', async () => {
    const partial: UninstallPreview = {
      ...PREVIEW,
      skipped: ['/data-volume/app.memlore'],
    }
    vi.mocked(tauri.uninstallPreview).mockResolvedValue(partial)
    const { result } = renderHook(() => useUninstall())

    await act(async () => {
      await result.current.load()
    })

    expect(result.current.preview?.skipped).toEqual(['/data-volume/app.memlore'])
  })

  it('keeps a stale error from masking a later successful load', async () => {
    vi.mocked(tauri.uninstallPreview).mockRejectedValueOnce('boom').mockResolvedValue(PREVIEW)
    const { result } = renderHook(() => useUninstall())

    await act(async () => {
      await result.current.load()
    })
    expect(result.current.error).toContain('boom')

    await act(async () => {
      await result.current.load()
    })
    expect(result.current.error).toBeNull()
    expect(result.current.preview).toEqual(PREVIEW)
  })
})
