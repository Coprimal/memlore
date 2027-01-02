import { useEffect, useState } from 'react'
import { isBootFileMissing } from '../lib/tauri'

/** Whether the unlock file is missing, not damaged. `null` until it is known. */
export function useBootFileMissing(): boolean | null {
  const [missing, setMissing] = useState<boolean | null>(null)

  useEffect(() => {
    let cancelled = false
    isBootFileMissing()
      .catch((e) => {
        console.error('isBootFileMissing failed:', e)
        return false
      })
      .then((answer) => {
        if (!cancelled) setMissing(answer)
      })
    return () => {
      cancelled = true
    }
  }, [])

  return missing
}
