// Synchronous platform detection.
//
// `@tauri-apps/plugin-os` `platform()` reads an init-script global set by the
// Rust plugin, so it needs no IPC. Outside the desktop app (jsdom, the web
// build's shim, a plain browser) it throws or answers something else, and the
// navigator sniff decides. The result is cached because neither changes during
// the session.

import { platform as osPluginPlatform } from '@tauri-apps/plugin-os'

export type DesktopOs = 'macos' | 'windows' | 'linux'

let cached: DesktopOs | 'other' | null = null

/** Test-only: forget the cached detection so the next call reads again. */
export function resetPlatformCacheForTests(): void {
  cached = null
}

function fromOsPlugin(): DesktopOs | null {
  try {
    const os = osPluginPlatform()
    return os === 'macos' || os === 'windows' || os === 'linux' ? os : null
  } catch {
    return null
  }
}

function sniffNavigator(): DesktopOs | 'other' {
  if (typeof navigator === 'undefined') return 'other'
  const haystack = `${navigator.platform ?? ''} ${navigator.userAgent ?? ''}`.toLowerCase()
  if (haystack.includes('mac')) return 'macos'
  // Whole token only: "darwin" (jsdom's user agent on a Mac) contains "win".
  if (/\bwindows\b|win32|win64/.test(haystack)) return 'windows'
  if (haystack.includes('linux')) return 'linux'
  return 'other'
}

export function detectPlatform(): DesktopOs | 'other' {
  if (cached !== null) return cached
  cached = fromOsPlugin() ?? sniffNavigator()
  return cached
}

/** True only in the web.memlore.app build (set by `web/vite.config.ts`). */
export const isWeb: boolean = import.meta.env.VITE_MEMLORE_PLATFORM === 'web'

export function isMacOS(): boolean {
  // A Mac browser must not expose the Tauri/Swift Photo Library affordances.
  if (isWeb) return false
  return detectPlatform() === 'macos'
}

export function isLinux(): boolean {
  if (isWeb) return false
  return detectPlatform() === 'linux'
}

export function isWindows(): boolean {
  if (isWeb) return false
  return detectPlatform() === 'windows'
}

/** `autoCorrect` of a text field, one line or more. Off on macOS, where the app cannot quit
 *  while the system's autocorrect bubble is open. The spelling check is not affected. */
export function proseAutoCorrect(): 'off' | undefined {
  return isMacOS() ? 'off' : undefined
}

export interface OsTraits {
  os: DesktopOs | 'other'
  windowChrome: 'overlay-traffic-lights' | 'custom-controls' | 'none'
  unlockKind: 'touch_id' | 'system_keyring' | 'windows_hello' | null
  photoLibrary: 'photos-app' | 'pictures-folder'
  modKey: 'meta' | 'ctrl'
  /** Apple Maps (MapKit JS) may be offered as a map source; it also needs the compile-time token. */
  mapkit: boolean
}

function traitsFor(os: DesktopOs | 'other'): OsTraits {
  switch (os) {
    case 'macos':
      return {
        os,
        windowChrome: 'overlay-traffic-lights',
        unlockKind: 'touch_id',
        photoLibrary: 'photos-app',
        modKey: 'meta',
        mapkit: true,
      }
    case 'linux':
    case 'windows':
      return {
        os,
        windowChrome: 'custom-controls',
        unlockKind: os === 'linux' ? 'system_keyring' : 'windows_hello',
        photoLibrary: 'pictures-folder',
        modKey: 'ctrl',
        // TODO(later): re-check MapKit JS on Linux once a token can be tested (docs/LATER.md).
        mapkit: os !== 'linux',
      }
    case 'other':
      // Web on a Mac keeps its ⌘ labels.
      return {
        os,
        windowChrome: 'none',
        unlockKind: null,
        photoLibrary: 'pictures-folder',
        modKey: sniffNavigator() === 'macos' ? 'meta' : 'ctrl',
        mapkit: true,
      }
  }
}

/** i18n keys (namespace `editor`) of the "From Photo Library" / "From Pictures" picker rows. */
export interface PhotoLibraryLabelKeys {
  inline: string
  attached: string
  videoInline: string
  videoAttached: string
}

