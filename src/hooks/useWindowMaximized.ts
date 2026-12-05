import { useEffect, useState } from 'react'
import { getCurrentWindow } from '@tauri-apps/api/window'

/**
 * Whether the current window is maximized. Reads `isMaximized()` once, then
 * again on every resize (maximize and restore both fire `onResized`). Used by
 * `WindowControls` to switch the maximize icon to restore.
 */
export function useWindowMaximized(): boolean {
  const [maximized, setMaximized] = useState(false)

  useEffect(() => {
    let cancelled = false
    let unlisten: (() => void) | undefined
    const win = getCurrentWindow()

    const read = () => {
      win
        .isMaximized()
        .then((value) => {
          if (!cancelled) setMaximized(value)
        })
        .catch((err: unknown) => {
          if (import.meta.env.DEV) console.warn('[useWindowMaximized] isMaximized() rejected:', err)
        })
    }

    read()
    win
      .onResized(() => read())
      .then((fn) => {
        // Unmounted before the listener was registered: drop it at once.
        if (cancelled) fn()
        else unlisten = fn
      })
      .catch((err: unknown) => {
        if (import.meta.env.DEV) console.warn('[useWindowMaximized] onResized() rejected:', err)
      })

    return () => {
      cancelled = true
      unlisten?.()
    }
  }, [])

  return maximized
}
