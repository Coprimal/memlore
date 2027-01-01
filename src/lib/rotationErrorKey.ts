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
  return fallback
}

/**
 * A revoke that failed and may have left a half-done rotation behind. Never
 * answer it with "try again": a second rotation on top of an unfinished one
 * blocks syncing for good.
 * The wizard leaves this state only through the resume dialog, which finishes
 * an open rotation job (`closeUnfinishedRevoke`).
 * TODO(later): that guards the page, not the command. The real guard is a
 * preflight in the engine. See docs/LATER.md, "Fixer round 7b".
 */
export const REVOKE_UNFINISHED_KEY = 'settings:security.secure_wizard.revoke.unfinished'

const GENERIC_KEY = 'settings:security.secure_wizard.errors.generic'
export const INVALID_PASSWORD_KEY = 'settings:gdrive.errors.invalid_password'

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

/** The wizard's message for a failed `revoke_device`. */
export function revokeErrorKey(error: string): string {
  // Whole text: "Invalid password or corrupted wrapped key" is another error.
  if (error === 'Invalid password') return INVALID_PASSWORD_KEY
  const known = REVOKE_NOTHING_CHANGED.find(([start]) => error.startsWith(start))
  return known ? known[1] : rotationErrorKey(error, REVOKE_UNFINISHED_KEY)
}
