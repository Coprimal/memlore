import { NativeModule, requireNativeModule } from 'expo';

/** What the vault on this device needs at launch. */
export type StartupMode = 'first_launch' | 'password_locked' | 'boot_file_corrupt';

/**
 * `code` of the errors the native module rejects with.
 * ERR_BIOMETRIC_DISABLED: Face ID/Touch ID cannot be used now (not enrolled,
 * locked out, or the unlock found it broken and turned it off); use the
 * password. ERR_BIOMETRIC_CANCELLED: the user dismissed or failed the
 * prompt; nothing changed. ERR_NOT_FOUND: the entry, journal, tag, device or
 * template does not exist or is not listed on mobile (deleted, locked or
 * invisible; a predefined template for `updateTemplate`/`deleteTemplate`).
 * ERR_NAME_TAKEN: a tag rename onto a name another tag holds, a deleted one
 * included (no merge). ERR_LAST_JOURNAL: the last journal mobile lists
 * cannot be deleted, even when locked journals remain.
 * ERR_SECOND_LOCK_REQUIRED: the entry or journal is locked and shown
 * redacted (`showExistence` on, not revealed); reveal with the second-lock
 * password. Never returned while locked rows are hidden.
 * ERR_VAULT_NOT_EMPTY: this phone's vault holds entries (trashed ones
 * included), so it never joins another cloud vault: onboarding, and a Drive
 * connect that finds a different vault, are refused and change nothing.
 * ERR_WRONG_PHRASE: the recovery phrase does not open this vault (or the cloud
 * vault it is checked against).
 * ERR_FOLDER_UNAVAILABLE: the iCloud sync folder is missing, in the Trash, or
 * iCloud is signed out (it is never recreated); pick it again.
 * ERR_NOT_SYNC_FOLDER: the picked folder holds files but no Memlore vault.
 * ERR_CANCELLED: the user closed the folder or file picker; nothing changed.
 * ERR_NOT_ICLOUD_FOLDER: the picked folder is not in iCloud Drive (another
 * Files location); the previous folder is kept.
 * ERR_MEDIA_TOO_LARGE: the file is over the media size limit.
 * ERR_MEDIA_UNAVAILABLE: the media cannot be fetched now (offline, not in the
 * cloud, or the app went to the background and the fetch or the attach was
 * aborted); try again later. Also a voice memo started, resumed or played while
 * the app is not active, and a start ended by a stop, a discard or a lock; the
 * same for the start of a dictation.
 * ERR_MEDIA_NOT_PREVIEWABLE: `openMedia` refuses a file type the phone does
 * not preview; open it on a computer.
 * ERR_NO_RECOVERY_SLOT: this phone cannot check a recovery phrase now (an
 * unfinished rotation drops what it needs); only the password opens it.
 * ERR_BOOT_FILE_UNREPAIRABLE: the boot file cannot be read, so not even the
 * phrase opens this vault.
 * ERR_SYNC_BUSY: a sync or an account action is running, or a recovery on
 * another device moved the cloud ahead of this phone; the call changed
 * nothing. Try again after a sync.
 * ERR_ROTATION_PENDING: a key rotation of this phone is unfinished; finish it
 * with `resumeRotation` first.
 * ERR_TRANSFER_CANCELLED: the export, or an import before it added anything,
 * was stopped by `cancelTransfer` or because the app left the foreground.
 * ERR_NO_SPACE: an import or export does not fit on this phone.
 * ERR_SYNC_INCOMPLETE: no export before the first full sync has finished.
 * ERR_TRANSFER_CHANGED: the vault changed while the export ran; try again.
 * ERR_MIC_DENIED: the microphone permission is refused (the user allows it in
 * the Settings app).
 * ERR_MIC_UNAVAILABLE: the microphone could not be opened, or another memo is
 * being started or saved; for a dictation, while any memo is open.
 * ERR_SPEECH_DENIED: the app may not use speech recognition.
 * ERR_SPEECH_UNAVAILABLE: speech cannot be turned into text on this phone now.
 */
export type MemloreErrorCode =
  | 'ERR_LOCKED'
  | 'ERR_WRONG_PASSWORD'
  | 'ERR_IO'
  | 'ERR_FORMAT'
  | 'ERR_BIOMETRIC_DISABLED'
  | 'ERR_BIOMETRIC_CANCELLED'
  | 'ERR_NOT_FOUND'
  | 'ERR_NAME_TAKEN'
  | 'ERR_LAST_JOURNAL'
  | 'ERR_SECOND_LOCK_REQUIRED'
  | 'ERR_VAULT_NOT_EMPTY'
  | 'ERR_WRONG_PHRASE'
  | 'ERR_FOLDER_UNAVAILABLE'
  | 'ERR_NOT_SYNC_FOLDER'
  | 'ERR_CANCELLED'
  | 'ERR_NOT_ICLOUD_FOLDER'
  | 'ERR_MEDIA_TOO_LARGE'
  | 'ERR_MEDIA_UNAVAILABLE'
  | 'ERR_MEDIA_NOT_PREVIEWABLE'
  | 'ERR_NO_RECOVERY_SLOT'
  | 'ERR_BOOT_FILE_UNREPAIRABLE'
  | 'ERR_SYNC_BUSY'
  | 'ERR_ROTATION_PENDING'
  | 'ERR_TRANSFER_CANCELLED'
  | 'ERR_NO_SPACE'
  | 'ERR_SYNC_INCOMPLETE'
  | 'ERR_TRANSFER_CHANGED'
  | 'ERR_MIC_DENIED'
  | 'ERR_MIC_UNAVAILABLE'
  | 'ERR_SPEECH_DENIED'
  | 'ERR_SPEECH_UNAVAILABLE';

/** The device's biometric hardware. */
export type BiometricKind = 'faceID' | 'touchID' | 'none';

export interface BiometricStatus {
  /** Enrolled and usable now. */
  available: boolean;
  /** The hardware's kind, reported even when `available` is false. */
  kind: BiometricKind;
}

/** Auto-lock interval: 0 (immediate), 1, 5 or 15 minutes. */
export type AutoLockSeconds = 0 | 60 | 300 | 900;

/** Second-lock and invisible-vault re-lock interval in minutes; 0 is never. */
export type RelockMinutes = 0 | 1 | 5 | 15 | 30;

/** The Rust-held lock session and its settings (never the open vault's id). */
export interface LockState {
  /** A second-lock password is set. */
  enabled: boolean;
  /** Locked entries and journals are open now. */
  revealed: boolean;
  /** Locked rows are listed redacted instead of left out. */
  showExistence: boolean;
  /** Any unexpected stored value reads as 5. */
  autoLockMinutes: RelockMinutes;
  /** Any unexpected stored value reads as 5. */
  invisibleAutoLockMinutes: RelockMinutes;
  /** An invisible vault is open. */
  vaultOpen: boolean;
}

