import { useEffect, useState } from 'react'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { flushEditors } from '../lib/editorFlush'
import { useTabStore } from '../stores/tabStore'

/** The longest a closing window waits for the editors; then it closes anyway. */
const CLOSE_FLUSH_TIMEOUT_MS = 3000

/** True once `useTabStore` persist has finished reading `memlore-tabs`. */
export function useTabSessionHydrated(): boolean {
  const [hydrated, setHydrated] = useState(() => useTabStore.persist.hasHydrated())

  useEffect(() => {
    const unsub = useTabStore.persist.onFinishHydration(() => {
      setHydrated(true)
    })
    // eslint-disable-next-line react-hooks/set-state-in-effect -- mirrors zustand-persist hydration, which can finish before this subscription lands
    if (useTabStore.persist.hasHydrated()) setHydrated(true)
    return unsub
  }, [])

  return hydrated
}

/** Force a persist write of the current tab session without touching nav history. */
export function flushTabSession(): void {
  // Seed tab must not overwrite an unread `memlore-tabs` payload.
  if (!useTabStore.persist.hasHydrated()) return
  const { tabs, activeTabId } = useTabStore.getState()
  useTabStore.setState({ tabs, activeTabId })
}

/** Never rejects: a failed or hung last save must not keep the window open. */
export async function flushEditorsBeforeClose(): Promise<void> {
  let timer: ReturnType<typeof setTimeout> | undefined
  const timeout = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new Error('editor flush timed out')), CLOSE_FLUSH_TIMEOUT_MS)
  })
  try {
    await Promise.race([flushEditors(), timeout])
  } catch (e) {
    console.warn('[close] editor flush before close failed', e)
  } finally {
    clearTimeout(timer)
  }
}

/**
 * Flush the tab session on window close, pagehide, and document hidden.
 * WKWebView often skips a disk flush if the process dies during CloseRequested.
 *
 * Close also stores the editors' debounced saves: Tauri destroys the window only
 * once the handler settles. The page events cannot wait for that.
 */
export function useFlushTabSessionOnClose(): void {
  useEffect(() => {
    let cancelled = false
    let unlistenClose: (() => void) | undefined

    void getCurrentWindow()
      .onCloseRequested(async () => {
        flushTabSession()
        await flushEditorsBeforeClose()
      })
      .then((unlisten) => {
        if (cancelled) {
          unlisten()
          return
        }
        unlistenClose = unlisten
      })
      .catch(() => {
        // web mock / non-Tauri — no close event to flush on
      })

    const onHidden = () => {
      if (document.visibilityState === 'hidden') flushTabSession()
    }

    window.addEventListener('pagehide', flushTabSession)
    document.addEventListener('visibilitychange', onHidden)

    return () => {
      cancelled = true
      window.removeEventListener('pagehide', flushTabSession)
      document.removeEventListener('visibilitychange', onHidden)
      unlistenClose?.()
    }
  }, [])
}
