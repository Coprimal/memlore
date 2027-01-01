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
