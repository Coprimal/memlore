import { useState } from 'react'
import { setIcloudRoot } from '../lib/tauri'
import { usePickFolder } from './usePickFolder'

export interface UseIcloudRoot {
  /** True from the click until the dialog closes and the backend answers. */
  choosing: boolean
  /** The backend refused the last folder. */
  failed: boolean
  /** Asks for the iCloud Drive folder and stores it. True only once it is stored. */
  chooseRoot: () => Promise<boolean>
}

/** Lets the user point Memlore at their iCloud Drive folder (Windows only). */
export function useIcloudRoot(): UseIcloudRoot {
  const pickFolder = usePickFolder()
  const [choosing, setChoosing] = useState(false)
  const [failed, setFailed] = useState(false)

  const chooseRoot = async () => {
    setChoosing(true)
    setFailed(false)
    try {
      const path = await pickFolder()
      if (path === null) return false
      await setIcloudRoot(path)
      return true
    } catch {
      setFailed(true)
      return false
    } finally {
      setChoosing(false)
    }
  }

  return { choosing, failed, chooseRoot }
}