/** The engine only stores these three; null is no emotion. */
export type Emotion = 'good' | 'neutral' | 'bad';

/**
 * One row of the entry list. Locked entries are left out, listed redacted
 * (`showExistence`) or listed in full (revealed); invisible ones only while
 * their vault is open.
 */
export interface EntryRow {
  id: string;
  title: string | null;
  previewText: string | null;
  /** Unix seconds. */
  entryDate: number;
  emotion: Emotion | null;
  isFavorite: boolean;
  journalId: string;
  /** Locked by its own flag or its journal's. */
  isLocked: boolean;
  /** Invisible by its own flag or its journal's. */
  isInvisible: boolean;
}

/** One page of the entry list, newest first. */
export interface EntryPage {
  items: EntryRow[];
  /** Entries in the whole list, every page. */
  total: number;
  hasMore: boolean;
}

export interface Tag {
  id: string;
  name: string;
  color: string | null;
}

/** One listed entry with its plain text and tags. */
export interface EntryDetail extends EntryRow {
  contentText: string | null;
  tags: Tag[];
  /** In the document's order; only this entry's own media. */
  inlineMedia: InlineMedia[];
}

/** One of an entry's inline media, where its text shows it. */
export interface InlineMedia {
  mediaId: string;
  /** The editor's node. */
  node: 'image' | 'video' | 'audio';
  /** How many lines of `contentText` come before it. */
  line: number;
  /** Pixels (a video's are its poster's); null when not known. */
  width: number | null;
  height: number | null;
}

export interface Journal {
  id: string;
  name: string;
  color: string | null;
  isLocked: boolean;
  isInvisible: boolean;
}

/** One row of Trash, with the visibility rules of `EntryRow`. */
export interface TrashRow {
  id: string;
  title: string | null;
  previewText: string | null;
  /** Unix seconds. */
  trashedAt: number;
  /** Locked by its own flag or its journal's. */
  isLocked: boolean;
  /** Invisible by its own flag or its journal's. */
  isInvisible: boolean;
}

/** Search filters; an empty list means no restriction. */
export interface SearchFilters {
  /** Unix seconds, inclusive; applied only together with `toExclusive`. */
  from?: number | null;
  /** Unix seconds, exclusive; applied only together with `from`. */
  toExclusive?: number | null;
  journalIds: string[];
  tagIds: string[];
  emotions: Emotion[];
}

/** One search hit (locked, invisible and trashed entries never match). */
export interface SearchResult {
  id: string;
  journalId: string;
  title: string | null;
  previewText: string | null;
  /** Unix seconds. */
  entryDate: number;
}

/** One saved version of an entry, without its document. */
export interface Version {
  id: string;
  /** Unix seconds. */
  createdAt: number;
  previewText: string;
}

/** One media item of an entry. */
export interface EntryMedia {
  id: string;
  /** As another device wrote it: display only, never a path. */
  fileName: string;
  /** MIME type. */
  fileType: string;
  insertionMode: 'inline' | 'attached';
  width: number | null;
  height: number | null;
  durationSeconds: number | null;
  /** Bytes. */
  fileSize: number | null;
  /** The full file is on this device. */
  hasLocalFile: boolean;
}

/** What a media item shows in the editor and the attachment strip. */
export interface MediaPreview {
  /** A `data:image/jpeg` URL (a video's is its poster); null with source `none`. */
  dataUrl: string | null;
  /** Made from the full file, from the thumbnail, or there is no picture. */
  source: 'file' | 'thumbnail' | 'none';
  kind: 'image' | 'video' | 'audio' | 'file';
  /** Pixels of the picture; null with source `none`. */
  width: number | null;
  height: number | null;
}

/** The media item that pictures an entry in the list. */
export interface EntryThumb {
  entryId: string;
  mediaId: string;
}

export interface Template {
  id: string;
  name: string;
  description: string | null;
  contentHtml: string | null;
  /** Seeded by the app; cannot be edited or deleted. */
  isPredefined: boolean;
  sortOrder: number;
}

/**
 * A Google sign-in started by `driveConnectBegin`. Open `authUrl` in an auth
 * session that returns to `redirectUri`'s scheme. The PKCE verifier and state
 * stay in Rust (10 minutes).
 */
export interface DriveConnectStart {
  sessionId: string;
  authUrl: string;
  /** `com.googleusercontent.apps.<id>:/oauth2redirect`. */
  redirectUri: string;
}

/** What a finished Google sign-in found. */
export type ConnectOutcome =
  /** Connected; an empty Drive got this vault's keys. */
  | { kind: 'connected' }
  /**
   * First launch and Drive holds a vault: join it with the phrase
   * (`onboardValidatePhrase`, `onboardComplete`) under `sessionId`.
   */
  | { kind: 'needs_onboarding'; sessionId: string }
  /** First launch and Drive holds no vault: create one here, then connect in Settings. */
  | { kind: 'no_cloud_vault' }
  /**
   * Connected but blocked until `rePair` with the phrase: an empty phone vault
   * joining another cloud vault, or this phone's own vault after another
   * device rotated its keys (its entries are kept).
   */
  | { kind: 'join_with_phrase' };

/** Google Drive as Settings shows it. */
export interface DriveStatus {
  connected: boolean;
  email: string | null;
  /** Unix milliseconds. */
  lastSyncMs: number | null;
  /** Entries waiting to be pushed. */
  pendingCount: number;
  /** Why sync is blocked until a re-pair with the phrase, if it is. */
  blocked: string | null;
  /** `gdrive`, `icloud` or `local` while connected. */
  provider: string | null;
  /** Last path component of a folder provider's root. */
  folderName: string | null;
}

/** Lifecycle phase of the last sync. */
export type SyncPhase = 'idle' | 'syncing' | 'synced' | 'error';

/** Why sync cannot push until the user acts. */
export type SyncBlocked =
  /** The cloud vault was rotated elsewhere (or not verified): `rePair` with the phrase. */
  | { kind: 'needs_re_pair'; reason: string }
  /** A recovery on another device moved the cloud ahead of this phone: nothing is pushed. */
  | { kind: 'fenced' }
  /** Google Drive must be connected again. */
  | { kind: 'needs_reconnect' }
  /** The iCloud folder is gone (moved to the Trash, deleted, iCloud signed out): choose it again. */
  | { kind: 'needs_folder' }
  /**
   * A key rotation of this phone is unfinished: `resumeRotation`. `isRevoke`:
   * that needs the recovery phrase too.
   */
  | { kind: 'rotation_pending'; isRevoke: boolean };

export interface SyncStatus {
  phase: SyncPhase;
  /** A sync task is running. */
  running: boolean;
  blocked: SyncBlocked | null;
  /** The last sync's error, while `phase` is `error`. */
  error: string | null;
  /** Unix milliseconds. */
  lastSyncMs: number | null;
  /** Entries waiting to be pushed. */
  pendingCount: number;
}

