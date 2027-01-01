import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { useMemo, useSyncExternalStore } from 'react'
import { flushEditors } from '../lib/editorFlush'
import i18n from '../lib/i18n'
import { detectPlatform, updaterLabelKeys } from '../lib/platform'
import { toast } from '../lib/toast'
import { useUiStore } from '../stores/uiStore'
import { usePackagedApp } from './usePackagedApp'
import { flushTabSession } from './useTabSessionRestore'

/**
 * In-app updater state machine, shared by every caller: the once-per-launch
 * silent check, the `Memlore > Check For Updates…` menu item and
 * `UpdateAvailableModal`.
 *
 * Only `invoke` is used — never `@tauri-apps/plugin-updater`. Both
 * `website/vite.config.ts` and `mockup/vite.config.ts` throw on any
 * `@tauri-apps/*` import outside their small aliased set, so importing the
 * plugin would break the demo and web-harness builds.
 */

/** Mirrors `UpdateInfo` in `src-tauri/src/commands/updater.rs` — `pub_date` is
 *  snake_case there and RFC 3339. */
export interface UpdateInfo {
  version: string
  notes: string | null
  pub_date: string | null
}

export type UpdaterStatus =
  | 'idle'
  | 'checking'
  | 'available'
  | 'up-to-date'
  /** Installing in the background. No modal: the user asked for an update,
   *  not for their session to be blocked. The footer shows `progress`. */
  | 'downloading'
  /** Installed on disk (Windows: downloaded and held in memory), waiting for
   *  the user to relaunch. `UpdateReadyCard` offers Restart / Later; nothing is
   *  forced. */
  | 'ready-to-restart'
  /** The *check* failed — a network problem in practice. */
  | 'error'
  /** Download, signature verification or swap failed. Kept apart from
   *  `'error'`: telling the user to check their connection after a failed
   *  cryptographic verification is the wrong advice. */
  | 'install-failed'

/** Mirrors `DownloadProgressPayload` in `src-tauri/src/commands/updater.rs`. */
export interface UpdateProgress {
  downloaded: number
  /** `null` when the server sent no Content-Length. */
  total: number | null
  /** The download is complete; the bundle is being verified and swapped. */
  done: boolean
}

const PROGRESS_EVENT = 'updater:download-progress'

interface UpdaterState {
  status: UpdaterStatus
  update: UpdateInfo | null
  error: string | null
  /** The newest update a check found that is not installed yet. Unlike
   *  `update`, it survives "Later", so the footer can keep offering it. */
  pendingUpdate: UpdateInfo | null
  /** The update on disk waiting for a relaunch, also after "Later". */
  installedUpdate: UpdateInfo | null
  /** Set while `status` is `downloading`, once the first chunk arrived. */
  progress: UpdateProgress | null
}

type CoreState = Pick<UpdaterState, 'status' | 'update' | 'error'>

// ── Module singleton ──────────────────────────────────────────────────
// State outlives any single component: the startup check can resolve while
// the shell is still locked, and the modal picks it up when it mounts.
const IDLE: CoreState = { status: 'idle', update: null, error: null }

let snapshot: UpdaterState = {
  ...IDLE,
  pendingUpdate: null,
  installedUpdate: null,
  progress: null,
}
let startupChecked = false
const listeners = new Set<() => void>()

/** A save slower than this counts as failed, so Restart is never stuck. */
const EDITOR_FLUSH_TIMEOUT_MS = 10_000

/** `restartApp` is running, up to the answer of `restart_app`; a second click
 *  must not restart twice. */
let restarting = false

/** The one in-flight `check_for_update`, shared by every caller. Tracked apart
 *  from `snapshot.status`, which stays `'idle'` for a silent check and so
 *  cannot say whether a request is outstanding. */
let inFlight: Promise<UpdateInfo | null> | null = null

/** Bumped whenever the user takes over (dismiss, install). A check that
 *  resolves against a stale epoch publishes nothing: its answer is no longer
 *  what the user is looking at. */
let epoch = 0

/** A bundle has been swapped in on disk and is waiting for a relaunch. Latches
 *  for the rest of the session: there is nothing left to download, so both
 *  checking again and installing again are refused. This is also what makes
 *  "Later" final — the card can only be raised by a successful install. */
let installed = false
/** What `installed` refers to. `dismissUpdate()` nulls `snapshot.update`, so
 *  "Later" would otherwise lose the version the card needs to name. */
let installedUpdate: UpdateInfo | null = null

/** What a check last found, kept across "Later". Cleared by a check that finds
 *  nothing and by a successful install. */
let pendingUpdate: UpdateInfo | null = null
/** The backend holds a downloadable handle for `pendingUpdate`. Every check
 *  clears the backend slot first and `install_update` takes it, so after a
 *  failed install only a fresh check can make the update installable again. */
