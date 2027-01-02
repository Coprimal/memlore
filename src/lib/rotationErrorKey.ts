/** Another rotation on this device is unfinished; the engine started nothing. */
const ROTATION_ACTIVE_KEY = 'settings:security.secure_wizard.errors.rotation_active'

/**
 * The wizard's message for a failed key rotation or phrase reset. Matches the
 * errors of `src-tauri/src/commands/crypto.rs` that the user can act on;
 * anything else gets `fallback`.
 */
export function rotationErrorKey(error: string | undefined, fallback: string): string {
  if (error === 'sync_in_progress') return 'settings:security.secure_wizard.errors.sync_in_progress'
  if (error?.startsWith('No cloud provider is connected')) {
    return 'settings:security.secure_wizard.errors.needs_cloud'
  }
  // `ROTATION_ALREADY_ACTIVE_ERROR` in the engine's `sync/rotation/mod.rs`.
  if (error?.startsWith('A key rotation is already in progress on this device')) {
    return ROTATION_ACTIVE_KEY
  }
  return fallback
}

/**
 * A revoke that failed and may have left a half-done rotation behind. Never
 * answer it with "try again": the engine refuses a second rotation on top of an
 * unfinished one (`rotation_preflight`).
 */
const REVOKE_UNFINISHED_KEY = 'settings:security.secure_wizard.revoke.unfinished'

/** The password was not changed because a rotation on this device is unfinished. */
const PASSWORD_ROTATION_ACTIVE_KEY = 'settings:security.password.rotation_active'

/**
 * Whether the page may leave this error only through the resume dialog, which
 * finishes an open rotation job (`closeUnfinishedRevoke`).
 */
export function needsResumeDialog(errorKey: string | null): boolean {
  return (
    errorKey === REVOKE_UNFINISHED_KEY ||
    errorKey === ROTATION_ACTIVE_KEY ||
    errorKey === PASSWORD_ROTATION_ACTIVE_KEY
  )
}

const GENERIC_KEY = 'settings:security.secure_wizard.errors.generic'
export const INVALID_PASSWORD_KEY = 'settings:gdrive.errors.invalid_password'

/** The message for a failed `change_password`. */
export function passwordChangeErrorKey(error: string | undefined, fallback: string): string {
  // `OLD_PASSWORD_INCORRECT_ERROR` in the engine's `vault/password.rs`.
  if (error === 'Old password is incorrect') return INVALID_PASSWORD_KEY
  const key = rotationErrorKey(error, fallback)
  return key === ROTATION_ACTIVE_KEY ? PASSWORD_ROTATION_ACTIVE_KEY : key
}

// Starts of the errors that only come before the first write of a rotation.
// Left out on purpose, because an earlier half-done rotation can cause them:
// - a bare "network: …": `publish_keyring` can return it too;
// - "Could not verify the cloud vault": the words did open `_recovery.json`,
//   but `_meta.json` does not match it (a publish stopped between the two);
// - "Cloud vault fingerprint has changed": also this device's own `_meta.json`
//   when the step after its write failed.
const REVOKE_NOTHING_CHANGED: readonly (readonly [string, string])[] = [
  ['Password must be at least', INVALID_PASSWORD_KEY],
  ['Wrong recovery phrase', 'auth:onboard.passphrase_wrong'],
  ['Invalid recovery mnemonic', 'auth:onboard.passphrase_wrong'],
  ['Cannot revoke the current device', GENERIC_KEY],
  ['Cloud vault is missing the recovery slot', GENERIC_KEY],
  ['Cloud vault _meta.json is missing', GENERIC_KEY],
]

/** The unfinished job is a revoke, which needs the words to finish. */
export const RESUME_WORDS_REQUIRED_KEY = 'settings:security.rotation_resume.error_words_required'

/**
 * The resume dialog's message for a failed `resume_rotation`, or `null` for an
 * error it has no own text for.
 */
export function resumeErrorKey(error: string): string | null {
  if (error === 'sync_in_progress') return 'settings:security.secure_wizard.errors.sync_in_progress'
  if (error === 'Invalid password') return INVALID_PASSWORD_KEY
  // Valid words of another vault. Whole text: with an addition it is the error
  // of a damaged boot file.
  if (error === 'Recovery phrase does not match this vault') {
    return 'settings:security.rotation_resume.error_other_words'
  }
  // 24 known words with a wrong checksum (`memlore-core/src/recovery.rs`).
  if (error.startsWith('Invalid recovery phrase: ')) return 'auth:onboard.passphrase_wrong'
  // `REVOKE_PHRASE_REQUIRED_ERROR` in the engine's `sync/rotation/publish.rs`.
  if (error === '24-word recovery phrase required to publish revocation keyring') {
    return RESUME_WORDS_REQUIRED_KEY
  }
  return null
}

// The `RE_PAIR_*` constants of the engine's `vault/onboard.rs`. Without the one
// for a locked journal: the lock screen covers the page then.
const RE_PAIR_ERRORS: readonly (readonly [string, string])[] = [
  ['This journal has to be unlocked with its password once more', 'error_unlock_again'],
  ['The key file of this journal is missing', 'error_no_boot_file'],
  ['The re-pair did not finish, and the old password could not be put back', 'error_new_password'],
]

/**
 * The re-pair page's message for a failed `complete_force_re_pair`. Never
 * the backend's own text.
 */
export function rePairErrorKey(error: string): string {
  if (
    error.startsWith('Invalid recovery phrase: ') ||
    error === 'Wrong recovery phrase. Check each word and try again.'
  ) {
    return 'auth:onboard.passphrase_wrong'
  }
  const known = RE_PAIR_ERRORS.find(([start]) => error.startsWith(start))
  return `auth:force_re_pair.${known ? known[1] : 'error_general'}`
}

/** The wizard's message for a failed `revoke_device`. */
export function revokeErrorKey(error: string): string {
  // Whole text: "Invalid password or corrupted wrapped key" is another error.
  if (error === 'Invalid password') return INVALID_PASSWORD_KEY
  const known = REVOKE_NOTHING_CHANGED.find(([start]) => error.startsWith(start))
  return known ? known[1] : rotationErrorKey(error, REVOKE_UNFINISHED_KEY)
}
