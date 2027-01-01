import { describe, it, expect, beforeEach, vi } from 'vitest'
import { act, renderHook } from '@testing-library/react'

// Mock the boundary before importing the hook — never hit the real backend.
vi.mock('../lib/tauri', () => ({
  renderRecoverySheet: vi.fn(),
  exportStatsFile: vi.fn(),
}))

import { exportStatsFile, renderRecoverySheet } from '../lib/tauri'
import { RECOVERY_SHEET_FILE_NAME, useRecoverySheet } from './useRecoverySheet'

const mockedRender = vi.mocked(renderRecoverySheet)
const mockedWrite = vi.mocked(exportStatsFile)

const MNEMONIC = Array.from({ length: 24 }, (_, i) => `word${i + 1}`)
const SHEET_BYTES = new Uint8Array([60, 104, 116, 109, 108, 62])

describe('useRecoverySheet', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  it('starts idle', () => {
    const { result } = renderHook(() => useRecoverySheet())
    expect(result.current.status).toEqual({ kind: 'idle' })
  })

  it('renders the sheet and reports the path the user picked', async () => {
    mockedRender.mockResolvedValue(SHEET_BYTES)
    mockedWrite.mockResolvedValue('/Users/me/Desktop/sheet.pdf')

    const { result } = renderHook(() => useRecoverySheet())
    let outcome
    await act(async () => {
      outcome = await result.current.saveSheet(MNEMONIC)
    })

    // The command takes the words as one space-separated string.
    expect(mockedRender).toHaveBeenCalledWith(MNEMONIC.join(' '))
    // The page only suggests a name — the user chooses the location.
    expect(mockedWrite).toHaveBeenCalledWith(RECOVERY_SHEET_FILE_NAME, SHEET_BYTES)
    expect(outcome).toEqual({ kind: 'saved', path: '/Users/me/Desktop/sheet.pdf' })
    expect(result.current.status).toEqual({ kind: 'saved', path: '/Users/me/Desktop/sheet.pdf' })
  })

  it('reports cancelled when the user dismisses the dialog', async () => {
    mockedRender.mockResolvedValue(SHEET_BYTES)
    mockedWrite.mockResolvedValue(null)

    const { result } = renderHook(() => useRecoverySheet())
    let outcome
    await act(async () => {
      outcome = await result.current.saveSheet(MNEMONIC)
    })

    expect(outcome).toEqual({ kind: 'cancelled' })
    expect(result.current.status).toEqual({ kind: 'cancelled' })
  })

  it('surfaces a render failure without ever opening the save dialog', async () => {
    // Tauri rejects with plain strings.
    mockedRender.mockRejectedValue('render_recovery_sheet: invalid mnemonic')

    const { result } = renderHook(() => useRecoverySheet())
    let outcome
    await act(async () => {
      outcome = await result.current.saveSheet(MNEMONIC)
    })

    expect(mockedWrite).not.toHaveBeenCalled()
    expect(outcome).toEqual({
      kind: 'error',
      message: 'render_recovery_sheet: invalid mnemonic',
    })
  })

  it('surfaces a write failure', async () => {
    mockedRender.mockResolvedValue(SHEET_BYTES)
    mockedWrite.mockRejectedValue(new Error('Failed to write /nope/sheet.pdf'))

    const { result } = renderHook(() => useRecoverySheet())
    await act(async () => {
      await result.current.saveSheet(MNEMONIC)
    })

    expect(result.current.status).toEqual({
      kind: 'error',
      message: 'Failed to write /nope/sheet.pdf',
    })
  })
})
