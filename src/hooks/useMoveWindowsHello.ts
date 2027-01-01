import { useCallback, useEffect, useState } from 'react'
import { osTraits } from '../lib/platform'
import {
  isBiometricUnlockEnabled,
  moveWindowsHelloHere,
  windowsHelloInOtherInstall,
} from '../lib/tauri'
import { useSettingsStore } from '../stores/settingsStore'

/** Only a real `true` counts, and no answer means no. */
async function askInOtherInstall(): Promise<boolean> {
  try {
    const answer: unknown = await windowsHelloInOtherInstall()
    return answer === true
  } catch {
    return false
  }
}

/**
 * The installer build and the Microsoft Store build of Memlore share one vault,
 * but only one of them can unlock it with Windows Hello. `inOtherInstall` is true
 * when that is the other one, and `null` until the backend has answered: turning
 * Hello off then could turn it off for the other install. `moveHere` takes it over
 * (unlocked vault only) and resolves to whether it worked.
 */
export function useMoveWindowsHello(): {
  inOtherInstall: boolean | null
  moveHere: () => Promise<boolean>
} {
  const isBiometricEnabled = useSettingsStore((s) => s.isBiometricEnabled)
  const setBiometricEnabled = useSettingsStore((s) => s.setBiometricEnabled)
  const [heldByOther, setHeldByOther] = useState<boolean | null>(null)
  const applies = osTraits.unlockKind === 'windows_hello' && isBiometricEnabled

  useEffect(() => {
    if (!applies) return
    let cancelled = false
    void askInOtherInstall().then((answer) => {
      if (!cancelled) setHeldByOther(answer)
    })
    return () => {
      cancelled = true
      setHeldByOther(null)
    }
  }, [applies])

  const moveHere = useCallback(async () => {
    try {
      await moveWindowsHelloHere()
      setHeldByOther(false)
      return true
    } catch (error) {
      console.warn('Failed to move Windows Hello:', error)
      // Depending on where it failed, the other install still has Hello, or none
      // has: then the old slot and the setting stay until the next Hello unlock
      // turns it off. A password change meanwhile has turned it off already.
      setHeldByOther(await askInOtherInstall())
      try {
        setBiometricEnabled(await isBiometricUnlockEnabled())
      } catch {
        // Keep what the screen shows.
      }
      return false
    }
  }, [setBiometricEnabled])

  return { inOtherInstall: applies && heldByOther, moveHere }
}
