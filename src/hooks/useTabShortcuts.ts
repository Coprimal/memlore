import { useEffect } from 'react'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { useTabStore } from '../stores/tabStore'
import { requestCloseActiveTab } from '../lib/requestCloseActiveTab'
import { isWeb, osTraits } from '../lib/platform'

/**
 * The desktop app off macOS (Linux, Windows) follows their conventions: tabs move
 * with Ctrl+PageUp/PageDown, Ctrl+Shift+←/→ stays "select by word" in the editor,
 * and Ctrl+Q quits (macOS has its menu accelerator). Web keeps the macOS keys on
 * every OS: a browser keeps Ctrl+PageUp/PageDown and Ctrl+Q for itself.
 */
const DESKTOP_CTRL_KEYS = !isWeb && osTraits.modKey === 'ctrl'

function stepTab(step: 1 | -1): void {
  const { tabs, activeTabId, setActiveTab } = useTabStore.getState()
  const idx = tabs.findIndex((t) => t.id === activeTabId)
  if (idx === -1) return
  const len = tabs.length
  setActiveTab(tabs[(idx + step + len) % len].id)
}

/**
 * Registers global keyboard shortcuts for tab management:
 *
 * | Shortcut         | Action                                 |
 * |------------------|----------------------------------------|
 * | ⌘T               | newTab()                               |
 * | ⌘W               | close active tab (or confirm quit on   |
 * |                  | the last tab — see requestCloseActiveTab)|
 * | ⌘1..9            | switchByIndex(N-1)                     |
 * | ⌘Shift+← / →    | prev/next tab (macOS and web)          |
 * | Ctrl+PgUp / PgDn | prev/next tab (desktop app off macOS)  |
 * | Ctrl+Q           | quit (desktop app off macOS)           |
 * | ⌘K               | Search overlay (handled in App.tsx)    |
 *
 * All shortcuts fire unconditionally — even when a text input / contenteditable
 * (TipTap editor) has focus. Meta/Ctrl-prefixed combos don't conflict with
 * normal typing, so guarding on the focus target would only prevent users from
 * switching tabs while they're writing — matching browser behavior (⌘T opens
 * a tab no matter what element is focused).
 *
 * Wire this hook from App.tsx (once, when the app is unlocked).
 */
export function useTabShortcuts(): void {
  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      const mod = e.metaKey || e.ctrlKey

      if (!mod) return

      // ⌘W — close active tab (last tab → quit confirm)
      if (e.key === 'w') {
        e.preventDefault()
        requestCloseActiveTab()
        return
      }

      if (DESKTOP_CTRL_KEYS) {
        // Ctrl+Q — quit, the same window close as the quit confirm's.
        if (!e.shiftKey && (e.key === 'q' || e.key === 'Q')) {
          e.preventDefault()
          void getCurrentWindow()
            .close()
            .catch((err: unknown) => {
              if (import.meta.env.DEV)
                console.warn('[useTabShortcuts] window.close() rejected:', err)
            })
          return
        }
        // Ctrl+PageUp/PageDown — navigate tabs. Ctrl+Shift+Arrow is left alone.
        if (!e.shiftKey && (e.key === 'PageUp' || e.key === 'PageDown')) {
          e.preventDefault()
          stepTab(e.key === 'PageDown' ? 1 : -1)
          return
        }
      } else if (e.shiftKey && (e.key === 'ArrowLeft' || e.key === 'ArrowRight')) {
        // ⌘Shift+Arrow — navigate tabs
        e.preventDefault()
        stepTab(e.key === 'ArrowRight' ? 1 : -1)
        return
      }

      // ⌘T — new tab
      if (e.key === 't') {
        e.preventDefault()
        useTabStore.getState().newTab()
        return
      }

      // ⌘1..9 — switch by index
      const digit = parseInt(e.key, 10)
      if (!isNaN(digit) && digit >= 1 && digit <= 9) {
        e.preventDefault()
        useTabStore.getState().switchByIndex(digit - 1)
        return
      }
    }

    window.addEventListener('keydown', handler)
    return () => window.removeEventListener('keydown', handler)
  }, [])
}