/** Picker row labels for this OS's photo source: the Photos app on macOS, the Pictures folder elsewhere. */
export function photoLibraryLabelKeys(kind: OsTraits['photoLibrary']): PhotoLibraryLabelKeys {
  return kind === 'photos-app'
    ? {
        inline: 'more.photo_library_inline',
        attached: 'more.photo_library_attached',
        videoInline: 'more.photo_library_video_inline',
        videoAttached: 'more.photo_library_video_attached',
      }
    : {
        inline: 'more.pictures_folder_inline',
        attached: 'more.pictures_folder_attached',
        videoInline: 'more.pictures_folder_video_inline',
        videoAttached: 'more.pictures_folder_video_attached',
      }
}

/** i18n keys (namespace `common`) of the updater copy that depends on when the update installs. */
export interface UpdaterLabelKeys {
  availableBody: string
  updateTooltip: string
  /** Footer label between the last byte and the end of the background step. */
  finishing: string
  backgroundFailed: string
  ready: string
  readyBody: string
  restartTooltip: string
  /** Toast when Restart fails. `null` where the update is already on disk by then. */
  restartFailed: string | null
}

/** Windows only downloads in the background and installs on Restart, and a quit
 *  drops the download; the other OSes install in the background. */
export function updaterLabelKeys(os: OsTraits['os']): UpdaterLabelKeys {
  return os === 'windows'
    ? {
        availableBody: 'updater.available_body_windows',
        updateTooltip: 'updater.footer_update_tooltip_windows',
        finishing: 'updater.footer_verifying',
        backgroundFailed: 'updater.download_failed_body',
        ready: 'updater.ready_windows',
        readyBody: 'updater.ready_body_windows',
        restartTooltip: 'updater.footer_restart_tooltip_windows',
        restartFailed: 'updater.restart_failed_windows',
      }
    : {
        availableBody: 'updater.available_body',
        updateTooltip: 'updater.footer_update_tooltip',
        finishing: 'updater.footer_installing',
        backgroundFailed: 'updater.install_failed_body',
        ready: 'updater.ready',
        readyBody: 'updater.ready_body',
        restartTooltip: 'updater.footer_restart_tooltip',
        restartFailed: null,
      }
}

/** i18n keys (namespace `ai`) of the MCP copy that names the machine: "this Mac" or "this computer". */
export function mcpLabelKeys(os: OsTraits['os']): { description: string; privacyBody: string } {
  return os === 'macos'
    ? { description: 'feature.mcp_server.description', privacyBody: 'mcp.privacy_body' }
    : {
        description: 'feature.mcp_server.description_computer',
        privacyBody: 'mcp.privacy_body_computer',
      }
}

/** i18n keys (namespace `settings`) of the iCloud copy that names the machine or its system settings. */
export function icloudLabelKeys(os: OsTraits['os']): {
  description: string
  unavailableHint: string
  permissionDenied: string
} {
  return os === 'windows'
    ? {
        description: 'cloud.providers.icloud.description_windows',
        unavailableHint: 'cloud.icloud_unavailable_hint_windows',
        permissionDenied: 'cloud.errors.permission_denied_windows',
      }
    : {
        description: 'cloud.providers.icloud.description',
        unavailableHint: 'cloud.icloud_unavailable_hint',
        permissionDenied: 'cloud.errors.permission_denied',
      }
}

/** i18n key (namespace `auth`) of the note that names a backup of the unlock file. */
export function backupNoteKey(os: OsTraits['os']): string {
  return os === 'macos' ? 'boot_file_corrupt.backup_note' : 'boot_file_corrupt.backup_note_folder'
}

/** i18n key (namespace `export`) of the button that shows an export in the OS file manager. */
export function revealLabelKey(os: OsTraits['os']): string {
  if (os === 'windows') return 'reveal_explorer'
  return os === 'linux' ? 'reveal_folder' : 'reveal'
}

/**
 * i18n keys of the OS-unlock copy. The `settings*` keys are in the `settings`
 * namespace, `warning` names its own; every other key is in `auth`.
 */