let handlePending = false
let progress: UpdateProgress | null = null

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => listeners.delete(listener)
}

function getSnapshot(): UpdaterState {
  return snapshot
}

function publish(next: CoreState): void {
  snapshot = {
    status: next.status,
    update: next.update,
    error: next.error,
    pendingUpdate: installed ? null : pendingUpdate,
    installedUpdate: installed ? installedUpdate : null,
    progress: next.status === 'downloading' ? progress : null,
  }
  for (const listener of listeners) listener()
}

function message(e: unknown): string {
  return e instanceof Error ? e.message : String(e)
}

/**
 * Ask the backend whether a newer stable build exists.
 *
 * `silent` is what separates the startup check from the menu one: a silent
 * check never leaves `idle` unless it actually finds an update, so boot shows
 * no "checking…" flicker and no "you're up to date" nobody asked for.
 *
 * Only one request runs at a time. A user-initiated check *joins* an in-flight
 * silent one rather than skipping: it shows "checking…" and reports the shared
 * answer, so the menu item never looks dead. A silent check arriving second is
 * simply dropped — nobody is waiting on it.
 */
export async function checkForUpdates(options?: { silent?: boolean }): Promise<void> {
  const silent = options?.silent ?? false
  // A newer build is already on disk. Re-offering "Update now" would download
  // it a second time, so the only remaining step is a relaunch.
  //
  // But an *explicit* check still has to answer: returning silently here is the
  // same "menu item looks dead" bug the in-flight guard above exists to avoid,
  // and the honest answer is "restart to apply". So re-raise the card, without
  // touching the network. A silent startup check stays silent — it must not
  // pop an uninvited card at boot after the user chose Later.
  if (installed) {
    if (!silent && installedUpdate) {
      publish({ status: 'ready-to-restart', update: installedUpdate, error: null })
    }
    return
  }
  if (snapshot.status === 'checking' || snapshot.status === 'downloading') return
  if (silent && inFlight) return

  if (!silent) publish({ ...IDLE, status: 'checking' })
  // `check_for_update` clears the backend slot before anything else.
  handlePending = false

  const startedAt = epoch
  const request = (inFlight ??= invoke<UpdateInfo | null>('check_for_update').finally(() => {
    inFlight = null
  }))

  try {
    const info = await request
    // Latched whatever the user did meanwhile: the backend now holds this
    // handle, and the footer offer is not something they can have closed.
    pendingUpdate = info
    handlePending = info !== null
    // The user dismissed the modal or started an install while we waited (the
    // check can take up to 30s). Their action wins: never re-open a modal they
    // closed, never resurrect "Install" over a running download.
    if (epoch !== startedAt) {
      publish(snapshot)
      return
    }
    if (info) {
      publish({ status: 'available', update: info, error: null })
    } else if (!silent) {
      publish({ ...IDLE, status: 'up-to-date' })
    }
    // A silent no-update result publishes nothing: it must not clobber a
    // check the user started in the meantime.
  } catch (e) {
    // Always logged: a user-initiated check that fails after the modal was
    // closed would otherwise vanish without a trace.
    console.error('[updater] check_for_update failed', { silent }, e)
    if (!silent && epoch === startedAt) {
      publish({ status: 'error', update: null, error: message(e) })
    }
  }
}

/**
 * Download and install in the background, then ask for a relaunch.
 *
 * Nothing blocks: the caller's modal closes the moment this starts, because
 * no modal renders `downloading`; the footer shows the backend's throttled
 * `updater:download-progress` events instead. On success the status becomes
 * `ready-to-restart` and `UpdateReadyCard` appears; the app is never restarted
 * from here. A download that stalls for 60 s rejects, which lands in
 * `install-failed` below.
 */
export async function installUpdate(): Promise<void> {
  if (snapshot.status === 'downloading' || installed) return
  epoch += 1
  const startedAt = epoch
  // "Later" nulls `snapshot.update`; the footer can still start this install.
  const target = snapshot.update ?? pendingUpdate
  // `install_update` takes the backend handle whatever the outcome.
  handlePending = false
  progress = null
  publish({ status: 'downloading', update: target, error: null })
  // Kept from when this command restarted the app itself: the install can still
  // be the last thing that happens before the process goes away (the user may
  // quit while it runs), and WKWebView skips the `CloseRequested` disk flush.
  flushTabSession()
  let unlisten: (() => void) | null = null
  try {
    unlisten = await listen<UpdateProgress>(PROGRESS_EVENT, (event) => {
      if (snapshot.status !== 'downloading') return
      progress = event.payload
      publish(snapshot)
    })
  } catch (e) {
    // Progress is cosmetic: the install runs without it.
    console.error('[updater] progress listener failed', e)
  }
  try {
    await invoke('install_update')
    // Latched regardless of epoch — the bundle is on disk either way, and
    // checking again after this point would just re-download it.
    installed = true
    installedUpdate = target
    pendingUpdate = null
    if (epoch !== startedAt) return
    publish({ status: 'ready-to-restart', update: target, error: null })
  } catch (e) {
    console.error('[updater] install_update failed', e)
    // Surfaced as a toast by `UpdateReadyCard`, never as a modal: a background
    // failure must not hijack a session the user did not interrupt.
    publish({ status: 'install-failed', update: target, error: message(e) })
  } finally {
    unlisten?.()
  }
}