export interface SyncProgressEvent {
  /** The desktop progress key (`pushing-entries`, `pulling-entries`, ..., `catch-up`). */
  step: string;
  done: number;
  total: number;
}

/** A key rotation this phone started and has not finished. */
export interface PendingRotation {
  /** It revokes a device: `resumeRotation` needs the recovery phrase too. */
  isRevoke: boolean;
}

/** A device of this vault, as this phone last saw it. */
export interface Device {
  id: string;
  /**
   * What the device calls itself, so two can look the same: show the start of
   * `id` or `lastSeenMs` too where the user picks one to revoke.
   */
  name: string;
  /** Unix milliseconds. */
  createdAtMs: number;
  /** Unix milliseconds. */
  lastSeenMs: number;
  /** This phone. */
  isCurrent: boolean;
  /** Cut off by this phone; gone from the list after a later refresh. */
  isRevoked: boolean;
}

/** What an export would hold now. */
export interface ExportPreview {
  entries: number;
  /** Those of these entries, `missing` included. */
  attachments: number;
  /** The size of all `attachments`, as recorded for the missing ones. */
  bytes: number;
  /** How many of `attachments` have no file on this phone. */
  missing: number;
  /** A cloud is connected, so the missing ones can be asked for. */
  canFetchMissing: boolean;
  /**
   * The locked entries left out, only while they are listed as covered. Null
   * (it may arrive as undefined) when they are readable, and when nothing may
   * tell of them.
   */
  lockedLeftOut: number | null;
  /** An invisible vault is open: what it holds is in the export too. */
  openVaultIncluded: boolean;
}

/** A finished export, as a staged file: `token` names it, never a path. */
export interface ExportResult {
  token: string;
  /** The size of the file. */
  bytes: number;
  entries: number;
  /** Those of these entries, `missing` included. */
  attachments: number;
  /** How many of `attachments` are named in the file but are not in it. */
  missing: number;
}

/**
 * What an import reads: a `.memlore.zip`, Day One's or Journey's zip, or a
 * folder (Apple Journal's unpacked export, `.md` files, `.txt` files).
 */
export type ImportSource =
  | 'memlore'
  | 'dayOne'
  | 'journey'
  | 'appleJournal'
  | 'markdown'
  | 'plainText';

/** What the user picked for an import, never a path. */
export interface PickedImport {
  token: string;
}

/** What an import did. */
export interface ImportResult {
  /** Entries added or updated. */
  imported: number;
  /** Entries left as they are here. Never say which, or why: one can be hidden. */
  skipped: number;
  /** Entries and attachments that could not be read or stored. */
  problems: number;
  /** It was stopped: the same source can be imported again for the rest. */
  cancelled: boolean;
}

/** A running import or export moved on. */
export interface TransferProgressEvent {
  /** The desktop's progress key (`reading`, `collecting`, `writing`, `done`). */
  phase: string;
  done: number;
  total: number;
}

export interface ScreenCaptureChangeEvent {
  /** Recording, mirroring or AirPlay of the app's screen is on. */
  captured: boolean;
}

/** Save before lock: answer with `flushDone(id)` once the edits are saved. */
export interface FlushRequestEvent {
  id: number;
}

export type VoiceMemoPhase = 'idle' | 'starting' | 'recording' | 'paused' | 'preview' | 'saving';

/** The voice memo as the recorder has it now. */
export interface VoiceMemoEvent {
  phase: VoiceMemoPhase;
  /** Recorded so far; in `preview` the memo's length. */
  seconds: number;
  /** 0 to 1, 0 when not recording. */
  level: number;
  /** While the preview plays. */
  position: number | null;
  reason: 'interrupted' | 'away' | 'capped' | 'saved' | 'lost' | null;
}

/** The languages the phone dictates in. */
export type DictationLanguage = 'en' | 'vi';

/** `download`: it needs Apple's speech pack first; never below iOS 26. */
export type DictationLanguageState = 'ready' | 'download' | 'unavailable';

/** What a dictation says. `text` is what the user said: never log or keep it. */
export interface DictationEvent {
  /** The number `startDictation` resolved with. */
  session: number;
  /**
   * `partial` replaces the one before, '' too. `final` replaces the partial: no
   * empty one follows. After `ended` nothing of the session comes.
   */
  kind: 'listening' | 'partial' | 'final' | 'ended';
  /** '' except for `partial` and `final`. */
  text: string;
  /**
   * Only with `ended`. On `stopped`, `silence` (60 seconds without a word) and
   * `no_sound` (5 seconds without any sound) a partial that is left comes as
   * `final` first; on `interrupted`, `failed`, `privacy` and a cancel it is dropped.
   */
  reason: 'stopped' | 'silence' | 'no_sound' | 'interrupted' | 'failed' | 'privacy' | null;
}

export type MemloreCoreEvents = {
  /**
   * The vault was locked after the auto-lock interval in the background.
   * Sent as the app returns to the foreground, before it is active; the
   * privacy shield stays up until `releasePrivacyShield()` (or a ~2 s safety
   * timeout). Never sent while the vault was already locked.
   */
  onAutoLock: () => void;
  onScreenCaptureChange: (event: ScreenCaptureChangeEvent) => void;
  /**
   * The app is leaving the foreground while the vault is unlocked: save every
   * pending edit, then call `flushDone(id)`. Native holds its background
   * lock for the matching ack, at most ~2 s; it never waits to show the
   * privacy shield.
   */
  onFlushRequest: (event: FlushRequestEvent) => void;
  /**
   * The second lock and the invisible vault were re-locked natively after the
   * app went to the background (once the flush wait ended, every auto-lock
   * interval). Re-read `lockState()`. Arrives in either order with `onAutoLock`.
   */
  onLockSessionEnded: () => void;
  /** A running sync moved to `step`. */
  onSyncProgress: (event: SyncProgressEvent) => void;
  /** The sync status changed; every sync ends with one whose `running` is false. */
  onSyncStatus: (status: SyncStatus) => void;
  /** A sync changed entries under the app (a pull or a web edit): reload lists. */
  onEntriesChanged: () => void;
  /** At most ten a second, from the start of an import or export to its end. */
  onTransferProgress: (event: TransferProgressEvent) => void;
  /** The voice memo changed; about ten a second while recording. */
  onVoiceMemo: (event: VoiceMemoEvent) => void;
  /**
   * The dictation heard something or ended. Events arrive in their order, but the
   * answer of a call can overtake those sent before it.
   */
  onDictation: (event: DictationEvent) => void;
};

