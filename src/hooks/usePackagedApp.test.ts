import { renderHook, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }))

import { invoke } from '@tauri-apps/api/core'

const mockedInvoke = vi.mocked(invoke)

/** A fresh module per case: the answer is cached for the whole launch. */
async function answerWith(value: unknown) {
  vi.resetModules()
  mockedInvoke.mockReset()
  mockedInvoke.mockResolvedValue(value)
  const { usePackagedApp, getPackagedApp } = await import('./usePackagedApp')
  const { result } = renderHook(() => usePackagedApp())
  await waitFor(() => expect(mockedInvoke).toHaveBeenCalledWith('is_packaged_app'))
  // Past the answer and the notification it causes.
  await new Promise((resolve) => setTimeout(resolve, 0))
  return { usePackagedApp, getPackagedApp, result }
}

describe('usePackagedApp', () => {
  beforeEach(() => {
    mockedInvoke.mockReset()
  })

  it('reports the packaged build, and asks the backend once per launch', async () => {
    const { usePackagedApp, getPackagedApp, result } = await answerWith(true)
    await waitFor(() => expect(result.current).toBe(true))
    expect(getPackagedApp()).toBe(true)

    expect(renderHook(() => usePackagedApp()).result.current).toBe(true)
    expect(mockedInvoke).toHaveBeenCalledTimes(1)
  })

  it.each([null, undefined, 'false', 'true', 1, {}])(
    'treats the non-boolean answer %j as not packaged',
    async (value) => {
      const { getPackagedApp, result } = await answerWith(value)
      expect(result.current).toBe(false)
      expect(getPackagedApp()).toBe(false)
    },
  )
})
