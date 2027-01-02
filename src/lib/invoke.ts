import { invoke as tauriInvoke } from '@tauri-apps/api/core'

/**
 * What a command answers when the app is locked and the lock screen does not need
 * it. Mirrors the constant in `src-tauri/src/lock_guard.rs`.
 */
export const VAULT_LOCKED = 'VAULT_LOCKED'

/** Window event: a call was refused with {@link VAULT_LOCKED}. `useAuth` listens. */
export const REFUSED_WHILE_LOCKED_EVENT = 'memlore:refused-while-locked'

/** Tauri's `invoke`, which also tells the page about a call refused while locked. */
export const invoke: typeof tauriInvoke = async <T>(
  ...args: Parameters<typeof tauriInvoke>
): Promise<T> => {
  try {
    return await tauriInvoke<T>(...args)
  } catch (error) {
    if (error === VAULT_LOCKED) window.dispatchEvent(new Event(REFUSED_WHILE_LOCKED_EVENT))
    throw error
  }
}