declare class MemloreCoreModule extends NativeModule<MemloreCoreEvents> {
  startupMode(): Promise<StartupMode>;
  /**
   * Creates the vault, leaves it unlocked and resolves with the 24-word phrase.
   * ERR_SYNC_BUSY as for `unlock`.
   */
  createVault(password: string): Promise<string>;
  /**
   * ERR_WRONG_PASSWORD. ERR_SYNC_BUSY when an account call that a lock could not
   * end is still running after 10 seconds: nothing changed, try again.
   */
  unlock(password: string): Promise<void>;
  lock(): Promise<void>;
  /** Answers while locked, and while a Face ID prompt is open. */
  biometricStatus(): Promise<BiometricStatus>;
  /** Whether Face ID/Touch ID unlocks this vault; answers while locked. */
  isBiometricUnlockEnabled(): Promise<boolean>;
  /**
   * Shows one Face ID/Touch ID prompt, then stores the unlock key. Rejects
   * with ERR_BIOMETRIC_CANCELLED, ERR_BIOMETRIC_DISABLED, or ERR_LOCKED while
   * the vault is locked.
   */
  enableBiometric(): Promise<void>;
  /** Idempotent. Rejects with ERR_LOCKED while the vault is locked. */
  disableBiometric(): Promise<void>;
  /**
   * Shows the Face ID/Touch ID prompt and unlocks. Rejects with
   * ERR_BIOMETRIC_CANCELLED or ERR_BIOMETRIC_DISABLED (use the password), and
   * with ERR_IO while already unlocked. ERR_SYNC_BUSY as for `unlock`.
   */
  unlockWithBiometric(): Promise<void>;
  /** Rejects with ERR_LOCKED while the vault is locked. */
  autoLockSeconds(): Promise<AutoLockSeconds>;
  /** Rejects with ERR_LOCKED while locked, ERR_FORMAT for any other value. */
  setAutoLockSeconds(seconds: AutoLockSeconds): Promise<void>;
  /** Takes the privacy shield off after handling `onAutoLock`. */
  releasePrivacyShield(): Promise<void>;
  /** Answers `onFlushRequest`; an id other than the latest request is ignored. */
  flushDone(id: number): Promise<void>;
  /** Whether the screen is being recorded, mirrored or AirPlayed now. */
  isScreenCaptured(): Promise<boolean>;
  /** Rejects with ERR_LOCKED while the vault is locked. */
  entryCount(): Promise<number>;
  /**
   * Page `page` of the entry list (1-based; 0 reads as 1), newest first:
   * every listed journal, or only `journalId` (ERR_NOT_FOUND unless listed,
   * ERR_SECOND_LOCK_REQUIRED for a locked journal listed redacted).
   */
  listEntries(journalId: string | null, page: number): Promise<EntryPage>;
  /**
   * Rejects with ERR_NOT_FOUND for an entry the list does not show, and with
   * ERR_SECOND_LOCK_REQUIRED for a locked one listed redacted.
   */
  getEntry(id: string): Promise<EntryDetail>;
  /**
   * Creates an entry with an empty body in `journalId` (ERR_NOT_FOUND unless
   * listed, ERR_SECOND_LOCK_REQUIRED for a locked journal listed redacted),
   * or else in the first visible, unlocked journal; resolves with its id.
   */
  createEntry(title: string, journalId?: string | null): Promise<string>;
  /** Sets the title as typed; '' clears it. */
  setEntryTitle(id: string, title: string): Promise<void>;
  /** null clears the emotion. */
  setEntryEmotion(id: string, emotion: Emotion | null): Promise<void>;
  /** Resolves with the new value. */
  toggleEntryFavorite(id: string): Promise<boolean>;
  /** Unix seconds (a fraction is dropped); marks the date user-edited. */
  setEntryDate(id: string, entryDate: number): Promise<void>;
  /**
   * Both the entry and the journal must be listed (else ERR_NOT_FOUND) and
   * readable: a locked one listed redacted is ERR_SECOND_LOCK_REQUIRED.
   */
  moveEntry(id: string, journalId: string): Promise<void>;
  trashEntry(id: string): Promise<void>;
  /** Most recently trashed first. */
  listTrash(): Promise<TrashRow[]>;
  /**
   * ERR_NOT_FOUND unless `listTrash` shows the entry. A redacted locked row
   * (Covered) can be restored: nothing is lost.
   */
  restoreEntry(id: string): Promise<void>;
  /**
   * Deletes for good; ERR_NOT_FOUND unless `listTrash` shows the entry
   * readably. A redacted locked row (Covered) is ERR_NOT_FOUND until the
   * second lock is revealed.
   */
  purgeEntry(id: string): Promise<void>;
  /**
   * Deletes for good the confirmed `ids` that `listTrash` still shows
   * readably; any other id is skipped, a redacted locked row (Covered) too.
   * Resolves with how many were deleted.
   */
  emptyTrash(ids: string[]): Promise<number>;
  listJournals(): Promise<Journal[]>;
  createJournal(name: string): Promise<Journal>;
  /** ERR_SECOND_LOCK_REQUIRED for a locked journal listed redacted. */
  renameJournal(id: string, name: string): Promise<Journal>;
  /** `color` is `#RRGGBB`, else ERR_FORMAT. Refused as `renameJournal` is. */
  setJournalColor(id: string, color: string): Promise<Journal>;
  /**
   * The delete confirmation's count (desktop's): live entries, locked ones
   * included. Trashed and invisible entries also go but are not counted.
   * ERR_SECOND_LOCK_REQUIRED for a locked journal listed redacted.
   */
  journalEntryCount(id: string): Promise<number>;
  /**
   * How many entries `listEntries` lists for the journal now (its `total`),
   * refused like it.
   */
  listedEntryCount(journalId: string): Promise<number>;
  /**
   * Deletes the journal and every entry in it, locked ones included
   * (irreversible). Rejects with ERR_LAST_JOURNAL for the last listed one,
   * ERR_SECOND_LOCK_REQUIRED for a locked journal listed redacted.
   */
  deleteJournal(id: string): Promise<void>;
  listTags(): Promise<Tag[]>;
  createTag(name: string): Promise<Tag>;
  /** Keeps the colour; '' is ERR_FORMAT, another tag's name ERR_NAME_TAKEN. */
  renameTag(id: string, name: string): Promise<Tag>;
  /** Also takes the tag off locked entries (desktop parity). */
  deleteTag(id: string): Promise<void>;
  addTagToEntry(entryId: string, tagId: string): Promise<void>;
  removeTagFromEntry(entryId: string, tagId: string): Promise<void>;
  /**
   * The entry's Yjs document (full state) as base64; '' when it has no body
   * yet. Rejects with ERR_NOT_FOUND for an entry the list does not show.
   */
  loadEntryYjs(id: string): Promise<string>;
  /**
   * The editor's save: the FULL document state (base64 of
   * `Y.encodeStateAsUpdate`), merged into the stored one like the desktop
   * save, plus the search text and the list preview.
   */
  saveEntryYjs(
    id: string,
    fullStateB64: string,
    contentText: string,
    previewText: string,
  ): Promise<void>;
  /**
   * At most 50 listed entries: a query ranks full-text matches; a blank query
   * with a filter lists the newest matching entries; a blank query without a
   * filter resolves with []. ERR_FORMAT for an unknown emotion or a
   * non-finite date (a fraction is dropped).
   */
  searchEntries(query: string, filters: SearchFilters): Promise<SearchResult[]>;
  /** Newest first; ERR_NOT_FOUND for an entry the list does not show. */
  listEntryVersions(entryId: string): Promise<Version[]>;
  /**
   * One version's Yjs document (full state) as base64; ERR_NOT_FOUND for a
   * version of another entry.
   */
  getEntryVersionContent(entryId: string, versionId: string): Promise<string>;
  /**
   * Keeps the entry's STORED document as a new version and prunes old ones
   * like the desktop; resolves with its id, or null when the text is blank.
   */
  snapshotEntryVersion(entryId: string): Promise<string | null>;
  /**
   * The entry's media, inline and attached, in the desktop's order.
   * ERR_NOT_FOUND for an entry the list does not show,
   * ERR_SECOND_LOCK_REQUIRED for a locked one listed redacted.
   */
  listEntryMedia(entryId: string): Promise<EntryMedia[]>;
  /**
   * The first photo or video of each entry (at most 50 ids, else ERR_FORMAT).
   * An entry without one, or one the list does not show readably, is left out.
   */
  entryThumbs(entryIds: string[]): Promise<EntryThumb[]>;
  /**
   * A small picture of a photo or a video for a list row, only from the files
   * on this device: source `none` when there is none, and after a lock or a
   * re-lock meanwhile. Never downloads. Refused like `listEntryMedia`.
   */
  localThumbnail(mediaId: string): Promise<MediaPreview>;
  /**
   * One media item's picture, fetched from the cloud when it is not on this
   * device (can take over a minute). Refused like `listEntryMedia`, but never
   * with ERR_MEDIA_UNAVAILABLE: a fetch that failed or was aborted, and a lock
   * or re-lock meanwhile, resolve with source `none` and null width and height
   * (`EntryMedia` has the size).
   * Audio never fetches a cloud thumbnail; an SVG is kind `file`, source `none`.
   */
  mediaPreview(mediaId: string): Promise<MediaPreview>;
  /**
   * Fetches the full file when it is not on this device and resolves once the
   * viewer is up. Refused like `listEntryMedia`, with ERR_MEDIA_UNAVAILABLE
   * when the fetch fails or the app is not active once the file is here, and
   * with ERR_MEDIA_NOT_PREVIEWABLE, before any fetch, for a file type the
   * phone does not preview.
   */
  openMedia(mediaId: string): Promise<void>;
  /**
   * Opens the photo picker (photos and videos, at most `limit`, never more than
   * 10) and attaches what the user picked to the entry, inline and one item
   * after the other; resolves with what was added once the last one is done
   * (originals can come from iCloud, videos are converted). [] when the user
   * cancelled, a lock or a trip to the background closed the picker, or one is
   * already open. A failed item is left out; with nothing added it rejects with
   * the first item's error: ERR_MEDIA_TOO_LARGE, ERR_FORMAT (not a readable
   * photo or video), ERR_MEDIA_UNAVAILABLE (the original cannot be fetched, or
   * the app went to the background meanwhile), ERR_LOCKED, or refused like
   * `listEntryMedia`. The entry's document is not changed: insert the nodes and
   * save it at once, since the next lock deletes media it does not show.
   */
  pickMedia(entryId: string, limit: number): Promise<EntryMedia[]>;
  /**
   * Takes one photo or video with the camera and attaches it like `pickMedia`; null
   * when the user cancelled or the camera was closed. How long a video may be
   * follows from the size limit (10 seconds to 5 minutes). It films with sound, so
   * it ends a dictation (`interrupted`), and rejects with ERR_MIC_UNAVAILABLE while
   * there is a voice memo that is neither saved nor discarded. ERR_IO unless
   * `isCameraAvailable()`.
   */
  captureMedia(entryId: string): Promise<EntryMedia | null>;
  /** Whether this device has a camera; not whether the app may use it. */
  isCameraAvailable(): Promise<boolean>;
  /**
   * Deletes those of `mediaIds` attached since the last unlock that the entry's
   * STORED document does not show (save it first); any other id is skipped.
   * Resolves with how many were deleted; refused like `listEntryMedia`.
   */
  removeUnreferencedMedia(entryId: string, mediaIds: string[]): Promise<number>;
  /**
   * Deletes a saved voice memo of the entry (attached, `audio/wav`), on every
   * device that syncs too; it cannot be brought back. ERR_NOT_FOUND when the item
   * is no voice memo of this entry or is gone; refused like `listEntryMedia`
   * (ERR_LOCKED, ERR_NOT_FOUND, ERR_SECOND_LOCK_REQUIRED). A call that rejects
   * deleted nothing.
   */
  deleteAudioMemo(entryId: string, mediaId: string): Promise<void>;

