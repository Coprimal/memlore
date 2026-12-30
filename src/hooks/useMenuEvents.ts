import { useEffect } from 'react'
import { listen } from '@tauri-apps/api/event'
import { useTabStore } from '../stores/tabStore'
import { useUiStore } from '../stores/uiStore'
import { requestCloseActiveTab } from '../lib/requestCloseActiveTab'
import { triggerNewEntry } from '../lib/newEntry'
import { quitApp } from '../lib/tauri'
import { useSync } from './useSync'
import { flushEditorsBeforeClose, flushTabSession } from './useTabSessionRestore'
import { checkForUpdates } from './useUpdater'

/** The macOS Quit (menu and confirm dialog) runs no window close, so it stores
 *  the same things itself. If the menu's Quit never reaches `quitApp`, Rust
 *  quits on its own after a few seconds. */
export async function flushAndQuit(): Promise<void> {
  try {
    flushTabSession()
  } catch (e) {
    // Full or blocked storage: the open tabs are lost, the text must not be.
    console.warn('[quit] storing the open tabs failed', e)
  }
  await flushEditorsBeforeClose()
  await quitApp()
}

export function useMenuEvents() {
  const newTab = useTabStore((s) => s.newTab)
  const setNewJournalModalOpen = useUiStore((s) => s.setNewJournalModalOpen)
  const setTemplatePickerOpen = useUiStore((s) => s.setTemplatePickerOpen)

  const { syncNow } = useSync()

  useEffect(() => {
    const unlisteners = [
      listen('menu:open-settings', () => {
        newTab({ activeView: 'settings' })
      }),

      // Same "new entry" action as the sidebar button / ⌘N webview shortcut /
      // command palette — honors the newEntryMode setting.
      listen('menu:new-entry', () => {
        triggerNewEntry()
      }),

      listen('menu:new-entry-from-template', () => {
        setTemplatePickerOpen(true)
      }),

      listen('menu:new-journal', () => {
        setNewJournalModalOpen(true)
      }),

      listen('menu:sync-now', () => {
        void syncNow().catch(() => {})
      }),

      // Memlore > Check For Updates… — the explicit path, so it also reports
      // "you're up to date", unlike the silent check at startup.
      listen('menu:check-updates', () => {
        void checkForUpdates()
      }),

      // Window > Close Tab (⌘W) — same path as the webview keydown handler.
      listen('menu:close-tab', () => {
        requestCloseActiveTab()
      }),

      // Memlore > Quit (⌘Q).
      listen('menu:quit', () => {
        void flushAndQuit().catch((e) => console.error('[quit] quit failed', e))
      }),
    ]

    return () => {
      void Promise.all(unlisteners).then((fns) => fns.forEach((fn) => fn()))
    }
  }, [newTab, setTemplatePickerOpen, setNewJournalModalOpen, syncNow])
}
