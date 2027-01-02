import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { invoke as tauriInvoke } from '@tauri-apps/api/core'
import { REFUSED_WHILE_LOCKED_EVENT, VAULT_LOCKED, invoke } from './invoke'

describe('invoke', () => {
  const refused = vi.fn()
  beforeEach(() => {
    vi.resetAllMocks()
    window.addEventListener(REFUSED_WHILE_LOCKED_EVENT, refused)
  })
  afterEach(() => window.removeEventListener(REFUSED_WHILE_LOCKED_EVENT, refused))

  it('tells the page about a call that was refused because the app is locked', async () => {
    vi.mocked(tauriInvoke).mockRejectedValue(VAULT_LOCKED)

    await expect(invoke('list_journals', { activeVaultId: null })).rejects.toBe(VAULT_LOCKED)

    expect(refused).toHaveBeenCalledTimes(1)
  })

  it('passes any other error on without a word', async () => {
    const error = new Error('disk full')
    vi.mocked(tauriInvoke).mockRejectedValue(error)

    await expect(invoke('list_journals')).rejects.toBe(error)

    expect(refused).not.toHaveBeenCalled()
  })
})