  // Voice memo: one at a time, recorded natively; JS never gets its file.
  // `onVoiceMemo` reports it.
  /**
   * Starts recording for the entry; a memo another screen left open is first
   * saved into its own entry. Refused like `getEntry` (ERR_LOCKED,
   * ERR_NOT_FOUND, ERR_SECOND_LOCK_REQUIRED) before anything starts, so
   * `starting` is reported only after that check. ERR_MIC_DENIED,
   * ERR_MIC_UNAVAILABLE, ERR_MEDIA_UNAVAILABLE.
   */
  startVoiceMemo(entryId: string): Promise<void>;
  pauseVoiceMemo(): Promise<void>;
  /**
   * ERR_MEDIA_UNAVAILABLE while the app is not active, ERR_MIC_UNAVAILABLE (the
   * memo stays paused), ERR_LOCKED.
   */
  resumeVoiceMemo(): Promise<void>;
  /** Ends the recording; the memo can then be played, saved or discarded. */
  stopVoiceMemo(): Promise<void>;
  /**
   * ERR_MEDIA_UNAVAILABLE while the app is not active, or when it does not play;
   * ERR_LOCKED.
   */
  playVoiceMemo(): Promise<void>;
  pauseVoicePlayback(): Promise<void>;
  /**
   * Attaches the memo to the entry it was started for, stopping it first while
   * recording or paused. A failed save keeps it in `preview`, but for
   * ERR_LOCKED, ERR_NOT_FOUND and ERR_SECOND_LOCK_REQUIRED: the entry is not
   * listed any more, the memo is deleted and ends with the reason `lost`.
   */
  saveVoiceMemo(): Promise<EntryMedia>;
  discardVoiceMemo(): Promise<void>;
  voiceMemoStatus(): Promise<VoiceMemoEvent>;
  /** The entry of the open memo (`starting` to `saving`); null when idle. */
  voiceMemoEntry(): Promise<string | null>;
  /**
   * True once when a memo was lost before it could be saved. False while the
   * vault is locked; ask again after the unlock.
   */
  takeLostVoiceMemo(): Promise<boolean>;