/**
 * The footer's "Update to …" button. Installs straight away while the backend
 * still holds the handle from the last check; after a failed install it has
 * none, so this runs a fresh check and lets the modal offer "Update now".
 */
export async function installPendingUpdate(): Promise<void> {
  if (handlePending) {
    await installUpdate()
  } else {
    await checkForUpdates()
  }
}

/**
 * Relaunch into the installed build — the only place the app exits for an
 * update, and only ever from the user pressing "Restart".
 *
 * The process ends without unmounting React, so the editors' debounced saves
 * are stored first. A save that fails or never settles keeps the app running,
 * with the update still offered. On Windows this is also where the update
 * installs.
 */
export async function restartApp(): Promise<void> {
  if (restarting) return
  restarting = true
  try {
    await flushAndRestart()
  } finally {
    restarting = false
  }
}

async function flushAndRestart(): Promise<void> {
  // This is now the real exit point: Rust kills the process, so the window's
  // `CloseRequested` flush never runs and the tab session would be lost.
  flushTabSession()
  try {
    await flushEditorsInTime()
  } catch (e) {
    console.error('[updater] editor flush before restart failed', e)
    restartToast('updater.restart_unsaved')
    return
  }
  try {
    await invoke('restart_app')
  } catch (e) {
    // The card stays up so the user can retry or just quit normally — the
    // update is already on disk either way (Windows: still held in memory).
    console.error('[updater] restart_app failed', e)
    const { restartFailed } = updaterLabelKeys(detectPlatform())
    if (restartFailed) restartToast(restartFailed)
  }
}

async function flushEditorsInTime(): Promise<void> {
  let timer: ReturnType<typeof setTimeout> | undefined
  const timeout = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new Error('editor flush timed out')), EDITOR_FLUSH_TIMEOUT_MS)
  })
  try {
    await Promise.race([flushEditors(), timeout])
  } finally {
    clearTimeout(timer)
  }
}

/** Bottom centre, not over the ready card's Restart button. */
function restartToast(key: string): void {
  toast(i18n.t(key, { ns: 'common' }), { duration: 6000 })
}

/** "Later" / "Close" — drop whatever the updater was showing. */
export function dismissUpdate(): void {
  epoch += 1
  publish(IDLE)
}

/**
 * One silent check per launch.
 *
 * `autoCheckUpdates` is read lazily, and `uiStore` uses
 * zustand's synchronous localStorage adapter without `skipHydration` — it is
 * already hydrated by the time anything calls this, so no explicit
 * `rehydrate()` (which would merge storage back over every persisted field).
 * Dev builds are a no-op — `check_for_update` returns `None` under
 * `debug_assertions`, so nothing reaches the network.
 */
export async function runStartupUpdateCheck(): Promise<void> {
  if (startupChecked) return
  // Opt-out (default on): this is the only unsolicited outbound request the
  // app makes, and it fires before the user unlocks. Nothing identifying is
  // sent, so what GitHub can learn is the user's IP and launch cadence — an
  // unrequested request all the same. `checkForUpdates` is deliberately not
  // gated, so `Memlore > Check For Updates…` keeps working when this is off.
  if (!useUiStore.getState().autoCheckUpdates) return
  startupChecked = true
  await checkForUpdates({ silent: true })
}

export function useUpdater() {
  const state = useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
  // The Microsoft Store updates the packaged build: `check_for_update` answers
  // `null` there, so nothing is ever offered, and the UI says where updates
  // come from instead of "you're up to date".
  const storeManaged = usePackagedApp()

  return useMemo(
    () => ({
      ...state,
      storeManaged,
      check: checkForUpdates,
      install: installUpdate,
      installPending: installPendingUpdate,
      restart: restartApp,
      dismiss: dismissUpdate,
    }),
    [state, storeManaged],
  )
}

/** Test-only: reset module state between cases. */
export function __resetUpdaterForTests(): void {
  startupChecked = false
  inFlight = null
  epoch = 0
  installed = false
  installedUpdate = null
  pendingUpdate = null
  handlePending = false
  progress = null
  listeners.clear()
  publish(IDLE)
}