export interface UnlockLabelKeys {
  button: string
  waiting: string
  /** Shown when the backend turned this unlock off because its key no longer works. */
  turnedOff: string
  /** Lock-screen error, also shown on a cancel; `null`: the generic one, and none on a cancel. */
  failed: string | null
  /** First-time setup: this unlock could not be set up; the answers were right. */
  setupFailed: string
  option: string
  note: string
  unavailableNote: string
  settingsHint: string
  settingsTitle: string
  settingsUnavailable: string
  /** Before a journal is set aside: this unlock will not open it any more. */
  setAside: string
  /** Shown wherever this unlock is offered. */
  warning: string | null
}

/**
 * OS-unlock copy for `osTraits.unlockKind`. `touch_id` keeps the macOS keys
 * as they were; `null` (no OS unlock yet, and web) never names an OS.
 */
export function unlockLabelKeys(kind: OsTraits['unlockKind']): UnlockLabelKeys {
  switch (kind) {
    case 'touch_id':
      return {
        button: 'lock.biometric_unlock',
        waiting: 'lock.biometric_waiting',
        turnedOff: 'lock.biometric_turned_off',
        failed: null,
        setupFailed: 'recovery.os_unlock_failed',
        option: 'unlock_method.option_os',
        note: 'unlock_method.os_note',
        unavailableNote: 'unlock_method.unavailable_note',
        settingsHint: 'security.biometric.hint',
        settingsTitle: 'security.biometric.title',
        settingsUnavailable: 'security.biometric.unavailable',
        setAside: 'boot_file_corrupt.start_again_unlock',
        warning: null,
      }
    case 'system_keyring':
      return {
        button: 'lock.keyring_unlock',
        waiting: 'lock.keyring_waiting',
        turnedOff: 'lock.keyring_turned_off',
        failed: 'lock.keyring_failed',
        setupFailed: 'recovery.keyring_failed',
        option: 'unlock_method.option_keyring',
        note: 'unlock_method.keyring_note',
        unavailableNote: 'unlock_method.unavailable_note_keyring',
        settingsHint: 'security.biometric.hint_keyring',
        settingsTitle: 'security.biometric.title_keyring',
        settingsUnavailable: 'security.biometric.unavailable_keyring',
        setAside: 'boot_file_corrupt.start_again_unlock_keyring',
        warning: 'auth:unlock_method.keyring_warning',
      }
    case 'windows_hello':
      return {
        button: 'lock.hello_unlock',
        waiting: 'lock.hello_waiting',
        turnedOff: 'lock.hello_turned_off',
        failed: null,
        setupFailed: 'recovery.os_unlock_failed',
        option: 'unlock_method.option_hello',
        note: 'unlock_method.hello_note',
        unavailableNote: 'unlock_method.unavailable_note_system',
        settingsHint: 'security.biometric.hint_hello',
        settingsTitle: 'security.biometric.title',
        settingsUnavailable: 'security.biometric.unavailable',
        setAside: 'boot_file_corrupt.start_again_unlock_hello',
        warning: 'settings:security.biometric.warning_hello',
      }
    case null:
      return {
        button: 'lock.system_unlock',
        waiting: 'lock.system_waiting',
        turnedOff: 'lock.system_turned_off',
        failed: null,
        setupFailed: 'recovery.os_unlock_failed',
        option: 'unlock_method.option_system',
        note: 'unlock_method.system_note',
        unavailableNote: 'unlock_method.unavailable_note_system',
        settingsHint: 'security.biometric.hint_system',
        settingsTitle: 'security.biometric.title',
        settingsUnavailable: 'security.biometric.unavailable',
        setAside: 'boot_file_corrupt.start_again_unlock_system',
        warning: null,
      }
  }
}

/** What differs between the desktop OSes. The web build is always `'other'`. */
export const osTraits: OsTraits = traitsFor(isWeb ? 'other' : detectPlatform())