  // Dictation: speech to text on the phone only, one session at a time, reported
  // by `onDictation`. Nothing is recorded. A lock, a re-lock, a closed invisible
  // vault and an inactive app end it with `privacy`, `startVoiceMemo` and
  // `captureMedia` with `interrupted`. Never log what it hears.
  /** Never rejects. It can change while the app runs: ask before each start. */
  dictationLanguages(): Promise<Record<DictationLanguage, DictationLanguageState>>;
  /**
   * Downloads Apple's speech pack; resolves once the language is `ready`. Only
   * after the user asked for it. ERR_IO when the download failed,
   * ERR_SPEECH_UNAVAILABLE when the pack does not work or there is none.
   */
  downloadDictationLanguage(language: DictationLanguage): Promise<void>;
  /**
   * Resolves with the session's number once it listens, after any permission
   * alert. A session that runs ends first, without its last words: to keep them,
   * `stopDictation` and wait for its `ended`. ERR_MEDIA_UNAVAILABLE: it was ended
   * before it listened, or the app is not active: show nothing. ERR_MIC_DENIED,
   * ERR_MIC_UNAVAILABLE, ERR_SPEECH_DENIED, ERR_SPEECH_UNAVAILABLE (also for a
   * language that is not `ready`), ERR_LOCKED. A start that rejects sends no event.
   */
  startDictation(language: DictationLanguage): Promise<number>;
  /**
   * Waits for the last words, at most 2 seconds, and resolves once `ended` was
   * sent; at once when idle. Ends a start too. Never rejects.
   */
  stopDictation(): Promise<void>;
  /** Ends at once, without the last words; ends a start too. Never rejects. */
  cancelDictation(): Promise<void>;

  /** Predefined templates first, then user templates. */
  listTemplates(): Promise<Template[]>;
  /** Creates an empty user template; '' is ERR_FORMAT. */
  createTemplate(name: string, description?: string | null): Promise<Template>;
  /**
   * Renames and redescribes a user template and clears its content (desktop
   * parity). ERR_NOT_FOUND for a predefined template.
   */
  updateTemplate(id: string, name: string, description?: string | null): Promise<Template>;
  /** ERR_NOT_FOUND for a predefined template. */
  deleteTemplate(id: string): Promise<void>;

  // Second lock and invisible vault. The session (reveal, open vault) lives
  // in Rust and ends on `lock()`. Every call but `lockSecondLock` and
  // `closeInvisibleVault` rejects with ERR_LOCKED while the vault is locked.
  // Never log the passwords these take.
  lockState(): Promise<LockState>;
  /** Sets the first password (ERR_FORMAT when too short) and reveals. */
  setSecondLockPassword(password: string): Promise<void>;
  /** Resolves true and reveals for the right password; false changes nothing. */
  unlockSecondLock(password: string): Promise<boolean>;
  /** Ends the reveal. */
  lockSecondLock(): Promise<void>;
  /** ERR_WRONG_PASSWORD for a wrong old one, ERR_FORMAT for a short new one. */
  changeSecondLockPassword(oldPassword: string, newPassword: string): Promise<void>;
  /**
   * Removes the password and every lock flag, then ends the session (the
   * reveal and the open vault). ERR_WRONG_PASSWORD for a wrong password.
   */
  disableSecondLock(password: string): Promise<void>;
  /**
   * List locked rows redacted (true) or leave them out (false). With the
   * second lock set, turning it on needs the reveal (else
   * ERR_SECOND_LOCK_REQUIRED); turning it off is always allowed.
   */
  setSecondLockShowExistence(show: boolean): Promise<void>;
  /**
   * ERR_FORMAT for any other value. With the second lock set and not
   * revealed it may only shorten (0, never, counts as the longest): a longer
   * value or 0 is ERR_SECOND_LOCK_REQUIRED.
   */
  setSecondLockAutoLockMinutes(minutes: RelockMinutes): Promise<void>;
  /**
   * ERR_FORMAT for any other value. With no vault open it may only shorten
   * (0, never, counts as the longest): a longer value or 0 is ERR_IO.
   */
  setInvisibleAutoLockMinutes(minutes: RelockMinutes): Promise<void>;
  /**
   * Unlocking a locked entry needs the reveal (ERR_SECOND_LOCK_REQUIRED or
   * ERR_NOT_FOUND otherwise). ERR_IO keeps the engine's text (second lock not
   * set, entry in Trash).
   */
  setEntryLocked(entryId: string, locked: boolean): Promise<void>;
  /** The rules of `setEntryLocked`, for a listed journal. */
  setJournalLocked(journalId: string, locked: boolean): Promise<void>;
  /**
   * Opens the vault this password opens, or creates an empty one: the same
   * result either way. ERR_FORMAT for a short password, else ERR_IO.
   */
  openInvisibleVault(password: string): Promise<void>;
  closeInvisibleVault(): Promise<void>;
  /**
   * Changes the open vault's password (merging into the vault the new one
   * opens, if any). ERR_FORMAT for a short new password; every other refusal
   * is ERR_IO.
   */
  changeInvisibleVaultPassword(oldPassword: string, newPassword: string): Promise<void>;
  /** Deletes every empty vault and closes the open one if it was removed. */
  removeEmptyInvisibleVaults(): Promise<void>;
  /**
   * Moves an entry into the open vault (ERR_IO with no vault open) or out of
   * it; clears its lock flag.
   */
  setEntryInvisible(entryId: string, invisible: boolean): Promise<void>;
  /** The rules of `setEntryInvisible`, for a listed journal and its entries. */
  setJournalInvisible(journalId: string, invisible: boolean): Promise<void>;

