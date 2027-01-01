import { errMsg } from './errMsg'

/**
 * What a rejected biometric command means. `disabled`: the backend refused, and
 * usually turned biometric unlock off; `isBiometricUnlockEnabled` says whether.
 */
export type BiometricErrorKind = 'cancelled' | 'disabled' | 'failed'

/** Reads the code at the start of the error (`CODE: detail`), set in
 * `src-tauri/src/commands/keychain.rs`. */
export function parseBiometricError(error: unknown): BiometricErrorKind {
  const message = errMsg(error)
  if (message.startsWith('BIOMETRIC_CANCELLED:')) return 'cancelled'
  if (message.startsWith('BIOMETRIC_DISABLED:')) return 'disabled'
  return 'failed'
}
