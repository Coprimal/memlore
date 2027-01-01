import { act, renderHook, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

const osTraits = vi.hoisted(() => ({ unlockKind: 'windows_hello' as string | null }))
vi.mock('../lib/platform', () => ({ osTraits, isWeb: false }))
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }))

import { invoke } from '@tauri-apps/api/core'
import { useSettingsStore } from '../stores/settingsStore'
import { useMoveWindowsHello } from './useMoveWindowsHello'

const mockedInvoke = vi.mocked(invoke)

/** What the backend answers next, per command. A function may throw. */
let backend: Record<string, () => unknown>

const enabled = () => useSettingsStore.getState().isBiometricEnabled

async function settle() {
  await act(() => new Promise((resolve) => setTimeout(resolve, 0)))
}

describe('useMoveWindowsHello', () => {
  beforeEach(() => {
    osTraits.unlockKind = 'windows_hello'
    useSettingsStore.setState({ isBiometricEnabled: true })
    backend = {
      windows_hello_in_other_install: () => true,
      is_biometric_unlock_enabled: () => true,
      move_windows_hello_here: () => undefined,
    }
    mockedInvoke.mockReset()
    mockedInvoke.mockImplementation(async (command) => backend[command as string]?.())
  })

  it.each([
    { name: 'true', kind: 'windows_hello', on: true, answer: true, expected: true },
    { name: 'a string', kind: 'windows_hello', on: true, answer: 'true', expected: false },
    { name: 'Hello turned off', kind: 'windows_hello', on: false, answer: true, expected: false },
    { name: 'another OS', kind: 'touch_id', on: true, answer: true, expected: false },
  ])(
    'offers the move only for Hello that another install holds: $name',
    async ({ kind, on, answer, expected }) => {
      osTraits.unlockKind = kind
      useSettingsStore.setState({ isBiometricEnabled: on })
      backend.windows_hello_in_other_install = () => answer
      const { result } = renderHook(() => useMoveWindowsHello())
      await settle()
      expect(result.current.inOtherInstall).toBe(expected)
    },
  )

  it('does not guess while the backend has not answered', async () => {
    let answer: (held: boolean) => void = () => {}
    backend.windows_hello_in_other_install = () => new Promise((resolve) => (answer = resolve))
    const { result } = renderHook(() => useMoveWindowsHello())
    await settle()
    expect(result.current.inOtherInstall).toBeNull()
    await act(async () => answer(false))
    expect(result.current.inOtherInstall).toBe(false)
  })

  it('a move makes this install the owner', async () => {
    const { result } = renderHook(() => useMoveWindowsHello())
    await waitFor(() => expect(result.current.inOtherInstall).toBe(true))
    await act(async () => expect(await result.current.moveHere()).toBe(true))
    expect(result.current.inOtherInstall).toBe(false)
    expect(enabled()).toBe(true)
  })

  it.each([
    { name: 'cancelled: the other install keeps it', other: true, on: true },
    { name: 'failed late: no install has it, the old slot stays', other: false, on: true },
    { name: 'password changed meanwhile: Hello is off', other: false, on: false },
  ])('a failed move shows what the backend now says ($name)', async ({ other, on }) => {
    const { result } = renderHook(() => useMoveWindowsHello())
    await waitFor(() => expect(result.current.inOtherInstall).toBe(true))
    backend.move_windows_hello_here = () => {
      throw new Error('cancelled')
    }
    backend.windows_hello_in_other_install = () => other
    backend.is_biometric_unlock_enabled = () => on
    await act(async () => expect(await result.current.moveHere()).toBe(false))
    await settle()
    expect(result.current.inOtherInstall).toBe(other)
    expect(enabled()).toBe(on)
  })
})
