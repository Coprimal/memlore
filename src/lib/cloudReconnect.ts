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
      left: ConnectionLeft
      rePairReason: string | null
    }

/** What is left of the connection that the device had when a new one failed. */
export type ConnectionLeft =
  /** It was not touched, or there was none. */
  | 'untouched'
  /** It was cut and is there again. */
  | 'restored'
  /** The device is connected, but to another place than before. */
  | 'elsewhere'
  | 'disconnected'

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
    return { kind: 'failed', error, left: 'untouched', rePairReason: null }
  }
  if (isSamePlace(old, target)) return { kind: 'unchanged' }
  if (old.connected && old.provider === 'gdrive' && target.provider !== 'gdrive') {
    return { kind: 'failed', error: LEAVES_GOOGLE_DRIVE, left: 'untouched', rePairReason: null }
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
): Promise<{ left: ConnectionLeft; rePairReason: string | null }> {
  if (!old.connected) return { left: 'untouched', rePairReason: null }
  const compare = (now: GDriveStatus): 'same' | 'elsewhere' | 'disconnected' => {
    if (!now.connected) return 'disconnected'
    return now.provider === old.provider && now.rootPath === old.rootPath ? 'same' : 'elsewhere'
  }
  let rePairReason: string | null = null
  try {
    const now = await backend.getStatus()
    const left = compare(now)
    if (left === 'same') return { left: 'untouched', rePairReason }
    // A Google sign-in cannot be put back, and a folder only when it is known.
    const provider = old.provider
    if (!old.rootPath || (provider !== 'local' && provider !== 'icloud'))
      return { left, rePairReason }
    if (now.connected) await backend.disconnect()
    for (let tries = 1; ; tries++) {
      try {
        const outcome = await backend.connect({ provider, path: old.rootPath })
        if (outcome.outcome === 'needs_force_re_pair') rePairReason = outcome.reason
        break
      } catch (e) {
        if (tries === RESTORE_TRIES || !String(e).includes(SYNC_IN_PROGRESS)) throw e
        await backend.wait()
      }
    }
  } catch (e) {
    console.error('reconnectCloud: the old connection was not restored:', e)
  }
  // Asked in every case: the backend finds iCloud Drive itself, which can be
  // another folder by now, and an error can come after a connection was stored.
  const left = await backend.getStatus().then(compare, () => 'disconnected' as const)
  return { left: left === 'same' ? 'restored' : left, rePairReason }
}

/**
 * The i18n key for a failed reconnect. `errorKey` is the one for its reason, whose
 * text may say that nothing was changed: true only for an untouched connection.
 */
export function reconnectFailureKey(left: ConnectionLeft, errorKey: string): string {
  if (left === 'untouched') return errorKey
  const key = 'auth:force_re_pair.reconnect.'
  if (left !== 'restored') return `${key}${left}`
  // Says what to do next, and nothing about the connection.
  if (errorKey === 'settings:gdrive.errors.v1_wiped_reconnect') return errorKey
  if (errorKey === 'settings:cloud.errors.other_vault') return `${key}restored_other_vault`
  if (errorKey === 'settings:cloud.errors.not_empty') return `${key}restored_not_empty`
  return `${key}restored`
}