export interface Capabilities {
  windowChrome: boolean
  biometric: boolean
  icloud: boolean
  ai: boolean
  dashboard: boolean
  stats: boolean
  /** Location and weather on entries (editor and context menu writes, location settings). */
  maps: boolean
  /** Map view / page (on web: from the desktop month index). */
  mapView: boolean
  chat: boolean
  reminders: boolean
  importExport: boolean
  versions: boolean
  /** Reading entry version history (on web: from the desktop month index). */
  versionsRead: boolean
  /** Restoring a version into the editor (on web: needs writes and the desktop month index). */
  versionsRestore: boolean
  secondLock: boolean
  onDeviceModels: boolean
  /** On-device speech-to-text: language packs, voice memo transcription, dictation. */
  speechToText: boolean
  /** App updates; also covers start-at-login and uninstall. */
  updater: boolean
  /** Gallery media view. */
  gallery: boolean
  /** "On this day" lookback. */
  lookback: boolean
  /** Journal/tag/template create, edit, delete. */
  taxonomyEdits: boolean
  /** Creating journals and tags (on web: needs a desktop that imports outbox v2 intents). */
  taxonomyCreate: boolean
  /** Template create, edit, delete (on web: a desktop applies upsert/delete_template). */
  templates: boolean
  /** Soft-deleting entries. */
  deleteEntries: boolean
  /** The Trash list (Settings → Data → Recently deleted) and the footer shortcut;
   * its actions stay behind `trashManage`. */
  trashView: boolean
  /** Restore, delete forever and empty Trash (on web: a desktop applies those outbox kinds). */
  trashManage: boolean
  /** Setting or clearing an entry's location (on web: a desktop applies set_entry_location). */
  entryLocation: boolean
  /** Switching media between inline and attached (on web: set_media_insertion_mode). */
  mediaInsertionMode: boolean
  /** Deleting a memory item (on web: a desktop applies delete_memory_item). */
  memoryEdit: boolean
  /** Editing the persona (on web: a desktop applies update_persona). */
  personaEdit: boolean
  /** Voice memo recording. */
  audioRecording: boolean
  /** Attaching files to entries. */
  fileAttachments: boolean
  /** Custom Google font download and font cache. */
  fontDownloads: boolean
  /** Sync admin: disconnect, recovery wizard, schedule, devices, upload limits, compression, sync toggles. */
  syncAdmin: boolean
  /** Security settings: password, rotation, recovery. */
  vaultAdmin: boolean
  writes: boolean
  /** Reading Daily Chat sessions (read-only on web; sending still needs `ai`). */
  chatRead: boolean
  /** Reading memory items and the persona (read-only on web; editing still needs `ai`). */
  memoryRead: boolean
  /** Writing streak. */
  streak: boolean
  /** Exporting one entry as Markdown. */
  entryMarkdownExport: boolean
}

/** Static capabilities: every feature on desktop (`biometric` and `icloud` follow the
 * OS); on web only the read-only flags
 * at the end. On web, `writes` and the flags derived from the runtime desktop
 * capabilities are overridden by `capabilitiesStore` (see `useCapabilities`). */
export const capabilities: Capabilities = {
  windowChrome: !isWeb,
  biometric: !isWeb && osTraits.unlockKind !== null,
  icloud: !isWeb && (osTraits.os === 'macos' || osTraits.os === 'windows'),
  ai: !isWeb,
  dashboard: !isWeb,
  stats: !isWeb,
  maps: !isWeb,
  mapView: !isWeb,
  chat: !isWeb,
  reminders: !isWeb,
  importExport: !isWeb,
  versions: !isWeb,
  versionsRead: !isWeb,
  versionsRestore: !isWeb,
  secondLock: !isWeb,
  onDeviceModels: !isWeb,
  speechToText: !isWeb,
  updater: !isWeb,
  gallery: !isWeb,
  lookback: !isWeb,
  taxonomyEdits: !isWeb,
  taxonomyCreate: !isWeb,
  templates: !isWeb,
  deleteEntries: !isWeb,
  trashManage: !isWeb,
  entryLocation: !isWeb,
  mediaInsertionMode: !isWeb,
  memoryEdit: !isWeb,
  personaEdit: !isWeb,
  audioRecording: !isWeb,
  fileAttachments: !isWeb,
  fontDownloads: !isWeb,
  syncAdmin: !isWeb,
  vaultAdmin: !isWeb,
  writes: !isWeb,
  chatRead: true,
  memoryRead: true,
  streak: true,
  entryMarkdownExport: true,
  trashView: true,
}
