import { useCallback, useRef, useState } from 'react'
import { errMsg } from '../lib/errMsg'
import { revokeErrorKey } from '../lib/rotationErrorKey'
import * as tauri from '../lib/tauri'
import { useSyncStore } from '../stores/syncStore'
import { useUiStore } from '../stores/uiStore'
import { refreshBiometricEnabled } from './useAuth'

let activeRunOwner: symbol | null = null

export type WizardRevokeStatus = 'idle' | 'running' | 'done' | 'error'

export interface WizardRevokeArgs {
  deviceId: string
  password: string
  phrase: string
}

interface UseWizardRevokeReturn {
  status: WizardRevokeStatus
  errorKey: string | null
  /**
   * Resolves with the error's i18n key, or `null` after a revoke. A caller that
   * unmounts during the run (app lock) still gets it. `undefined`: nothing was
   * started, another run is going on.
   */
  run: (args: WizardRevokeArgs) => Promise<string | null | undefined>
}

export function useWizardRevoke(): UseWizardRevokeReturn {
  const [status, setStatus] = useState<WizardRevokeStatus>('idle')
  const [errorKey, setErrorKey] = useState<string | null>(null)
  const runningRef = useRef(false)

  const run = useCallback(async ({ deviceId, password, phrase }: WizardRevokeArgs) => {
    const uiStore = useUiStore.getState()
    if (runningRef.current || activeRunOwner !== null || uiStore.rotationBusy) return

    const runOwner = Symbol('wizard-revoke-run')
    activeRunOwner = runOwner
    runningRef.current = true
    setStatus('running')
    setErrorKey(null)
    uiStore.setRotationBusy(true)

    try {
      try {
        await tauri.revokeDevice(deviceId, password, phrase)
      } catch (error) {
        const key = revokeErrorKey(errMsg(error))
        setStatus('error')
        setErrorKey(key)
        return key
      }

      try {
        await useSyncStore.getState().refresh()
      } catch {
        // The revoke mutation already succeeded; stale sync UI is recoverable.
      }
      try {
        await tauri.refreshDevicesFromCloud()
      } catch {
        // Mounted device lists get one more best-effort refresh via the event.
      }
      window.dispatchEvent(new CustomEvent('memlore:devices-changed'))
      setStatus('done')
      return null
    } finally {
      await refreshBiometricEnabled()
      runningRef.current = false
      if (activeRunOwner === runOwner) {
        activeRunOwner = null
        useUiStore.getState().setRotationBusy(false)
      }
    }
  }, [])

  return { status, errorKey, run }
}