  // Google Drive and sync. The OAuth tokens, PKCE verifier and state stay in
  // Rust and the Keychain; JS only passes the one-time callback URL back.
  // Never log the callback URL, the recovery phrase or the passwords these take.
  /**
   * Starts a Google sign-in. ERR_IO when Drive is not configured on this build
   * (no `MemloreGoogleIosClientId` in Info.plist).
   */
  driveConnectBegin(): Promise<DriveConnectStart>;
  /**
   * Finishes the sign-in with the auth session's callback URL. ERR_LOCKED while
   * locked (except at first launch), ERR_VAULT_NOT_EMPTY when Drive holds a
   * different vault and this phone has entries (undone: disconnected, nothing
   * changed), ERR_IO for a bad or expired callback or a sync in progress.
   */
  driveConnectComplete(sessionId: string, callbackUrl: string): Promise<ConnectOutcome>;
  /**
   * Presents the folder picker for the iCloud Drive sync folder and stages
   * the pick in memory (lost on app kill) until `icloudConnect` promotes it;
   * the live bookmark and access are untouched until then. ERR_CANCELLED when
   * the user closes it, ERR_NOT_ICLOUD_FOLDER for a folder outside iCloud Drive.
   */
  icloudPickFolder(): Promise<{ name: string }>;
  /**
   * Connects the picked iCloud folder, with the outcomes of a Drive connect.
   * ERR_FOLDER_UNAVAILABLE (no pick, or the folder is gone: never created),
   * ERR_NOT_SYNC_FOLDER, ERR_VAULT_NOT_EMPTY, ERR_LOCKED, ERR_IO for a sync
   * in progress. Except for a sync in progress or a locked vault, a failure or
   * `no_cloud_vault` forgets the pick.
   */
  icloudConnect(): Promise<ConnectOutcome>;
  /** Drops an unfinished sign-in (the auth session was cancelled). */
  driveConnectCancel(sessionId: string): Promise<void>;
  /** Ends a running sync, then forgets this phone's tokens and Drive settings; never revokes at Google. */
  driveDisconnect(): Promise<void>;
  /** ERR_LOCKED while the vault is locked. */
  driveStatus(): Promise<DriveStatus>;
  /**
   * Checks the phrase against the cloud vault of `sessionId`, changing
   * nothing. ERR_WRONG_PHRASE; ERR_VAULT_NOT_EMPTY unless this is an empty
   * first launch or the vault is unlocked.
   */
  onboardValidatePhrase(sessionId: string, phrase: string): Promise<void>;
  /**
   * Joins the cloud vault of `sessionId` at first launch with a new local
   * password; the vault is unlocked afterwards. ERR_VAULT_NOT_EMPTY (nothing
   * written), ERR_FORMAT for a short password, ERR_WRONG_PHRASE, ERR_SYNC_BUSY
   * as for `unlock`.
   */
  onboardComplete(sessionId: string, phrase: string, password: string): Promise<void>;
  /**
   * Re-pairs this unlocked phone with the cloud vault through the phrase and
   * sets `password`; keeps the phone's entries. ERR_LOCKED, ERR_FORMAT,
   * ERR_WRONG_PHRASE.
   */
  rePair(phrase: string, password: string): Promise<void>;
  /**
   * Checks again whether the cloud still needs a re-pair: true when the block
   * was cleared; false when it stands, there is no cloud or a sync is running.
   */
  recheckRePair(): Promise<boolean>;
  /**
   * Starts a sync and resolves at once (events report it): false when one is
   * already running. `manual` (the user asked) also resets the failure
   * backoff. ERR_LOCKED while the vault is locked.
   */
  syncNow(manual: boolean): Promise<boolean>;
  /** One scheduler tick (native timer, every 5 s while active and unlocked); true when a sync started. */
  syncTick(): Promise<boolean>;
  /** The app came to the foreground: the next tick may retry a failed sync early (with a cooldown). */
  syncKick(): Promise<void>;
  /** ERR_LOCKED while the vault is locked. */
  syncStatus(): Promise<SyncStatus>;

  // Account management. Never log the passwords, the phrases, or a device's
  // name or id. The calls that wait for the cloud (`rotateKeys`,
  // `resetRecoveryPhrase`, `revokeDevice`, `resumeRotation`, `refreshDevices`,
  // `removeDevice`) end a running sync first, run one after the other, and end
  // with ERR_LOCKED when the vault locks meanwhile. ERR_IO also means that one
  // took too long: read `syncStatus()` again, the vault may be locked by then.
  /**
   * Changes the vault password; the vault stays unlocked and the recovery
   * phrase stays the same. Face ID goes off. A connected vault uploads the
   * change with the next sync. ERR_LOCKED, ERR_WRONG_PASSWORD for a wrong
   * current one, ERR_FORMAT for a short new one, ERR_ROTATION_PENDING,
   * ERR_SYNC_BUSY.
   */
  changePassword(currentPassword: string, newPassword: string): Promise<void>;
  /**
   * Forgot password: sets `newPassword` with the 24 words, offline, and leaves
   * the vault unlocked. Only while locked, `boot_file_corrupt` included. The
   * recovery phrase stays the same; Face ID goes off. ERR_FORMAT for words that
   * are no recovery phrase or a short password, ERR_WRONG_PHRASE for another
   * vault's, ERR_NO_RECOVERY_SLOT, ERR_BOOT_FILE_UNREPAIRABLE, ERR_SYNC_BUSY
   * while an account call or its Face ID prompt still runs. A failure leaves
   * the vault locked.
   */
  recoverWithPhrase(phrase: string, newPassword: string): Promise<void>;
  /**
   * The rotation to finish with `resumeRotation`, or null; also null while an
   * account call works on it. Changes nothing. Ask after every unlock and after
   * every failed rotation. ERR_LOCKED while the vault is locked.
   */
  pendingRotation(): Promise<PendingRotation | null>;
  /**
   * Gives the vault new keys. The recovery phrase stays the same, and `phrase`
   * must be it. Every other device must re-pair with it. With Face ID on, one
   * prompt follows; a cancel turns Face ID off. Takes up to three minutes.
   * ERR_LOCKED, ERR_WRONG_PASSWORD, ERR_WRONG_PHRASE, ERR_FORMAT for words that
   * are no phrase, ERR_SYNC_BUSY, ERR_ROTATION_PENDING while an earlier one is
   * unfinished, ERR_IO. After ERR_IO or ERR_LOCKED it may have started: ask
   * `pendingRotation()` (once unlocked).
   */
  rotateKeys(password: string, phrase: string): Promise<void>;
  /**
   * Checks the vault password and resolves with 24 new words to write down.
   * Nothing changes yet: the current phrase stays the valid one until
   * `resetRecoveryPhrase`. The same words until then or until
   * `cancelPhraseReset`, also after a lock (not after an app kill).
   * ERR_WRONG_PASSWORD, ERR_LOCKED, ERR_ROTATION_PENDING, ERR_SYNC_BUSY.
   */
  beginPhraseReset(password: string): Promise<string>;
  /**
   * Forgets the words of `beginPhraseReset`; the current phrase stays valid.
   * Also while locked. ERR_SYNC_BUSY while an account call runs.
   */
  cancelPhraseReset(): Promise<void>;
  /**
   * Gives the vault new keys and makes the words of `beginPhraseReset` its
   * recovery phrase: the old phrase opens nothing any more, and every other
   * device must re-pair with the new one. ERR_FORMAT when there are no such
   * words. Needs a connected cloud (ERR_IO). Otherwise as `rotateKeys`. When it
   * leaves a pending rotation, the new words become valid with
   * `resumeRotation`: the user keeps both phrases until then.
   */
  resetRecoveryPhrase(password: string): Promise<void>;
  /**
   * Cuts the device `deviceId` off by giving the vault new keys. The recovery
   * phrase stays the same, and `phrase` must be it; every other device must
   * re-pair with it. ERR_NOT_FOUND for a device `listDevices` does not show,
   * ERR_IO for this phone. Otherwise as `rotateKeys`.
   */
  revokeDevice(deviceId: string, password: string, phrase: string): Promise<void>;
  /**
   * Finishes the rotation of `pendingRotation`; false when there is none. The
   * valid phrase is then the one that rotation was started for: the new words
   * after a reset, else the unchanged one. `phrase` is needed only for a revoke
   * (ERR_FORMAT without it). Otherwise as `rotateKeys`; after any error ask
   * `pendingRotation()` again. ERR_SYNC_BUSY that comes back each time: a
   * recovery on another device moved the cloud ahead, and trying again does not
   * help.
   *
   * ERR_LOCKED also when the rotation is over but this phone still ran on the
   * old keys: the vault has locked itself. Ask for the password, then call
   * `recheckRePair()` and read `syncStatus()`.
   */
  resumeRotation(password: string, phrase?: string | null): Promise<boolean>;
  /**
   * The devices as this phone last saw them, oldest first, this phone included.
   * No network. ERR_LOCKED while the vault is locked.
   */
  listDevices(): Promise<Device[]>;
  /**
   * Reads the cloud's device list into the local one and resolves with that.
   * No key and no phrase changes. Up to 30 seconds, and it ends a running sync:
   * not on every render. After a rotation the other devices are missing until
   * they re-pair. ERR_LOCKED, ERR_SYNC_BUSY, ERR_IO without a connected cloud.
   */
  refreshDevices(): Promise<Device[]>;
  /**
   * Names this phone (stored trimmed); the others see it after the next sync,
   * which this does not start. ERR_FORMAT for a blank name or one over 80
   * characters or 128 bytes, ERR_LOCKED while the vault is locked.
   */
  renameThisDevice(name: string): Promise<void>;
  /**
   * Takes another device off the list, here and in the cloud. No key and no
   * phrase changes: it still has access and comes back with its next sync;
   * `revokeDevice` cuts it off. ERR_NOT_FOUND for a device `listDevices` does
   * not show, ERR_IO for this phone. Otherwise as `refreshDevices`.
   */
  removeDevice(deviceId: string): Promise<void>;

