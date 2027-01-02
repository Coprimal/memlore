import {
  gdriveDisconnectAbandonedJoin,
  type CloudProviderKind,
  type GdriveConnectOutcome,
} from './tauri'

/**
 * Disconnect a cloud that an abandoned join left connected on a device without
 * a journal. Only there: for a journal this would throw its sync settings away
 * (and revoke the Google sign-in), so the backend checks. Best effort.
 */
export async function disconnectAbandonedConnect(): Promise<void> {
  try {
    await gdriveDisconnectAbandonedJoin()
  } catch (err) {
    console.warn('disconnectAbandonedConnect failed:', err)
  }
}

/** A set-up or join refused because this device has a journal already. */
export function isJournalExistsError(raw: string): boolean {
  return (
    // `ALREADY_SET_UP_ERROR` in the engine's `vault/setup.rs`.
    raw.includes('encryption is already configured') ||
    // `ALREADY_CONNECTED` in `commands/cloud.rs`: only a journal stays connected.
    raw.includes('Disconnect the current provider first')
  )
}

/**
 * i18n key (namespace `auth`) for a join that the cloud stopped, else `null`.
 * The texts are those of the engine's `vault/onboard.rs`, which has no codes
 * for them (the test reads them from that file).
 */
export function joinCloudErrorKey(raw: string): string | null {
  // Another try cannot help with these two.
  if (raw.includes('was rotated by another device while re-pairing')) {
    return 'onboard.error_phrase_changed'
  }
  if (raw.startsWith('Cloud vault is missing the recovery slot')) {
    return 'onboard.error_no_recovery_data'
  }
  return CLOUD_RETRY.some((text) => text.test(raw)) ? 'onboard.error_cloud' : null
}

/** The same button finishes the join once the cloud answers. */
const CLOUD_RETRY = [
  /while re-pairing/,
  /^Could not re-verify the cloud vault/,
  /^onboard_complete: failed to read _content\.json from cloud/,
  /^Cloud recovery control: /,
  /^Cloud vault _meta\.json is missing/,
  /^An authoritative recovery is active/,
  // A `SyncError` as it is.
  /^(not found|io|network): /,
]

/** How WelcomeScreen should start an "I already have a journal" connect. */
export type ExistingCloudConnectPlan =
  | { kind: 'gdrive' }
  | { kind: 'folder'; provider: 'icloud' | 'local'; rootPath: string }
  | { kind: 'folder_required' }

/** Next screen / side-effect after an Unset-mode connect outcome. */
export type UnsetConnectRoute =
  | { action: 'onboard-existing' }
  | { action: 'cloud-empty-prompt' }
  | { action: 'force-re-pair'; reason: string }
  | { action: 'error'; key: 'v1_wiped' | 'unexpected_ready' | 'generic' }

/**
 * Decide OAuth vs folder connect vs a local-folder validation error.
 * iCloud does not need a user-picked path — the backend resolves the root.
 */
export function planExistingCloudConnect(
  provider: CloudProviderKind,
  rootPath: string | null | undefined,
): ExistingCloudConnectPlan {
  if (provider === 'gdrive') return { kind: 'gdrive' }
  if (provider === 'local' && !rootPath) return { kind: 'folder_required' }
  return { kind: 'folder', provider, rootPath: rootPath ?? '' }
}

/** Same outcome switch WelcomeScreen used for Drive OAuth — now provider-agnostic. */
export function routeUnsetConnectOutcome(outcome: GdriveConnectOutcome): UnsetConnectRoute {
  switch (outcome.outcome) {
    case 'needs_onboarding':
      return { action: 'onboard-existing' }
    case 'needs_first_time_setup':
      return { action: 'cloud-empty-prompt' }
    case 'needs_force_re_pair':
      return { action: 'force-re-pair', reason: outcome.reason }
    case 'v1_wiped_reconnect_required':
      return { action: 'error', key: 'v1_wiped' }
    case 'ready':
      return { action: 'error', key: 'unexpected_ready' }
    default:
      return { action: 'error', key: 'generic' }
  }
}

/** Cancel is OAuth-only — folder connect never waits on a browser callback. */
export function shouldShowExistingCloudCancel(
  provider: CloudProviderKind,
  isAwaitingCallback: boolean,
): boolean {
  return provider === 'gdrive' && isAwaitingCallback
}
