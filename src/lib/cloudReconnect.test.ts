import { describe, expect, it, vi } from 'vitest'
import { isSamePlace, reconnectCloud, reconnectFailureKey, type CloudPlace } from './cloudReconnect'
import type { GDriveStatus, GdriveConnectOutcome } from './tauri'

const OLD: GDriveStatus = { connected: true, provider: 'local', rootPath: '/old' }
const NEW: CloudPlace = { provider: 'local', path: '/new' }
const READY: GdriveConnectOutcome = { outcome: 'ready' }

/** A backend that refuses like the real one. `answers` per path, default ready. */
function fakeBackend(
  start: GDriveStatus,
  answers: Record<string, (GdriveConnectOutcome | Error | string)[]>,
) {
  let status = start
  const backend = {
    getStatus: vi.fn(async () => status),
    disconnect: vi.fn(async () => {
      status = { connected: false, provider: null }
    }),
    connect: vi.fn(async ({ provider, path }: CloudPlace) => {
      if (status.connected && provider !== 'gdrive') throw 'Disconnect the current provider first'
      const answer = answers[path ?? provider]?.shift() ?? READY
      if (typeof answer === 'string' || answer instanceof Error) throw answer
      if (answer.outcome === 'ready' || answer.outcome === 'needs_force_re_pair')
        status = { connected: true, provider, rootPath: path ?? undefined }
      return answer
    }),
    wait: vi.fn(async () => {}),
  }
  return { backend, status: () => status }
}

describe('reconnectCloud', () => {
  it('connects another place and reports the rotation it finds', async () => {
    const { backend, status } = fakeBackend(OLD, {
      '/new': [{ outcome: 'needs_force_re_pair', reason: 'vault_rotated', cloud_epoch: 2 }],
    })
    expect(await reconnectCloud(NEW, backend)).toEqual({
      kind: 'connected',
      rePairReason: 'vault_rotated',
    })
    expect(status().rootPath).toBe('/new')
  })

  it('puts the old connection back when the new place is refused', async () => {
    for (const refusal of [
      'CLOUD_HOLDS_OTHER_VAULT: another journal already syncs here',
      { outcome: 'v1_wiped_reconnect_required' } as GdriveConnectOutcome,
    ]) {
      const { backend, status } = fakeBackend(OLD, { '/new': [refusal] })
      expect(await reconnectCloud(NEW, backend)).toMatchObject({
        kind: 'failed',
        left: 'restored',
      })
      expect(status()).toEqual(OLD)
    }
  })

  it('waits for a running sync when it puts the old connection back', async () => {
    const busy = 'sync_in_progress'
    const { backend, status } = fakeBackend(OLD, { '/new': [busy], '/old': [busy, busy] })
    expect(await reconnectCloud(NEW, backend)).toMatchObject({ error: busy, left: 'restored' })
    expect(status()).toEqual(OLD)
  })

  it('says so when the old connection cannot be put back', async () => {
    const { backend } = fakeBackend(OLD, { '/new': ['refused'], '/old': ['folder is gone'] })
    expect(await reconnectCloud(NEW, backend)).toMatchObject({
      kind: 'failed',
      error: 'refused',
      left: 'disconnected',
    })
  })

  it('goes back from a new place that failed after it was connected', async () => {
    const { backend, status } = fakeBackend(OLD, {})
    backend.connect.mockImplementationOnce(async () => {
      await backend.disconnect()
      await backend.connect(NEW)
      throw 'keyring fingerprint check failed'
    })
    expect(await reconnectCloud(NEW, backend)).toMatchObject({ kind: 'failed', left: 'restored' })
    expect(status()).toEqual(OLD)
  })

  it('does not call an iCloud folder that moved the place from before', async () => {
    const icloud: GDriveStatus = { connected: true, provider: 'icloud', rootPath: '/old/Memlore' }
    const { backend } = fakeBackend(icloud, { '/new': ['refused'] })
    const status = { connected: true, provider: 'icloud', rootPath: '/moved/Memlore' }
    backend.getStatus
      .mockResolvedValueOnce(icloud)
      .mockResolvedValueOnce({ connected: false })
      .mockResolvedValueOnce(status)
    expect(await reconnectCloud(NEW, backend)).toMatchObject({ kind: 'failed', left: 'elsewhere' })
  })

  it('says that nothing was changed only for an untouched connection', () => {
    const reason = 'settings:cloud.errors.other_vault'
    expect(reconnectFailureKey('untouched', reason)).toBe(reason)
    for (const left of ['restored', 'elsewhere', 'disconnected'] as const)
      expect(reconnectFailureKey(left, reason)).toMatch(/^auth:force_re_pair\.reconnect\./)
  })

  it('asks for another try after an old keyring format was cleaned up', () => {
    const reason = 'settings:gdrive.errors.v1_wiped_reconnect'
    expect(reconnectFailureKey('untouched', reason)).toBe(reason)
    expect(reconnectFailureKey('restored', reason)).toBe(reason)
    expect(reconnectFailureKey('disconnected', reason)).not.toBe(reason)
  })

  it('keeps the folder while a Google sign-in is open and given up', async () => {
    const { backend, status } = fakeBackend(OLD, { gdrive: ['OAuth callback timed out'] })
    const result = await reconnectCloud({ provider: 'gdrive', path: null }, backend)
    expect(result).toMatchObject({ kind: 'failed', left: 'untouched' })
    expect(status()).toEqual(OLD)
    expect(backend.disconnect).not.toHaveBeenCalled()
  })

  it('never revokes a Google sign-in for another place', async () => {
    const drive: GDriveStatus = { connected: true, provider: 'gdrive' }
    const { backend, status } = fakeBackend(drive, {})
    expect(await reconnectCloud(NEW, backend)).toMatchObject({
      kind: 'failed',
      left: 'untouched',
    })
    expect(status()).toEqual(drive)
    expect(backend.disconnect).not.toHaveBeenCalled()
  })

  it('gives the reason when the device had no connection to lose', async () => {
    const { backend } = fakeBackend({ connected: false }, { '/new': ['refused'] })
    expect(await reconnectCloud(NEW, backend)).toMatchObject({
      error: 'refused',
      left: 'untouched',
    })
  })

  it('does nothing when the device is connected there', async () => {
    const { backend } = fakeBackend(OLD, {})
    expect(await reconnectCloud({ provider: 'local', path: '/old' }, backend)).toEqual({
      kind: 'unchanged',
    })
    expect(backend.disconnect).not.toHaveBeenCalled()
  })
})

describe('isSamePlace', () => {
  it('compares the iCloud Drive folder, which can be moved on Windows', () => {
    const status: GDriveStatus = {
      connected: true,
      provider: 'icloud',
      rootPath: 'C:\\Users\\me\\iCloudDrive\\Memlore',
    }
    const at = (path: string | null) => isSamePlace(status, { provider: 'icloud', path })
    expect(at('C:\\Users\\me\\iCloudDrive')).toBe(true)
    expect(at('D:\\iCloudDrive')).toBe(false)
    expect(at('')).toBe(true)
  })
})
