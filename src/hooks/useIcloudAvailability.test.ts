import { act, renderHook } from '@testing-library/react'
import { expect, it, vi } from 'vitest'

vi.mock('../lib/tauri', () => ({ icloudAvailability: vi.fn() }))

import { icloudAvailability, type IcloudAvailability } from '../lib/tauri'
import { useIcloudAvailability } from './useIcloudAvailability'

it('ignores the answer about the old folder when it arrives after the new one', async () => {
  let answerOld!: (value: IcloudAvailability) => void
  vi.mocked(icloudAvailability)
    .mockReturnValueOnce(new Promise((resolve) => (answerOld = resolve)))
    .mockResolvedValueOnce({ available: true, path: 'D:\\iCloudDrive' })

  const { result } = renderHook(() => useIcloudAvailability())
  await act(() => result.current.refresh())
  await act(async () => answerOld({ available: false, path: '\\\\offline\\iCloudDrive' }))

  expect(result.current).toMatchObject({
    available: true,
    path: 'D:\\iCloudDrive',
    loading: false,
  })
})
