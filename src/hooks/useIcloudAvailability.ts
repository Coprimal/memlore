import { useCallback, useEffect, useRef, useState } from 'react'
import { icloudAvailability, type IcloudAvailability } from '../lib/tauri'

export interface UseIcloudAvailability {
  /** True only when iCloud Drive is present and readable. */
  available: boolean
  /** The iCloud Drive folder that was probed; empty while unknown. */
  path: string
  /** True while the probe is in flight; false once it settles either way. */
  loading: boolean
  /** Probes again, after the user chose another iCloud Drive folder. */
  refresh: () => Promise<void>
}

const UNAVAILABLE: IcloudAvailability = { available: false, path: '' }

/**
 * Probe of `icloud_availability()` on mount. Failure (or a missing Drive
 * folder) resolves to `available: false` so the picker can disable the
 * iCloud card without blocking Connect.
 */
export function useIcloudAvailability(): UseIcloudAvailability {
  const [{ available, path }, setResult] = useState(UNAVAILABLE)
  const [loading, setLoading] = useState(true)
  // Only the latest probe counts: one about an offline network folder can
  // answer long after the user chose another folder.
  const latestProbe = useRef(0)

  const refresh = useCallback(async () => {
    const probe = ++latestProbe.current
    const result = await icloudAvailability().catch(() => UNAVAILABLE)
    if (probe !== latestProbe.current) return
    setResult(result)
    setLoading(false)
  }, [])

  useEffect(() => {
    void (async () => {
      await refresh()
    })()
    return () => {
      latestProbe.current += 1
    }
  }, [refresh])

  return { available, path, loading, refresh }
}