  // Import, export and recovery sheet. A file is a token of a staged copy, never
  // a path. Every copy is deleted at a lock, and those of an export or a sheet
  // when the app goes to the background: their token is then ERR_NOT_FOUND. Never
  // log the passwords and phrases these take or give, nor a file's name.
  /** ERR_LOCKED while the vault is locked. */
  exportPreview(): Promise<ExportPreview>;
  /**
   * Writes what the lists show readably now to a `.memlore.zip`, unencrypted.
   * `password` is the vault's. `fetchMissing` downloads the attachments that are
   * not on this phone. Hand the token to `discardStaged` when done with it.
   * ERR_WRONG_PASSWORD, ERR_TRANSFER_CANCELLED, ERR_TRANSFER_CHANGED,
   * ERR_SYNC_INCOMPLETE, ERR_NO_SPACE, ERR_SYNC_BUSY. ERR_LOCKED also with the
   * vault still open: locked entries were covered again or the invisible vault
   * closed. No file is left after an error.
   */
  exportVault(password: string, fetchMissing: boolean): Promise<ExportResult>;
  /**
   * Opens the system's picker for a file or folder of `source`. ERR_CANCELLED
   * when it was closed. The token is for `importArchive`, then `discardStaged`.
   */
  pickImport(source: ImportSource): Promise<PickedImport>;
  /**
   * Adds what was picked to the vault; nothing here is deleted. `journalId` is
   * where new entries go (ERR_NOT_FOUND unless listed readably), null the first
   * journal; ignored for `memlore`. After `cancelTransfer` it resolves with
   * `cancelled` and what it had added. ERR_FORMAT for a damaged or other file,
   * ERR_NO_SPACE, ERR_SYNC_BUSY, ERR_LOCKED when the vault locked (then
   * `lastInterruptedImport`), ERR_IO for a token that is not there.
   */
  importArchive(token: string, journalId: string | null): Promise<ImportResult>;
  /**
   * Stops the running import or export, which ends with its own call: a download
   * can keep it for minutes. Nothing when none runs, also while an export still
   * checks the password.
   */
  cancelTransfer(): Promise<void>;
  /**
   * How many entries the last import had added when a lock ended it, 0 included;
   * told once. Null (it may arrive as undefined) when there is none, and while
   * locked.
   */
  lastInterruptedImport(): Promise<number | null>;
  /**
   * The recovery sheet (a PDF) of a phrase that is on the screen now; it is not
   * checked against the vault. ERR_FORMAT for words that are no phrase,
   * ERR_LOCKED.
   */
  makeRecoverySheet(phrase: string): Promise<{ token: string }>;
  /**
   * The same for a phrase the user typed, which must be this vault's.
   * ERR_WRONG_PASSWORD, ERR_WRONG_PHRASE, ERR_FORMAT, ERR_NO_RECOVERY_SLOT,
   * ERR_ROTATION_PENDING, ERR_SYNC_BUSY, ERR_LOCKED.
   */
  makeVaultRecoverySheet(password: string, phrase: string): Promise<{ token: string }>;
  /**
   * Opens the system's picker for a recovery sheet (a PDF or a picture) and
   * resolves with its 24 words; also while locked and without a vault.
   * ERR_CANCELLED, ERR_FORMAT when the file holds no phrase.
   */
  pickRecoverySheet(): Promise<string>;
  /** Shows a staged file; resolves once the viewer is up. ERR_NOT_FOUND. */
  previewStaged(token: string): Promise<void>;
  /**
   * Opens the share sheet and resolves once it has closed. It does not delete
   * the file. ERR_NOT_FOUND, and ERR_MEDIA_UNAVAILABLE for a recovery sheet while
   * the screen is recorded or mirrored; a recording that starts later closes it.
   */
  shareStaged(token: string): Promise<{ completed: boolean }>;
  /** Deletes a staged file, or ends the access to a picked one. Any token is fine. */
  discardStaged(token: string): Promise<void>;

  /**
   * Deletes this phone's vault after checking `password` (ERR_WRONG_PASSWORD
   * changes nothing): ends the sync, locks, removes the vault files and both
   * Keychain items; `startupMode()` then reports `first_launch`. ERR_IO when
   * the vault could not be closed (it stays locked, every file kept).
   */
  deleteVault(password: string): Promise<void>;
}

const MemloreCore = requireNativeModule<MemloreCoreModule>('MemloreCore');

export default MemloreCore;
