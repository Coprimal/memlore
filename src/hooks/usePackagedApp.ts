import { useEffect, useSyncExternalStore } from 'react'
import { isPackagedApp } from '../lib/tauri'

// ── Module singleton ──────────────────────────────────────────────────
// The answer cannot change while the app runs: the backend is asked once.
let packaged = false
let asked = false
const listeners = new Set<() => void>()

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => listeners.delete(listener)
}

async function load(): Promise<void> {
  if (asked) return
  asked = true
  try {
    const answer: unknown = await isPackagedApp()
    packaged = typeof answer === 'boolean' ? answer : false
  } catch {
    return
  }
  for (const listener of listeners) listener()
}

/** Non-reactive read — for the command palette and non-React callers. */
export function getPackagedApp(): boolean {
  return packaged
}

/**
 * True in the packaged (Microsoft Store) Windows build, where Windows owns
 * updates, start at login and removal. False until the backend has answered,
 * and for any answer that is not a boolean: the website demo and the web
 * harness answer unknown commands with something else.
 */
export function usePackagedApp(): boolean {
  useEffect(() => {
    void load()
  }, [])
  return useSyncExternalStore(subscribe, getPackagedApp, getPackagedApp)
}
