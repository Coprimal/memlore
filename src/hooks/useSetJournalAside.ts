import { useEffect, useState } from 'react'
import { appDataDir } from '@tauri-apps/api/path'
import { setJournalAside } from '../lib/tauri'
import { makeDefaultTab, useTabStore } from '../stores/tabStore'
import { restartApp } from './useUpdater'

/** In `SET_ASIDE_INCOMPLETE_ERROR` in `memlore-engine/src/vault/set_aside.rs`. */
const INCOMPLETE = 'set aside only in part'
/** In `SET_ASIDE_UNREADABLE_ERROR`, same file. */
const UNREADABLE = 'may not read the boot file'

type SetAsideErrorKey =
  | 'boot_file_corrupt.start_again_error'
  | 'boot_file_corrupt.start_again_error_incomplete'
  | 'boot_file_corrupt.start_again_error_unreadable'
  | 'boot_file_corrupt.start_again_error_restart'

function errorKeyOf(error: string): SetAsideErrorKey {
  if (error.includes(INCOMPLETE)) return 'boot_file_corrupt.start_again_error_incomplete'
  if (error.includes(UNREADABLE)) return 'boot_file_corrupt.start_again_error_unreadable'
  return 'boot_file_corrupt.start_again_error'
}

/** Set the journal with the damaged unlock file aside, then restart into the
 *  welcome screen. `run` only comes back when one of the two failed. */
export function useSetJournalAside() {
  const [running, setRunning] = useState(false)
  const [errorKey, setErrorKey] = useState<SetAsideErrorKey | null>(null)
  const [dataDir, setDataDir] = useState<string | null>(null)

  useEffect(() => {
    let cancelled = false
    appDataDir()
      .then((dir) => {
        if (!cancelled) setDataDir(dir)
      })
      .catch((e) => console.error('appDataDir failed:', e))
    return () => {
      cancelled = true
    }
  }, [])

  const run = async () => {
    setRunning(true)
    setErrorKey(null)
    try {
      await setJournalAside()
      // The open tabs name entries of the old journal.
      const tab = makeDefaultTab()
      useTabStore.setState({ tabs: [tab], activeTabId: tab.id })
      await restartApp()
      setErrorKey('boot_file_corrupt.start_again_error_restart')
    } catch (e) {
      console.error('setJournalAside failed:', e)
      setErrorKey(errorKeyOf(String(e)))
    } finally {
      setRunning(false)
    }
  }

  return { dataDir, running, errorKey, run }
}
