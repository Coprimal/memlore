import type { CloudProviderKind, GDriveStatus, GdriveConnectOutcome } from './tauri'

export interface CloudPlace {
  provider: CloudProviderKind
  /** The sync folder. For a target iCloud the iCloud Drive folder that holds it. */
  path: string | null
}

export type ReconnectResult =
  | { kind: 'connected'; rePairReason: string | null }
  /** The device is connected there already; nothing was done. */
  | { kind: 'unchanged' }
  | {
      kind: 'failed'
      /** What the backend threw, or the outcome it cannot go on from. */
      error: unknown
      /** True when the device lost the connection it had. */
      disconnected: boolean
      rePairReason: string | null
    }

export interface ReconnectBackend {
  getStatus: () => Promise<GDriveStatus>
  disconnect: () => Promise<void>
  connect: (place: CloudPlace) => Promise<GdriveConnectOutcome>
  /** Waits before the old place is tried again while a sync runs. */
  wait: () => Promise<void>
}

/** Connecting away from Google Drive would need a disconnect, which revokes its sign-in. */
export const LEAVES_GOOGLE_DRIVE = 'Disconnect the current provider first'

const SYNC_IN_PROGRESS = 'sync_in_progress'
const RESTORE_TRIES = 5

/** Whether `status` is connected to `target`. */
export function isSamePlace(status: GDriveStatus, target: CloudPlace): boolean {
  if (!status.connected || status.provider !== target.provider) return false
  if (target.provider === 'gdrive') return false // signs in again
  if (target.provider === 'local') return status.rootPath === target.path
  // The sync folder lies directly in the iCloud Drive folder. Not known: iCloud
  // Drive is not there, so there is nothing to change to.
  return !target.path || status.rootPath?.replace(/[\\/][^\\/]+$/, '') === target.path
}

/**
 * Connects the cloud of this device's vault to `target`, and puts the connection
 * it had back when that fails: a folder connect is refused while anything is
 * connected, so the old one must go first. Never rejects.
 */
export async function reconnectCloud(
  target: CloudPlace,
  backend: ReconnectBackend,
): Promise<ReconnectResult> {
  let old: GDriveStatus
  try {
    old = await backend.getStatus()
  } catch (error) {
    return { kind: 'failed', error, disconnected: false, rePairReason: null }
  }
  if (isSamePlace(old, target)) return { kind: 'unchanged' }
  if (old.connected && old.provider === 'gdrive' && target.provider !== 'gdrive') {
    return { kind: 'failed', error: LEAVES_GOOGLE_DRIVE, disconnected: false, rePairReason: null }
  }

  let error: unknown
  try {
    if (old.connected && target.provider !== 'gdrive') await backend.disconnect()
    const outcome = await backend.connect(target)
    if (outcome.outcome === 'ready') return { kind: 'connected', rePairReason: null }
    if (outcome.outcome === 'needs_force_re_pair')
      return { kind: 'connected', rePairReason: outcome.reason }
    error = outcome.outcome
  } catch (e) {
    error = e
  }
  return { kind: 'failed', error, ...(await restore(old, backend)) }
}

async function restore(
  old: GDriveStatus,
  backend: ReconnectBackend,
): Promise<{ disconnected: boolean; rePairReason: string | null }> {
  if (!old.connected) return { disconnected: false, rePairReason: null }
  const isOld = (status: GDriveStatus) =>
    status.connected && status.provider === old.provider && status.rootPath === old.rootPath
  try {
    const now = await backend.getStatus()
    if (isOld(now)) return { disconnected: false, rePairReason: null }
    // A Google sign-in cannot be put back, and a folder only when it is known.
    const provider = old.provider
    if (!old.rootPath || (provider !== 'local' && provider !== 'icloud'))
      return { disconnected: !now.connected, rePairReason: null }
    if (now.connected) await backend.disconnect()
    for (let tries = 1; ; tries++) {
      try {
        const outcome = await backend.connect({ provider, path: old.rootPath })
        if (outcome.outcome === 'ready') return { disconnected: false, rePairReason: null }
        if (outcome.outcome === 'needs_force_re_pair')
          return { disconnected: false, rePairReason: outcome.reason }
        break
      } catch (e) {
        if (tries === RESTORE_TRIES || !String(e).includes(SYNC_IN_PROGRESS)) throw e
        await backend.wait()
      }
    }
  } catch (e) {
    console.error('reconnectCloud: the old connection was not restored:', e)
  }
  // An error can also come after the connection was stored.
  const connected = await backend.getStatus().then(isOld, () => false)
  return { disconnected: !connected, rePairReason: null }
}
