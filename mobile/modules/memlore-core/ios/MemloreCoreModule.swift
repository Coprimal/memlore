import ExpoModulesCore
import Foundation
import LocalAuthentication
import UIKit
import os

/// Every engine call runs on this serial background queue, so the lazy
/// creation in `EngineHolder` never races and the JS thread never blocks.
private let engineQueue = DispatchQueue(label: "app.memlore.mobile.engine", qos: .userInitiated)

/// The media calls that can block for as long as iCloud or the network takes,
/// or decode a picture, never run on `engineQueue`. Previews and opens have a
/// queue each: slow cloud thumbnails never hold up an item the user tapped.
private let previewQueue = mediaQueue(name: "app.memlore.mobile.media.preview", limit: 4)
private let openQueue = mediaQueue(name: "app.memlore.mobile.media.open", limit: 2)
/// Serial: `MediaIngest` wipes the whole staging folder after each run.
private let ingestQueue = mediaQueue(name: "app.memlore.mobile.media.ingest", limit: 1)

/// The account calls that wait for the cloud (up to three minutes): never on
/// `engineQueue`, where `lock()` has to get through to end them. Serial. Its
/// blocks never wait for `engineQueue` (`onAccountQueue`), so `engineQueue` may
/// wait for them (`waitForAccountCalls`).
private let accountQueue = DispatchQueue(
  label: "app.memlore.mobile.account", qos: .userInitiated)

/// The running import or export, for as long as it takes. Serial. Only the
/// engine reference is taken on `engineQueue` (`withTransferEngine`), so nothing
/// on `engineQueue` may wait for this queue.
private let transferQueue = DispatchQueue(
  label: "app.memlore.mobile.transfer", qos: .userInitiated)

/// How long an unlock waits for the account calls. A lock before it has ended
/// the account tasks already; not one that iCloud blocks, a Face ID prompt, or
/// a re-pair recheck (a lock does not end that one).
private let accountCallsTimeout: DispatchTimeInterval = .seconds(10)

private func mediaQueue(name: String, limit: Int) -> OperationQueue {
  let queue = OperationQueue()
  queue.name = name
  queue.maxConcurrentOperationCount = limit
  queue.qualityOfService = .userInitiated
  return queue
}

/// One engine per process, rooted at Application Support/vault. Expo creates
/// a new module instance on a JS reload; the engine (and its DB connection)
/// stays. Only touched on `engineQueue`.
private final class EngineHolder: @unchecked Sendable {
  static let shared = EngineHolder()
  private var engine: MemloreEngine?

  func get() throws -> MemloreEngine {
    if let engine {
      return engine
    }
    // What a killed app left there.
    MediaIngest.wipeStaging()
    MediaIngest.wipeCapture()
    TransferStaging.wipe()
    VoiceRecorder.wipeStaging()
    let vault = try Self.vaultFolder()
    protectVaultFolder(vault)
    let appVersion =
      Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "0.0.0"
    let created = try MemloreEngine(appDataDir: vault.path, appVersion: appVersion)
    // The iOS OAuth client id (app.config.ts). Absent: Drive sign-in and
    // sync report "not configured". Never logged.
    if let clientId = Bundle.main.object(forInfoDictionaryKey: "MemloreGoogleIosClientId")
      as? String, !clientId.isEmpty
    {
      created.configureDrive(clientId: clientId)
    }
    engine = created
    return created
  }

  /// Applies `protectVaultFolder` again before a new vault is written there
  /// (create, onboard): `deleteVault` removed the files of the old one.
  /// Idempotent.
  func protectVault() throws {
    protectVaultFolder(try Self.vaultFolder())
  }

  private static func vaultFolder() throws -> URL {
    let support = try FileManager.default.url(
      for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
    return support.appendingPathComponent("vault", isDirectory: true)
  }
}

/// CompleteUntilFirstUserAuthentication, not Complete: M2's background sync
/// has to read the vault while the device is locked.
private let vaultProtection: [FileAttributeKey: Any] = [
  .protectionKey: FileProtectionType.completeUntilFirstUserAuthentication
]

/// Applied before the engine opens `memlore.db`, on every launch (all steps
/// are idempotent). Best effort: a failure is logged and the vault still
/// opens, since the files work without these attributes.
private func protectVaultFolder(_ vault: URL) {
  let fileManager = FileManager.default
  protectFolder(vault, name: "vault")
  // The engine's `media_dir()`. Its files inherit the folder's class.
  protectFolder(vault.appendingPathComponent("media", isDirectory: true), name: "media")
  // Non-recursive: the engine writes only siblings of `memlore.db` and the
  // media files here.
  do {
    for file in try fileManager.contentsOfDirectory(at: vault, includingPropertiesForKeys: nil) {
      do {
        try fileManager.setAttributes(vaultProtection, ofItemAtPath: file.path)
      } catch {
        NSLog("[MemloreCore] could not set a vault file's protection class (\(errorCode(error)))")
      }
    }
  } catch {
    NSLog("[MemloreCore] could not list the vault folder (\(errorCode(error)))")
  }
}

/// Creates `folder`, sets its protection class and excludes it from backups.
/// `name` is for the log.
private func protectFolder(_ folder: URL, name: String) {
  let fileManager = FileManager.default
  do {
    try fileManager.createDirectory(
      at: folder, withIntermediateDirectories: true, attributes: vaultProtection)
  } catch {
    NSLog("[MemloreCore] could not create the \(name) folder (\(errorCode(error)))")
  }
  // `createDirectory` only applies the class to a folder it creates. New
  // files (SQLite's -wal/-shm/-journal, the boot file's temp-then-rename)
  // inherit the folder's class, so an existing folder needs it set too.
  do {
    try fileManager.setAttributes(vaultProtection, ofItemAtPath: folder.path)
  } catch {
    NSLog("[MemloreCore] could not protect the \(name) folder (\(errorCode(error)))")
  }
  // Excluded from iCloud and computer backups (decision 4): the boot file
  // holds the master key wrapped by the password, and a backup copy would
  // allow offline password guessing. The media files are decrypted.
  do {
    var values = URLResourceValues()
    values.isExcludedFromBackup = true
    var url = folder
    try url.setResourceValues(values)
  } catch {
    NSLog("[MemloreCore] could not exclude the \(name) folder from backups (\(errorCode(error)))")
  }
}

/// A system error for the log: its text can hold a path.
func errorCode(_ error: Error) -> String {
  let error = error as NSError
  return "\(error.domain) \(error.code)"
}

/// Maps engine errors to the codes `index.ts` documents. Rust messages carry
/// no key material; passwords and phrases are never part of a message here.
private func toException(_ error: Error) -> Exception {
  switch error {
  case MemloreError.Locked:
    return Exception(name: "MemloreLocked", description: "The vault is locked", code: "ERR_LOCKED")
  case MemloreError.WrongPassword:
    return Exception(
      name: "MemloreWrongPassword", description: "Wrong password", code: "ERR_WRONG_PASSWORD")
  case MemloreError.Io(let msg):
    return Exception(name: "MemloreIo", description: msg, code: "ERR_IO")
  case MemloreError.Format(let msg):
    return Exception(name: "MemloreFormat", description: msg, code: "ERR_FORMAT")
  case MemloreError.BiometricDisabled(let msg):
    return biometricDisabled(msg)
  case MemloreError.BiometricCancelled:
    return biometricCancelled()
  case MemloreError.NotFound:
    return Exception(name: "MemloreNotFound", description: "Not found", code: "ERR_NOT_FOUND")
  case MemloreError.NameTaken:
    return Exception(
      name: "MemloreNameTaken", description: "Another tag has this name", code: "ERR_NAME_TAKEN")
  case MemloreError.LastJournal:
    return Exception(
      name: "MemloreLastJournal", description: "The last journal cannot be deleted",
      code: "ERR_LAST_JOURNAL")
  case MemloreError.SecondLockRequired:
    return Exception(
      name: "MemloreSecondLockRequired", description: "The second lock is locked",
      code: "ERR_SECOND_LOCK_REQUIRED")
  case MemloreError.VaultNotEmpty:
    return Exception(
      name: "MemloreVaultNotEmpty", description: "This phone's vault already holds entries",
      code: "ERR_VAULT_NOT_EMPTY")
  case MemloreError.WrongPhrase:
    return Exception(
      name: "MemloreWrongPhrase", description: "Wrong recovery phrase", code: "ERR_WRONG_PHRASE")
  case MemloreError.FolderUnavailable:
    return Exception(
      name: "MemloreFolderUnavailable", description: "The sync folder is not available",
      code: "ERR_FOLDER_UNAVAILABLE")
  case MemloreError.NotASyncFolder:
    return Exception(
      name: "MemloreNotASyncFolder", description: "This folder is not a Memlore sync folder",
      code: "ERR_NOT_SYNC_FOLDER")
  case MemloreError.MediaTooLarge(let limitBytes):
    return Exception(
      name: "MemloreMediaTooLarge",
      description: "The file is larger than the limit of \(limitBytes) bytes",
      code: "ERR_MEDIA_TOO_LARGE")
  case MemloreError.MediaUnavailable:
    return Exception(
      name: "MemloreMediaUnavailable", description: "This media is not available right now",
      code: "ERR_MEDIA_UNAVAILABLE")
  case MemloreError.NoRecoverySlot:
    return Exception(
      name: "MemloreNoRecoverySlot", description: "This phone has no recovery slot now",
      code: "ERR_NO_RECOVERY_SLOT")
  case MemloreError.BootFileUnrepairable:
    return Exception(
      name: "MemloreBootFileUnrepairable", description: "The boot file cannot be repaired",
      code: "ERR_BOOT_FILE_UNREPAIRABLE")
  case MemloreError.SyncBusy:
    return Exception(
      name: "MemloreSyncBusy", description: "A sync or an account action is running",
      code: "ERR_SYNC_BUSY")
  case MemloreError.RotationPending:
    return Exception(
      name: "MemloreRotationPending", description: "A key rotation is not finished",
      code: "ERR_ROTATION_PENDING")
  case MemloreError.TransferCancelled:
    return Exception(
      name: "MemloreTransferCancelled", description: "The import or export was stopped",
      code: "ERR_TRANSFER_CANCELLED")
  case MemloreError.NotEnoughSpace:
    return Exception(
      name: "MemloreNotEnoughSpace", description: "Not enough free space on this phone",
      code: "ERR_NO_SPACE")
  case MemloreError.SyncIncomplete:
    return Exception(
      name: "MemloreSyncIncomplete", description: "The first full sync has not finished",
      code: "ERR_SYNC_INCOMPLETE")
  case MemloreError.TransferChanged:
    return Exception(
      name: "MemloreTransferChanged", description: "The vault changed during the export",
      code: "ERR_TRANSFER_CHANGED")
  case MediaError.notPreviewable:
    return Exception(
      name: "MemloreMediaNotPreviewable", description: "This type of file cannot be opened here",
      code: "ERR_MEDIA_NOT_PREVIEWABLE")
  case MediaError.noPresenter:
    return Exception(
      name: "MemloreIo", description: "No view controller to present the viewer", code: "ERR_IO")
  case VoiceError.micDenied:
    return Exception(
      name: "MemloreMicDenied", description: "The app may not use the microphone",
      code: "ERR_MIC_DENIED")
  case VoiceError.micUnavailable:
    return Exception(
      name: "MemloreMicUnavailable", description: "The microphone is not available right now",
      code: "ERR_MIC_UNAVAILABLE")
  case DictationError.speechDenied:
    return Exception(
      name: "MemloreSpeechDenied", description: "The app may not use speech recognition",
      code: "ERR_SPEECH_DENIED")
  case DictationError.speechUnavailable:
    return Exception(
      name: "MemloreSpeechUnavailable",
      description: "Speech recognition is not available on this phone right now",
      code: "ERR_SPEECH_UNAVAILABLE")
  default:
    return Exception(name: "MemloreIo", description: error.localizedDescription, code: "ERR_IO")
  }
}

/// Runs `body` with the shared engine, rethrowing engine errors as coded
/// Expo exceptions.
private func withEngine<T>(_ body: (MemloreEngine) throws -> T) throws -> T {
  do {
    return try body(EngineHolder.shared.get())
  } catch {
    throw toException(error)
  }
}

/// Runs `body` with the shared engine on `queue` (`previewQueue`, `openQueue`
/// or `ingestQueue`); it settles `promise` itself unless it throws. Like
/// `syncTickVault`, only the engine reference is taken on `engineQueue`. `onError`
/// runs on `queue` before the rejection, also when `body` never ran.
private func onMediaQueue(
  _ queue: OperationQueue, _ promise: Promise, onError: (() -> Void)? = nil,
  _ body: @escaping (MemloreEngine) throws -> Void
) {
  queue.addOperation {
    autoreleasepool {
      do {
        try body(engineQueue.sync { try EngineHolder.shared.get() })
      } catch {
        onError?()
        promise.reject(toException(error))
      }
    }
  }
}

/// Runs `body`, an import or export, with the shared engine. Call on
/// `transferQueue`. Like `onMediaQueue`, only the engine reference is taken on
/// `engineQueue`.
private func withTransferEngine<T>(_ body: (MemloreEngine) throws -> T) throws -> T {
  do {
    return try body(engineQueue.sync { try EngineHolder.shared.get() })
  } catch {
    throw toException(error)
  }
}

/// Runs `body` with the shared engine on `accountQueue`; it settles `promise`
/// itself unless it throws. Call on `engineQueue`: the engine reference is taken
/// here, before the hop. Taken on `accountQueue` with `engineQueue.sync`, as
/// `onMediaQueue` does, a queued call and an unlock in `waitForAccountCalls`
/// would wait for each other.
///
/// The engine can have locked itself in a call that failed (a resume that ends
/// on the keys from before the rotation): `lockIfEngineLocked` follows it,
/// queued before the rejection.
private func onAccountQueue(
  _ promise: Promise, _ body: @escaping (MemloreEngine) throws -> Void
) {
  let engine: MemloreEngine
  do {
    engine = try EngineHolder.shared.get()
  } catch {
    promise.reject(toException(error))
    return
  }
  accountQueue.async {
    do {
      try body(engine)
    } catch {
      engineQueue.async { lockIfEngineLocked(engine) }
      promise.reject(toException(error))
    }
  }
}

/// Call on `engineQueue` before every engine call that opens a vault (unlock,
/// Face ID, recovery, create, onboarding): `resumeRotation` can lock the engine
/// on `accountQueue`, and the Face ID prompt after a rotation ends with a write
/// of the boot file there. Neither may run beside an unlock (see
/// `autoLockVault`). Waits for every account call queued before; when one does
/// not end in time it throws `SyncBusy` and the vault stays as it is, so
/// `engineQueue` is never held for good.
private func waitForAccountCalls() throws {
  let idle = DispatchSemaphore(value: 0)
  accountQueue.async { idle.signal() }
  guard idle.wait(timeout: .now() + accountCallsTimeout) == .success else {
    throw MemloreError.SyncBusy
  }
}

private func biometricDisabled(_ msg: String) -> Exception {
  Exception(name: "MemloreBiometricDisabled", description: msg, code: "ERR_BIOMETRIC_DISABLED")
}

private func biometricCancelled() -> Exception {
  Exception(
    name: "MemloreBiometricCancelled", description: "Biometric unlock was cancelled",
    code: "ERR_BIOMETRIC_CANCELLED")
}

/// A failed `evaluatePolicy`. A failed match counts as cancelled, like
/// `errSecAuthFailed` in the FFI keystore: nothing changed.
private func toBiometricException(_ error: Error?) -> Exception {
  guard let error = error as? LAError else {
    let msg = error?.localizedDescription ?? "The biometric check failed"
    return Exception(name: "MemloreIo", description: msg, code: "ERR_IO")
  }
  switch error.code {
  case .userCancel, .appCancel, .systemCancel, .userFallback, .authenticationFailed:
    return biometricCancelled()
  case .biometryNotAvailable, .biometryNotEnrolled, .biometryLockout, .passcodeNotSet:
    return biometricDisabled(error.localizedDescription)
  default:
    return Exception(name: "MemloreIo", description: error.localizedDescription, code: "ERR_IO")
  }
}

/// The auto-lock interval read from the vault at the last unlock, for
/// `DeviceSecurity`, which needs it while the vault is locked. Never read
/// from the engine while locked.
@MainActor
enum AutoLockCache {
  /// The engine's default (`AUTO_LOCK_DEFAULT`): used until the first
  /// unlock, and when the read fails. Never 0 and never "don't lock".
  nonisolated static let defaultSeconds: UInt32 = 60
  static var seconds: UInt32 = defaultSeconds
}

private func cacheAutoLockSeconds(_ seconds: UInt32) {
  DispatchQueue.main.async {
    MainActor.assumeIsolated { AutoLockCache.seconds = seconds }
  }
}

/// Call on `engineQueue` right after an unlock or a vault creation
/// succeeded. A failed read keeps the unlock and caches the default.
private func refreshAutoLockCache(_ engine: MemloreEngine) {
  do {
    cacheAutoLockSeconds(try engine.autoLockSeconds())
  } catch {
    NSLog("[MemloreCore] could not read the auto-lock interval: \(error)")
    cacheAutoLockSeconds(AutoLockCache.defaultSeconds)
  }
}

/// Mirrors the engine's lock state for `DeviceSecurity` (and the sync timer,
/// which follows it). Call on `engineQueue` right after the engine call
/// succeeded: the main thread runs these in engine-queue order, so the flag
/// ends in the engine's state. An unlock (password, Face ID, recovery, create,
/// onboarding) also kicks the scheduler here, before the timer starts; a lock
/// or a vault delete wipes the staged media and what was staged for an import, an
/// export or a recovery sheet: `lock()` has waited for a running one. What is left
/// of a voice memo goes too.
private func markVault(unlocked: Bool) {
  if unlocked {
    (try? EngineHolder.shared.get())?.syncKick()
  } else {
    MediaIngest.wipeStaging()
    MediaIngest.wipeCapture()
    StagedFiles.shared.wipe()
    VoiceRecorder.shared.drop()
  }
  DispatchQueue.main.async {
    MainActor.assumeIsolated {
      DeviceSecurity.vaultUnlocked = unlocked
      if !unlocked { VoiceRecorder.shared.drop() }
    }
  }
}

/// The engine answered `Locked` where an open vault was expected. Call on
/// `engineQueue`. Main decides: after a lock that already cleared the flag
/// this changes nothing, else it is an auto-lock
/// (`DeviceSecurity.engineFoundLocked`).
private func markEngineLocked() {
  MediaIngest.wipeStaging()
  MediaIngest.wipeCapture()
  StagedFiles.shared.wipe()
  VoiceRecorder.shared.drop()
  DispatchQueue.main.async {
    MainActor.assumeIsolated { DeviceSecurity.engineFoundLocked() }
  }
}

/// After a failed account call: the engine can have locked itself in it (a
/// resume that ends on the keys from before the rotation). Asks the engine.
/// Call on `engineQueue`.
private func lockIfEngineLocked(_ engine: MemloreEngine) {
  do {
    _ = try engine.autoLockSeconds()
  } catch MemloreError.Locked {
    markEngineLocked()
  } catch {
    // Unknown: keep the flag, as `markVaultIfLocked` does.
  }
}

/// Every lock of an open vault, but for the one in `deleteVault` (the engine
/// checks the password first). Call on `engineQueue`, then `markVault`. `lock()`
/// itself stops the running import or export and then the sync. Not
/// `cancelTransfer` before it: the import would count as stopped by the user, and
/// `lastInterruptedImport` would not tell of it. The staged files go also when
/// the lock fails. An unsaved voice memo is attached first.
private func lockEngine(_ engine: MemloreEngine) throws {
  VoiceRecorder.shared.finishBeforeLock(engine)
  StagedFiles.shared.cancelImport()
  do {
    try engine.lock()
  } catch {
    MediaIngest.wipeStaging()
    MediaIngest.wipeCapture()
    StagedFiles.shared.wipe()
    throw error
  }
}

/// `DeviceSecurity`'s auto-lock. On `engineQueue` like every other engine
/// call: since 2.5, `lock()` clears the key and then swaps in the placeholder
/// while an unlock installs the connection and then sets the key, so a lock
/// and an unlock on two queues could leave the key set over the placeholder.
private func autoLockVault(done: @escaping @MainActor () -> Void) {
  engineQueue.async {
    do {
      try withEngine { engine in try lockEngine(engine) }
      markVault(unlocked: false)
    } catch {
      NSLog("[MemloreCore] auto-lock failed: \(error)")
    }
    DispatchQueue.main.async {
      MainActor.assumeIsolated { done() }
    }
  }
}

/// Closes the media viewer and the picker after a reveal or the open invisible
/// vault ended, or an entry was locked or made invisible. Call on `engineQueue`
/// right after the engine call: an `openMedia` the engine still allowed then either has
/// its viewer up, which this closes, or finds `dismissalCount` changed and
/// shows nothing. A `mediaPreview` it still allowed sends no picture. A running
/// `MediaIngest` is interrupted.
private func dismissHiddenMedia() {
  DispatchQueue.main.async {
    MainActor.assumeIsolated { DeviceSecurity.dismissAll() }
  }
}

/// Opens the photo picker or the camera and attaches what the user picked to
/// `entryId`. `resolve` gets what was added, or nothing when the picker was
/// cancelled or closed by a lock.
@MainActor
private func attachPicked(
  _ kind: MediaPicker.Kind, to entryId: String, from presenter: UIViewController?,
  _ promise: Promise, resolve: @escaping ([EntryMediaRecord]) -> Void
) {
  do {
    try checkMayPick()
    try MediaPicker.present(kind, from: presenter) { sources in
      guard !sources.isEmpty else {
        resolve([])
        return
      }
      // Registered here, on the main thread: no lock gets in between the
      // picker and the ingest.
      let ingest = MediaIngest(sources)
      onMediaQueue(ingestQueue, promise, onError: { ingest.end() }) { engine in
        resolve(try ingest.run(entryId: entryId, engine: engine).map { EntryMediaRecord($0) })
      }
    }
  } catch {
    promise.reject(toException(error))
  }
}

@MainActor
private func checkMayPick() throws {
  // The lock that would close the picker is over.
  guard DeviceSecurity.vaultUnlocked else { throw MemloreError.Locked }
  // The picker would sit above the privacy shield.
  guard UIApplication.shared.applicationState == .active else {
    throw MemloreError.MediaUnavailable
  }
}

/// What a second of video takes at most in the entry, in bytes: how long the camera
/// may film follows from the size limit. An estimate, to be corrected on an iPhone.
private let filmedBytesPerSecond: Int64 = 700_000
private let filmedSeconds: ClosedRange<Int64> = 10...300

/// Opens the camera for `captureMedia`. First the dictation gives the microphone back,
/// and the size limit is read on `engineQueue`; main waits for neither. `presenter`
/// is asked for right before the camera comes up. Resolves with nothing when a lock
/// or the end of a reveal came in between, as when it closes the camera.
@MainActor
private func captureMedia(
  to entryId: String, from presenter: @escaping @MainActor () -> UIViewController?,
  _ promise: Promise
) {
  do {
    try checkMayPick()
    // Before a dictation ends for it.
    guard MediaPicker.isCameraAvailable else {
      throw MemloreError.Io(msg: "This device has no camera")
    }
  } catch {
    promise.reject(toException(error))
    return
  }
  let dismissals = DeviceSecurity.dismissalCount
  MicrophoneUse.startCamera { refusal in
    if let refusal {
      MicrophoneUse.endCameraStart()
      promise.reject(toException(refusal))
      return
    }
    engineQueue.async {
      let policy = Result { try EngineHolder.shared.get().mediaIngestPolicy() }
      DispatchQueue.main.async {
        MainActor.assumeIsolated {
          // `attachPicked` has presented the camera by then, or nothing.
          defer { MicrophoneUse.endCameraStart() }
          guard DeviceSecurity.dismissalCount == dismissals else {
            promise.resolve()
            return
          }
          do {
            let limit = try policy.get().maxVideoBytes / filmedBytesPerSecond
            let seconds = min(max(limit, filmedSeconds.lowerBound), filmedSeconds.upperBound)
            attachPicked(
              .camera(maxSeconds: TimeInterval(seconds)), to: entryId, from: presenter(), promise
            ) { added in
              if let item = added.first {
                promise.resolve(item)
              } else {
                promise.resolve()
              }
            }
          } catch {
            promise.reject(toException(error))
          }
        }
      }
    }
  }
}

// MARK: - Import, export and recovery sheet

/// A picked file or folder, until its import has run or JS discards it.
private struct StagedImport {
  let source: ImportSourceFfi
  let picked: DocumentPicker.Picked

  /// Ends the wait for what is only in iCloud, now or later.
  func cancel() {
    if case .folder(let folder) = picked { folder.cancel() }
  }

  /// Deletes the staged file, or closes the folder's security scope.
  func end() {
    switch picked {
    case .file(let file): TransferStaging.remove(file)
    case .folder(let folder): folder.end()
    }
  }
}

/// What the tokens JS holds stand for, and the running import or export, so that
/// whoever stops it or deletes its files finds it. Process-wide, like the engine.
/// Any thread: behind a lock of its own and not confined to `transferQueue`,
/// which a running transfer holds for minutes while a re-lock has to delete the
/// finished exports.
private final class StagedFiles: @unchecked Sendable {
  static let shared = StagedFiles()

  enum Item {
    case export(URL)
    case sheet(URL)
    case picked(StagedImport)

    func delete() {
      switch self {
      case .export(let file), .sheet(let file): TransferStaging.remove(file)
      case .picked(let picked): picked.end()
      }
    }
  }

  private struct State {
    var items: [String: Item] = [:]
    /// The folder of the running export.
    var exportFolder: URL?
    /// Why the running export must leave no file, whatever the engine answers.
    var exportStop: MemloreError?
    /// The running import. Its token is gone: it cleans up by itself.
    var running: StagedImport?
  }

  private let state = OSAllocatedUnfairLock(uncheckedState: State())

  private init() {}

  func add(_ item: Item) -> String {
    let token = UUID().uuidString
    state.withLockUnchecked { $0.items[token] = item }
    return token
  }

  /// A finished export or a sheet. `NotFound` for any other token.
  func file(_ token: String) throws -> (url: URL, isSheet: Bool) {
    switch state.withLockUnchecked({ $0.items[token] }) {
    case .export(let file): return (file, false)
    case .sheet(let file): return (file, true)
    default: throw MemloreError.NotFound
    }
  }

  /// Any token is fine. A running import is not touched.
  func discard(_ token: String) {
    state.withLockUnchecked { $0.items.removeValue(forKey: token) }?.delete()
  }

  /// Runs `write`, an export into the new folder it is given, and stages its
  /// file. Nothing is left of it after an error.
  func export(
    _ write: (_ folder: URL) throws -> ExportResultFfi
  ) throws -> (token: String, result: ExportResultFfi) {
    let folder = try TransferStaging.create()
    state.withLockUnchecked { state in
      state.exportFolder = folder
      state.exportStop = nil
    }
    let written = Result { try write(folder) }
    let token = UUID().uuidString
    // In one step: who drops the exports finds this one running or finished.
    let stop = state.withLockUnchecked { state -> MemloreError? in
      state.exportFolder = nil
      if state.exportStop == nil, case .success(let result) = written {
        state.items[token] = .export(folder.appendingPathComponent(result.fileName))
      }
      return state.exportStop
    }
    do {
      if let stop { throw stop }
      return (token, try written.get())
    } catch {
      TransferStaging.remove(folder)
      throw error
    }
  }

  /// Runs `body` with what `token` stands for, which is used up by it. `Io` for an
  /// unknown token: `NotFound` is the journal's.
  func runImport<T>(_ token: String, _ body: (StagedImport) throws -> T) throws -> T {
    let picked = state.withLockUnchecked { state -> StagedImport? in
      guard case .picked(let picked)? = state.items[token] else { return nil }
      state.items[token] = nil
      state.running = picked
      return picked
    }
    guard let picked else { throw MemloreError.Io(msg: "The picked file is not there any more") }
    defer {
      state.withLockUnchecked { $0.running = nil }
      picked.end()
    }
    return try body(picked)
  }

  /// Ends the iCloud download of a picked folder, also one that is about to start.
  func cancelImport() {
    let imports = state.withLockUnchecked { state -> [StagedImport] in
      var imports: [StagedImport] = []
      if let running = state.running { imports.append(running) }
      for case .picked(let picked) in state.items.values { imports.append(picked) }
      return imports
    }
    imports.forEach { $0.cancel() }
  }

  /// Deletes every finished export, with `sheets` every recovery sheet too, and
  /// has a running export end with `reason`. Picked imports stay. Returns
  /// whether an export runs.
  func dropExports(sheets: Bool, because reason: MemloreError) -> Bool {
    let (dropped, folder) = state.withLockUnchecked { state -> ([Item], URL?) in
      let tokens = state.items.filter { _, item in
        switch item {
        case .export: return true
        case .sheet: return sheets
        case .picked: return false
        }
      }.keys
      let dropped = tokens.compactMap { state.items.removeValue(forKey: $0) }
      if state.exportFolder != nil, state.exportStop == nil { state.exportStop = reason }
      return (dropped, state.exportFolder)
    }
    dropped.forEach { $0.delete() }
    // What it has written so far: the app can be suspended before it ends.
    if let folder { TransferStaging.remove(folder) }
    return folder != nil
  }

  /// After a lock: forgets every token and deletes every file.
  func wipe() {
    cancelImport()
    let items = state.withLockUnchecked { state -> [Item] in
      let items = Array(state.items.values)
      state.items = [:]
      if state.exportFolder != nil, state.exportStop == nil { state.exportStop = .Locked }
      return items
    }
    items.forEach { $0.delete() }
    TransferStaging.wipe()
  }
}

/// Keeps the screen on while an import or export runs. With `onExpiry` it also
/// asks for time in the background, as `AccountTask` does, and calls `onExpiry` on
/// the main thread when iOS ends that time early. What it stops then still has
/// `expiryGrace` to return and to delete its files: iOS's handler waits for it
/// and ends the task before it returns, as iOS kills an app whose handler
/// returned with the task still open.
private final class TransferActivity: @unchecked Sendable {
  /// How long iOS's handler blocks the main thread at most.
  private static let expiryGrace: TimeInterval = 2
  /// Signalled once `body` has returned.
  private let returned = DispatchSemaphore(value: 0)

  private let onExpiry: (() -> Void)?
  /// Main thread only. `.invalid` before the begin and after the one end.
  private var identifier = UIBackgroundTaskIdentifier.invalid

  private init(_ onExpiry: (() -> Void)?) {
    self.onExpiry = onExpiry
  }

  /// Runs `body` on the calling thread. The begin and the end are queued on
  /// main in this order, and nothing here waits for main.
  static func run<T>(onExpiry: (() -> Void)?, _ body: () throws -> T) rethrows -> T {
    let activity = TransferActivity(onExpiry)
    DispatchQueue.main.async { activity.begin() }
    defer {
      activity.returned.signal()
      DispatchQueue.main.async { activity.end() }
    }
    return try body()
  }

  private func begin() {
    MainActor.assumeIsolated {
      ScreenAwake.hold()
      guard let onExpiry else { return }
      identifier = UIApplication.shared.beginBackgroundTask(withName: "memlore-import") {
        onExpiry()
        // Nothing `body` does waits for main, so it can return meanwhile.
        _ = self.returned.wait(timeout: .now() + Self.expiryGrace)
        self.endBackgroundTask()
      }
    }
  }

  private func end() {
    MainActor.assumeIsolated { ScreenAwake.release() }
    endBackgroundTask()
  }

  /// The import returned, or iOS's handler has waited long enough: whichever is
  /// first.
  private func endBackgroundTask() {
    MainActor.assumeIsolated {
      guard identifier != .invalid else { return }
      UIApplication.shared.endBackgroundTask(identifier)
      identifier = .invalid
    }
  }
}

/// Stops the running import or export, if any. Returns at once: the engine's
/// cancel can wait for a running lock. Any thread.
private func cancelTransferVault() {
  StagedFiles.shared.cancelImport()
  engineQueue.async {
    (try? EngineHolder.shared.get())?.cancelTransfer()
  }
}

/// Deletes the finished exports and ends a running one: a file can hold what a
/// reveal or the open invisible vault showed. Call on `engineQueue`, after the
/// engine call that hid it. The engine's cancel would stop an import as well, so
/// it is only for an export.
private func dropExports(
  _ engine: MemloreEngine, sheets: Bool = false, because reason: MemloreError = .Locked
) {
  if StagedFiles.shared.dropExports(sheets: sheets, because: reason) {
    engine.cancelTransfer()
  }
}

/// `DeviceSecurity`'s end of every export and recovery sheet when the app goes to
/// the background, queued before the sync cancel and the lock.
private func endExportsVault() {
  engineQueue.async {
    guard let engine = try? EngineHolder.shared.get() else { return }
    dropExports(engine, sheets: true, because: .TransferCancelled)
  }
}

private func exportVault(
  password: String, fetchMissing: Bool, observer: TransferObserver
) throws -> ExportResultRecord {
  try withTransferEngine { engine in
    try TransferActivity.run(onExpiry: nil) {
      let (token, result) = try StagedFiles.shared.export { folder in
        try engine.exportVault(
          destDir: folder.path, password: password, fetchMissing: fetchMissing, observer: observer)
      }
      return ExportResultRecord(result, token: token)
    }
  }
}

private func importArchive(
  _ token: String, journalId: String?, observer: TransferObserver
) throws -> ImportResultRecord {
  try withTransferEngine { engine in
    // Around `runImport`, which deletes the staged archive at its end.
    try TransferActivity.run(onExpiry: cancelTransferVault) {
      try StagedFiles.shared.runImport(token) { item in
        let path: String
        switch item.picked {
        case .file(let file):
          path = file.path
        case .folder(let folder):
          try folder.prepare(for: item.source)
          path = folder.url.path
        }
        return ImportResultRecord(
          try engine.importArchive(
            path: path, source: item.source, journalId: journalId, observer: observer))
      }
    }
  }
}

/// Stages the sheet that `render` writes into the folder it is given and names.
/// Call on `engineQueue`: no lock or wipe gets in between.
private func makeSheet(
  _ render: (_ engine: MemloreEngine, _ folder: String) throws -> String
) throws -> StagedTokenRecord {
  try withEngine { engine in
    let folder = try TransferStaging.create()
    do {
      let name = try render(engine, folder.path)
      let sheet = folder.appendingPathComponent(name)
      return StagedTokenRecord(StagedFiles.shared.add(.sheet(sheet)))
    } catch {
      TransferStaging.remove(folder)
      throw error
    }
  }
}

/// `ImportSource` in `index.ts`, and what the user picks for it.
private func importSource(_ name: String) throws -> (ImportSourceFfi, DocumentPicker.Kind) {
  switch name {
  case "memlore": return (.memloreZip, .archive)
  case "dayOne": return (.dayOneZip, .archive)
  case "journey": return (.journeyZip, .archive)
  case "appleJournal": return (.appleJournalFolder, .folder)
  case "markdown": return (.markdownFolder, .folder)
  case "plainText": return (.plainTextFolder, .folder)
  default: throw MemloreError.Format(msg: "unknown import source")
  }
}

private func pickerClosed() -> Exception {
  Exception(
    name: "MemloreCancelled", description: "The file picker was closed", code: "ERR_CANCELLED")
}

@MainActor
private func pickImport(
  _ sourceName: String, from presenter: UIViewController?, _ promise: Promise
) {
  do {
    // The lock that would close the picker is over.
    guard DeviceSecurity.vaultUnlocked else { throw MemloreError.Locked }
    let (source, kind) = try importSource(sourceName)
    DocumentPicker.present(kind, from: presenter) { result in
      do {
        guard let picked = try result.get() else {
          promise.reject(pickerClosed())
          return
        }
        let token = StagedFiles.shared.add(.picked(StagedImport(source: source, picked: picked)))
        promise.resolve(StagedTokenRecord(token))
      } catch {
        promise.reject(toException(error))
      }
    }
  } catch {
    promise.reject(toException(error))
  }
}

/// Needs neither the engine nor a vault, and works while locked. The picked copy
/// is deleted once it is read.
@MainActor
private func pickRecoverySheet(from presenter: UIViewController?, _ promise: Promise) {
  DocumentPicker.present(.recoverySheet, from: presenter) { result in
    do {
      guard case .file(let file)? = try result.get() else {
        promise.reject(pickerClosed())
        return
      }
      // Not on `transferQueue`: a running transfer would hold it up.
      DispatchQueue.global(qos: .userInitiated).async {
        defer { TransferStaging.remove(file) }
        do {
          let sheet = try TransferStaging.readableSheet(file)
          promise.resolve(try decodeRecoverySheet(path: sheet.path))
        } catch {
          promise.reject(toException(error))
        }
      }
    } catch {
      promise.reject(toException(error))
    }
  }
}

/// The export or sheet to show now. Main thread only: a lock that has begun gets
/// `Locked`, one that comes later closes what is shown.
@MainActor
private func stagedFile(_ token: String) throws -> (url: URL, isSheet: Bool) {
  guard DeviceSecurity.vaultUnlocked else { throw MemloreError.Locked }
  return try StagedFiles.shared.file(token)
}

/// `DeviceSecurity`'s background re-lock of the second lock and the invisible
/// vault, after the flush wait. On `engineQueue`, so it runs after the saves
/// queued before it. Both calls are infallible no-ops while the vault is
/// locked. An unsaved voice memo is attached first, while its entry still shows.
private func endLockSession(done: @escaping @MainActor () -> Void) {
  engineQueue.async {
    do {
      try withEngine { engine in
        VoiceRecorder.shared.finishBeforeLock(engine)
        engine.lockSecondLock()
        engine.closeInvisibleVault()
      }
      dismissHiddenMedia()
    } catch {
      NSLog("[MemloreCore] could not end the lock session: \(error)")
    }
    DispatchQueue.main.async {
      MainActor.assumeIsolated { done() }
    }
  }
}

/// `SyncDriver`'s tick, from its timer queue (never the main thread). Waits
/// for `engineQueue`, so a late tick is coalesced by the timer instead of
/// piling up behind a busy queue. `Locked` (a lock raced the timer) is not an
/// error.
private func syncTickVault() {
  engineQueue.sync {
    do {
      _ = try EngineHolder.shared.get().syncTick()
    } catch MemloreError.Locked {
      // A lock raced the timer, or the engine locked itself (an account call
      // that ended after its caller gave up).
      markEngineLocked()
    } catch {
      NSLog("[MemloreCore] sync tick failed: \(error)")
    }
  }
}

/// `DeviceSecurity`'s kick when the app becomes active while unlocked.
private func syncKickVault() {
  engineQueue.async {
    (try? EngineHolder.shared.get())?.syncKick()
  }
}

/// `DeviceSecurity`'s background cancel of a running sync, queued after the
/// saves and before the lock-session re-lock (ADR §12 order).
private func syncCancelVault() {
  engineQueue.async {
    (try? EngineHolder.shared.get())?.syncCancel()
  }
}

/// `BiometricStatus` in `index.ts`.
struct BiometricStatusRecord: Record {
  @Field var available: Bool = false
  /// `faceID` | `touchID` | `none`; the hardware's kind, even when
  /// `available` is false (not enrolled, locked out).
  @Field var kind: String = "none"

  init() {}

  init(available: Bool, kind: String) {
    self.available = available
    self.kind = kind
  }
}

private func biometricStatus() -> BiometricStatusRecord {
  let context = LAContext()
  // `biometryType` is only set once `canEvaluatePolicy` has run.
  let available = context.canEvaluatePolicy(
    .deviceOwnerAuthenticationWithBiometrics, error: nil)
  let kind: String
  switch context.biometryType {
  case .faceID: kind = "faceID"
  case .touchID: kind = "touchID"
  default: kind = "none"
  }
  return BiometricStatusRecord(available: available, kind: kind)
}

/// `EntryRow` in `index.ts`.
struct EntryRowRecord: Record {
  @Field var id: String = ""
  @Field var title: String? = nil
  @Field var previewText: String? = nil
  /// Unix seconds.
  @Field var entryDate: Double = 0
  @Field var emotion: String? = nil
  @Field var isFavorite: Bool = false
  @Field var journalId: String = ""
  @Field var isLocked: Bool = false
  @Field var isInvisible: Bool = false

  init() {}

  init(_ row: EntryRowFfi) {
    id = row.id
    title = row.title
    previewText = row.previewText
    entryDate = Double(row.entryDate)
    emotion = row.emotion
    isFavorite = row.isFavorite
    journalId = row.journalId
    isLocked = row.isLocked
    isInvisible = row.isInvisible
  }
}

/// `EntryPage` in `index.ts`.
struct EntryPageRecord: Record {
  @Field var items: [EntryRowRecord] = []
  @Field var total: Int = 0
  @Field var hasMore: Bool = false

  init() {}

  init(_ page: EntryPageFfi) {
    items = page.items.map { EntryRowRecord($0) }
    total = Int(clamping: page.total)
    hasMore = page.hasMore
  }
}

/// `Tag` in `index.ts`.
struct TagRecord: Record {
  @Field var id: String = ""
  @Field var name: String = ""
  @Field var color: String? = nil

  init() {}

  init(_ tag: TagFfi) {
    id = tag.id
    name = tag.name
    color = tag.color
  }
}

/// `EntryDetail` in `index.ts`.
struct EntryDetailRecord: Record {
  @Field var id: String = ""
  @Field var title: String? = nil
  @Field var previewText: String? = nil
  /// Unix seconds.
  @Field var entryDate: Double = 0
  @Field var emotion: String? = nil
  @Field var isFavorite: Bool = false
  @Field var journalId: String = ""
  @Field var isLocked: Bool = false
  @Field var isInvisible: Bool = false
  @Field var contentText: String? = nil
  @Field var tags: [TagRecord] = []
  @Field var inlineMedia: [InlineMediaRecord] = []

  init() {}

  init(_ entry: EntryDetailFfi) {
    id = entry.id
    title = entry.title
    previewText = entry.previewText
    entryDate = Double(entry.entryDate)
    emotion = entry.emotion
    isFavorite = entry.isFavorite
    journalId = entry.journalId
    isLocked = entry.isLocked
    isInvisible = entry.isInvisible
    contentText = entry.contentText
    tags = entry.tags.map { TagRecord($0) }
    inlineMedia = entry.inlineMedia.map { InlineMediaRecord($0) }
  }
}

/// `Journal` in `index.ts`.
struct JournalRecord: Record {
  @Field var id: String = ""
  @Field var name: String = ""
  @Field var color: String? = nil
  @Field var isLocked: Bool = false
  @Field var isInvisible: Bool = false

  init() {}

  init(_ journal: JournalFfi) {
    id = journal.id
    name = journal.name
    color = journal.color
    isLocked = journal.isLocked
    isInvisible = journal.isInvisible
  }
}

/// `TrashRow` in `index.ts`.
struct TrashRowRecord: Record {
  @Field var id: String = ""
  @Field var title: String? = nil
  @Field var previewText: String? = nil
  /// Unix seconds.
  @Field var trashedAt: Double = 0
  @Field var isLocked: Bool = false
  @Field var isInvisible: Bool = false

  init() {}

  init(_ row: TrashRowFfi) {
    id = row.id
    title = row.title
    previewText = row.previewText
    trashedAt = Double(row.trashedAt)
    isLocked = row.isLocked
    isInvisible = row.isInvisible
  }
}

/// `SearchFilters` in `index.ts` (JS to native only).
struct SearchFiltersRecord: Record {
  /// Unix seconds, inclusive; applied only together with `toExclusive`.
  @Field var from: Double? = nil
  /// Unix seconds, exclusive; applied only together with `from`.
  @Field var toExclusive: Double? = nil
  @Field var journalIds: [String] = []
  @Field var tagIds: [String] = []
  @Field var emotions: [String] = []

  init() {}
}

/// A JS date bound as whole Unix seconds (a fraction is dropped), like
/// `setEntryDate`; a non-finite or out-of-range value is ERR_FORMAT.
private func searchBound(_ value: Double?) throws -> Int64? {
  guard let value else { return nil }
  guard value.isFinite, let seconds = Int64(exactly: value.rounded(.towardZero)) else {
    throw Exception(
      name: "MemloreFormat", description: "search date out of range", code: "ERR_FORMAT")
  }
  return seconds
}

/// `SearchResult` in `index.ts`.
struct SearchResultRecord: Record {
  @Field var id: String = ""
  @Field var journalId: String = ""
  @Field var title: String? = nil
  @Field var previewText: String? = nil
  /// Unix seconds.
  @Field var entryDate: Double = 0

  init() {}

  init(_ result: SearchResultFfi) {
    id = result.id
    journalId = result.journalId
    title = result.title
    previewText = result.previewText
    entryDate = Double(result.entryDate)
  }
}

/// `Version` in `index.ts`.
struct VersionRecord: Record {
  @Field var id: String = ""
  /// Unix seconds.
  @Field var createdAt: Double = 0
  @Field var previewText: String = ""

  init() {}

  init(_ version: VersionFfi) {
    id = version.id
    createdAt = Double(version.createdAt)
    previewText = version.previewText
  }
}

/// `Template` in `index.ts`.
struct TemplateRecord: Record {
  @Field var id: String = ""
  @Field var name: String = ""
  @Field var description: String? = nil
  @Field var contentHtml: String? = nil
  @Field var isPredefined: Bool = false
  @Field var sortOrder: Int = 0

  init() {}

  init(_ template: TemplateFfi) {
    id = template.id
    name = template.name
    description = template.description
    contentHtml = template.contentHtml
    isPredefined = template.isPredefined
    sortOrder = Int(clamping: template.sortOrder)
  }
}

/// `LockState` in `index.ts`.
struct LockStateRecord: Record {
  @Field var enabled: Bool = false
  @Field var revealed: Bool = false
  @Field var showExistence: Bool = false
  @Field var autoLockMinutes: Int = 5
  @Field var invisibleAutoLockMinutes: Int = 5
  @Field var vaultOpen: Bool = false

  init() {}

  init(_ state: LockStateFfi) {
    enabled = state.enabled
    revealed = state.revealed
    showExistence = state.showExistence
    autoLockMinutes = Int(state.autoLockMinutes)
    invisibleAutoLockMinutes = Int(state.invisibleAutoLockMinutes)
    vaultOpen = state.vaultOpen
  }
}

/// A JS re-lock interval as the engine's `u32`; the engine checks the
/// allowed values, this only rejects what does not fit.
private func relockMinutes(_ minutes: Int) throws -> UInt32 {
  guard let value = UInt32(exactly: minutes) else {
    throw Exception(
      name: "MemloreFormat", description: "re-lock minutes out of range", code: "ERR_FORMAT")
  }
  return value
}

/// `DriveConnectStart` in `index.ts`.
struct DriveConnectStartRecord: Record {
  @Field var sessionId: String = ""
  @Field var authUrl: String = ""
  @Field var redirectUri: String = ""

  init() {}

  init(_ start: DriveConnectStartFfi) {
    sessionId = start.sessionId
    authUrl = start.authUrl
    redirectUri = start.redirectUri
  }
}

/// `ConnectOutcome` in `index.ts`.
struct ConnectOutcomeRecord: Record {
  @Field var kind: String = "connected"
  @Field var sessionId: String? = nil

  init() {}

  init(_ outcome: ConnectOutcomeFfi) {
    switch outcome {
    case .connected:
      kind = "connected"
    case .needsOnboarding(let id):
      kind = "needs_onboarding"
      sessionId = id
    case .noCloudVault:
      kind = "no_cloud_vault"
    case .joinWithPhrase:
      kind = "join_with_phrase"
    }
  }
}

/// `DriveStatus` in `index.ts`.
struct DriveStatusRecord: Record {
  @Field var connected: Bool = false
  @Field var email: String? = nil
  /// Unix milliseconds.
  @Field var lastSyncMs: Double? = nil
  @Field var pendingCount: Int = 0
  @Field var blocked: String? = nil
  /// `gdrive`, `icloud` or `local` while connected.
  @Field var provider: String? = nil
  /// Last path component of a folder provider's root.
  @Field var folderName: String? = nil

  init() {}

  init(_ status: DriveStatusFfi) {
    connected = status.connected
    email = status.email
    lastSyncMs = status.lastSyncMs.map { Double($0) }
    pendingCount = Int(clamping: status.pendingCount)
    blocked = status.blocked
    provider = status.provider
    folderName = status.folderName
  }
}

/// `SyncBlocked` in `index.ts`.
struct SyncBlockedRecord: Record {
  @Field var kind: String = "fenced"
  @Field var reason: String? = nil
  @Field var isRevoke: Bool? = nil

  init() {}

  init(_ blocked: SyncBlockedFfi) {
    switch blocked {
    case .needsRePair(let why):
      kind = "needs_re_pair"
      reason = why
    case .fenced:
      kind = "fenced"
    case .needsReconnect:
      kind = "needs_reconnect"
    case .needsFolder:
      kind = "needs_folder"
    case .rotationPending(let revoke):
      kind = "rotation_pending"
      isRevoke = revoke
    }
  }
}

/// `PendingRotation` in `index.ts`.
struct PendingRotationRecord: Record {
  @Field var isRevoke: Bool = false

  init() {}

  init(_ rotation: PendingRotationFfi) {
    isRevoke = rotation.isRevoke
  }
}

/// `Device` in `index.ts`.
struct DeviceRecord: Record {
  @Field var id: String = ""
  @Field var name: String = ""
  /// Unix milliseconds.
  @Field var createdAtMs: Double = 0
  /// Unix milliseconds.
  @Field var lastSeenMs: Double = 0
  @Field var isCurrent: Bool = false
  @Field var isRevoked: Bool = false

  init() {}

  init(_ device: DeviceFfi) {
    id = device.id
    name = device.name
    createdAtMs = Double(device.createdAtMs)
    lastSeenMs = Double(device.lastSeenMs)
    isCurrent = device.isCurrent
    isRevoked = device.isRevoked
  }
}

/// `SyncStatus` in `index.ts`, for `syncStatus` and the `onSyncStatus` event.
struct SyncStatusRecord: Record {
  @Field var phase: String = "idle"
  @Field var running: Bool = false
  @Field var blocked: SyncBlockedRecord? = nil
  @Field var error: String? = nil
  /// Unix milliseconds.
  @Field var lastSyncMs: Double? = nil
  @Field var pendingCount: Int = 0

  init() {}

  init(_ status: SyncStatusFfi) {
    switch status.phase {
    case .idle: phase = "idle"
    case .syncing: phase = "syncing"
    case .synced: phase = "synced"
    case .error: phase = "error"
    }
    running = status.running
    blocked = status.blocked.map { SyncBlockedRecord($0) }
    error = status.error
    lastSyncMs = status.lastSyncMs.map { Double($0) }
    pendingCount = Int(clamping: status.pendingCount)
  }
}

/// `ExportPreview` in `index.ts`.
struct ExportPreviewRecord: Record {
  @Field var entries: Int = 0
  @Field var attachments: Int = 0
  @Field var bytes: Double = 0
  @Field var missing: Int = 0
  @Field var canFetchMissing: Bool = false
  @Field var lockedLeftOut: Int? = nil
  @Field var openVaultIncluded: Bool = false

  init() {}

  init(_ preview: ExportPreviewFfi) {
    entries = Int(clamping: preview.entries)
    attachments = Int(clamping: preview.attachments)
    bytes = Double(preview.bytes)
    missing = Int(clamping: preview.missing)
    canFetchMissing = preview.canFetchMissing
    lockedLeftOut = preview.lockedLeftOut.map { Int(clamping: $0) }
    openVaultIncluded = preview.openVaultIncluded
  }
}

/// `ExportResult` in `index.ts`.
struct ExportResultRecord: Record {
  @Field var token: String = ""
  @Field var bytes: Double = 0
  @Field var entries: Int = 0
  @Field var attachments: Int = 0
  @Field var missing: Int = 0

  init() {}

  init(_ result: ExportResultFfi, token: String) {
    self.token = token
    bytes = Double(result.bytes)
    entries = Int(clamping: result.entries)
    attachments = Int(clamping: result.attachments)
    missing = Int(clamping: result.missing)
  }
}

/// `ImportResult` in `index.ts`.
struct ImportResultRecord: Record {
  @Field var imported: Int = 0
  @Field var skipped: Int = 0
  @Field var problems: Int = 0
  @Field var cancelled: Bool = false

  init() {}

  init(_ result: ImportResultFfi) {
    imported = Int(clamping: result.imported)
    skipped = Int(clamping: result.skipped)
    problems = Int(clamping: result.problems)
    cancelled = result.cancelled
  }
}

/// `PickedImport` in `index.ts`, and what the two calls that make a recovery
/// sheet resolve with.
struct StagedTokenRecord: Record {
  @Field var token: String = ""

  init() {}

  init(_ token: String) {
    self.token = token
  }
}

/// `VoiceMemoEvent` in `index.ts`, for `voiceMemoStatus` and the `onVoiceMemo` event.
struct VoiceMemoRecord: Record {
  @Field var phase: String = "idle"
  @Field var seconds: Double = 0
  @Field var level: Double = 0
  @Field var position: Double? = nil
  @Field var reason: String? = nil

  init() {}

  init(_ status: VoiceMemoStatus) {
    phase = status.phase.rawValue
    seconds = status.seconds
    level = status.level
    position = status.position
    reason = status.reason?.rawValue
  }
}

/// Settles the promise of a voice memo call.
private func settle(_ promise: Promise) -> VoiceRecorder.Done {
  { error in
    if let error {
      promise.reject(toException(error))
    } else {
      promise.resolve()
    }
  }
}

/// `DictationEvent` in `index.ts`, for the `onDictation` event. Never log one.
struct DictationRecord: Record {
  @Field var session: Int = 0
  @Field var kind: String = ""
  @Field var text: String = ""
  @Field var reason: String? = nil

  init() {}

  init(_ event: DictationEvent) {
    session = event.session
    kind = event.kind.rawValue
    text = event.text
    reason = event.reason?.rawValue
  }
}

/// A language of JS. ERR_SPEECH_UNAVAILABLE for one that the phone does not have.
private func dictationLanguage(_ code: String) throws -> DictationLanguage {
  guard let language = DictationLanguage(rawValue: code) else {
    throw DictationError.speechUnavailable
  }
  return language
}

/// Who has the microphone: the voice memo, the dictation or the camera, which films
/// with sound. Process-wide, like all three.
@MainActor
private enum MicrophoneUse {
  /// Memo starts that are not settled: the recorder still counts as idle while it
  /// asks the engine for the entry.
  private static var memoStarts = 0
  /// How often JS asked to stop or discard the memo: a start that still waits for
  /// the dictation's microphone then is over.
  private static var memoEnds = 0
  /// Cameras that are about to open: `MediaPicker` does not know of them yet.
  private static var cameraStarts = 0

  private static var isCameraUp: Bool { cameraStarts > 0 || MediaPicker.isCameraOpen }

  /// Ends the dictation first. The recorder starts only once the dictation has closed
  /// its audio session: that would end the recorder's own. Refused while the camera
  /// is up.
  static func startMemo(entryId: String, _ done: @escaping VoiceRecorder.Done) {
    guard !isCameraUp else {
      done(VoiceError.micUnavailable)
      return
    }
    memoStarts += 1
    let ends = memoEnds
    let settled: VoiceRecorder.Done = { error in
      DispatchQueue.main.async { MainActor.assumeIsolated { memoStarts -= 1 } }
      done(error)
    }
    Dictation.shared.giveUpMicrophone {
      guard memoEnds == ends else {
        settled(MemloreError.MediaUnavailable)
        return
      }
      VoiceRecorder.shared.start(
        entryId: entryId,
        onEngine: { work in
          engineQueue.async { work(Result { try EngineHolder.shared.get() }) }
        },
        settled)
    }
  }

  /// Call before every stop or discard of the memo.
  static func endMemoStarts() {
    memoEnds += 1
  }

  /// Ends the dictation first. `then` comes once that has closed its audio session,
  /// with an error while there is a memo. Call `endCameraStart` once after it, when
  /// the camera is up or does not open: until then no memo and no dictation starts.
  static func startCamera(_ then: @escaping @MainActor (_ refusal: Error?) -> Void) {
    cameraStarts += 1
    Dictation.shared.giveUpMicrophone {
      Task { then(await hasNoMemo() ? nil : VoiceError.micUnavailable) }
    }
  }

  static func endCameraStart() {
    cameraStarts -= 1
  }

  /// For a dictation. A memo or a camera that starts after the answer ends the
  /// dictation.
  static func isFree() async -> Bool {
    await hasNoMemo() && !isCameraUp
  }

  private static func hasNoMemo() async -> Bool {
    let status = await withCheckedContinuation { continuation in
      VoiceRecorder.shared.status { continuation.resume(returning: $0) }
    }
    return memoStarts == 0 && status.phase == .idle
  }
}

/// What `shareStaged` resolves with.
struct ShareResultRecord: Record {
  @Field var completed: Bool = false

  init() {}

  init(completed: Bool) {
    self.completed = completed
  }
}

/// The observer of one import or export: forwards its progress to JS. Rust calls
/// it on the transfer's thread; like `SyncEventForwarder` it only hops to main.
private final class TransferEventForwarder: TransferObserver, @unchecked Sendable {
  /// Set once in `init`, read on main only.
  private weak var module: MemloreCoreModule?

  init(module: MemloreCoreModule) {
    self.module = module
  }

  func onProgress(phase: String, done: UInt64, total: UInt64) {
    let body: [String: Any?] = [
      "phase": phase, "done": Int(clamping: done), "total": Int(clamping: total),
    ]
    DispatchQueue.main.async { self.module?.sendEvent("onTransferProgress", body) }
  }
}

/// The engine's `SyncObserver`: forwards sync events to JS. Rust calls it
/// from a sync task's thread, never from `engineQueue`, and it must never
/// call back into the engine (a `lock()` can hold the engine for up to 2 s).
/// It only hops to main and sends. One per module instance: a JS reload
/// registers the new module's forwarder, which replaces this one in Rust.
private final class SyncEventForwarder: SyncObserver, @unchecked Sendable {
  /// Set once in `init`, read on main only.
  private weak var module: MemloreCoreModule?

  init(module: MemloreCoreModule) {
    self.module = module
  }

  func onProgress(step: String, done: UInt64, total: UInt64) {
    let body: [String: Any?] = [
      "step": step, "done": Int(clamping: done), "total": Int(clamping: total),
    ]
    DispatchQueue.main.async { self.module?.sendEvent("onSyncProgress", body) }
  }

  func onStatus(status: SyncStatusFfi) {
    let record = SyncStatusRecord(status)
    DispatchQueue.main.async {
      guard let module = self.module else { return }
      module.sendEvent("onSyncStatus", record.toDictionary(appContext: module.appContext))
    }
  }

  func onEntriesChanged() {
    DispatchQueue.main.async { self.module?.sendEvent("onEntriesChanged", [:]) }
  }
}

/// After a failed `deleteVault`: a wrong password changed nothing, but a
/// failure past the password check (the vault could not be closed) has
/// already cleared the keys. Asks the engine rather than guessing, so the
/// auto-lock flag never reads "locked" while the vault is open. Call on
/// `engineQueue`.
private func markVaultIfLocked(_ engine: MemloreEngine) {
  do {
    _ = try engine.autoLockSeconds()
  } catch MemloreError.Locked {
    markVault(unlocked: false)
  } catch {
    // Unknown: keep the flag. A stale "unlocked" only costs a flush request
    // and a lock call that changes nothing.
  }
}

public class MemloreCoreModule: Module {
  /// Main thread only.
  private var deviceSecurity: DeviceSecurity?

  public func definition() -> ModuleDefinition {
    Name("MemloreCore")

    Events(
      "onAutoLock", "onScreenCaptureChange", "onFlushRequest", "onLockSessionEnded",
      "onSyncProgress", "onSyncStatus", "onEntriesChanged", "onTransferProgress",
      "onVoiceMemo", "onDictation")

    // Both hop to main in order, so a reload's destroy never runs before its
    // create. Destroy holds the module until the observers are gone.
    OnCreate {
      // The engine outlives a JS reload; its observer is replaced by the new
      // module's, so events never go to a destroyed module. Not removed on
      // destroy: that could run after the next module's registration.
      let forwarder = SyncEventForwarder(module: self)
      engineQueue.async {
        do {
          try withEngine { engine in
            engine.setSyncObserver(observer: forwarder)
            // Process-wide, like the engine: Rust calls it before every use
            // of the iCloud folder.
            engine.setFolderAccess(access: ICloudFolder.shared)
          }
        } catch {
          NSLog("[MemloreCore] could not register the sync observer: \(error)")
        }
      }
      DispatchQueue.main.async {
        MainActor.assumeIsolated {
          let security = DeviceSecurity(
            sendEvent: { [weak module = self] name, body in module?.sendEvent(name, body) },
            lockVault: autoLockVault,
            endLockSession: endLockSession,
            kickSync: syncKickVault,
            cancelSync: syncCancelVault,
            endExports: endExportsVault)
          security.start()
          self.deviceSecurity = security
          // Process-wide too: the newest module hears the recorder.
          VoiceRecorder.shared.listener = { [weak module = self] status in
            guard let module else { return }
            module.sendEvent(
              "onVoiceMemo", VoiceMemoRecord(status).toDictionary(appContext: module.appContext))
          }
          Dictation.shared.listener = { [weak module = self] event in
            guard let module else { return }
            module.sendEvent(
              "onDictation", DictationRecord(event).toDictionary(appContext: module.appContext))
          }
          // Process-wide; a reload sees no didBecomeActive or unlock, so it
          // is seeded from the live state.
          SyncDriver.shared.configure(
            tick: syncTickVault,
            active: UIApplication.shared.applicationState == .active,
            unlocked: DeviceSecurity.vaultUnlocked)
        }
      }
    }

    OnDestroy {
      DispatchQueue.main.async {
        MainActor.assumeIsolated {
          // Nobody is left to hear it.
          Dictation.shared.cancel()
          self.deviceSecurity?.stop()
          self.deviceSecurity = nil
        }
      }
    }

    // A background closes the camera, and iOS can finish its movie after the wipe. On
    // main, where a take is moved away before its camera counts as closed.
    OnAppBecomesActive {
      DispatchQueue.main.async {
        MainActor.assumeIsolated {
          if !MediaPicker.isCameraOpen { MediaIngest.wipeCameraLeftovers() }
        }
      }
    }

    AsyncFunction("releasePrivacyShield") {
      MainActor.assumeIsolated { self.deviceSecurity?.releasePrivacyShield() }
    }.runOnQueue(.main)

    // Save before lock: JS's answer to `onFlushRequest`.
    AsyncFunction("flushDone") { (id: Int) in
      MainActor.assumeIsolated { self.deviceSecurity?.flushDone(id) }
    }.runOnQueue(.main)

    AsyncFunction("isScreenCaptured") { () -> Bool in
      MainActor.assumeIsolated { DeviceSecurity.isScreenCaptured() }
    }.runOnQueue(.main)

    AsyncFunction("startupMode") { () throws -> String in
      try withEngine { engine in
        switch engine.startupMode() {
        case .firstLaunch: return "first_launch"
        case .passwordLocked: return "password_locked"
        case .bootFileCorrupt: return "boot_file_corrupt"
        }
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("createVault") { (password: String) throws -> String in
      try withEngine { engine in
        try waitForAccountCalls()
        try EngineHolder.shared.protectVault()
        let phrase = try engine.createVault(password: password)
        refreshAutoLockCache(engine)
        markVault(unlocked: true)
        return phrase
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("unlock") { (password: String) throws in
      try withEngine { engine in
        try waitForAccountCalls()
        try engine.unlock(password: password)
        refreshAutoLockCache(engine)
        markVault(unlocked: true)
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("lock") { () throws in
      try withEngine { engine in try lockEngine(engine) }
      markVault(unlocked: false)
    }.runOnQueue(engineQueue)

    // Not on `engineQueue`: `unlockWithBiometric` holds it for the whole
    // Face ID prompt.
    AsyncFunction("biometricStatus") { () -> BiometricStatusRecord in
      biometricStatus()
    }

    AsyncFunction("isBiometricUnlockEnabled") { () throws -> Bool in
      try withEngine { engine in engine.isBiometricUnlockEnabled() }
    }.runOnQueue(engineQueue)

    // One Face ID check first, so the user confirms before the engine stores
    // a Keychain item (storing it shows no prompt). Touch ID shows the
    // reason; Face ID shows the Info.plist purpose string.
    AsyncFunction("enableBiometric") { (promise: Promise) in
      let context = LAContext()
      // No "Enter Password" button: this prompt has no fallback.
      context.localizedFallbackTitle = ""
      // The purpose string, localised (vi.lproj/InfoPlist.strings); the
      // default is app.config.ts's English text.
      let reason = Bundle.main.localizedString(
        forKey: "NSFaceIDUsageDescription",
        value:
          "Memlore uses Face ID to unlock your journal. You can always use your password instead.",
        table: "InfoPlist")
      context.evaluatePolicy(
        .deviceOwnerAuthenticationWithBiometrics,
        localizedReason: reason
      ) { success, error in
        // Keeps the context alive until the prompt has answered.
        withExtendedLifetime(context) {}
        guard success else {
          promise.reject(toBiometricException(error))
          return
        }
        engineQueue.async {
          do {
            try withEngine { engine in try engine.enableBiometric() }
            promise.resolve()
          } catch let exception as Exception {
            // Already coded by `withEngine`; `toException` would remap it
            // to ERR_IO.
            promise.reject(exception)
          } catch {
            promise.reject(toException(error))
          }
        }
      }
    }.runOnQueue(.main)

    AsyncFunction("disableBiometric") { () throws in
      try withEngine { engine in try engine.disableBiometric() }
    }.runOnQueue(engineQueue)

    AsyncFunction("unlockWithBiometric") { () throws in
      try withEngine { engine in
        try waitForAccountCalls()
        try engine.unlockWithBiometric()
        refreshAutoLockCache(engine)
        markVault(unlocked: true)
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("autoLockSeconds") { () throws -> Int in
      try withEngine { engine in try Int(engine.autoLockSeconds()) }
    }.runOnQueue(engineQueue)

    AsyncFunction("setAutoLockSeconds") { (seconds: Int) throws in
      guard let value = UInt32(exactly: seconds) else {
        throw Exception(
          name: "MemloreFormat", description: "auto-lock seconds out of range",
          code: "ERR_FORMAT")
      }
      try withEngine { engine in try engine.setAutoLockSeconds(seconds: value) }
      cacheAutoLockSeconds(value)
    }.runOnQueue(engineQueue)

    AsyncFunction("entryCount") { () throws -> Int in
      try withEngine { engine in try Int(engine.entryCount()) }
    }.runOnQueue(engineQueue)

    AsyncFunction("listEntries") { (journalId: String?, page: Int) throws -> EntryPageRecord in
      try withEngine { engine in
        try EntryPageRecord(
          engine.listEntries(journalId: journalId, page: UInt32(clamping: max(0, page))))
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("getEntry") { (id: String) throws -> EntryDetailRecord in
      try withEngine { engine in try EntryDetailRecord(engine.getEntry(id: id)) }
    }.runOnQueue(engineQueue)

    AsyncFunction("createEntry") { (title: String, journalId: String?) throws -> String in
      try withEngine { engine in try engine.createEntry(title: title, journalId: journalId) }
    }.runOnQueue(engineQueue)

    AsyncFunction("setEntryTitle") { (id: String, title: String) throws in
      try withEngine { engine in try engine.setEntryTitle(id: id, title: title) }
    }.runOnQueue(engineQueue)

    AsyncFunction("setEntryEmotion") { (id: String, emotion: String?) throws in
      try withEngine { engine in try engine.setEntryEmotion(id: id, emotion: emotion) }
    }.runOnQueue(engineQueue)

    AsyncFunction("toggleEntryFavorite") { (id: String) throws -> Bool in
      try withEngine { engine in try engine.toggleEntryFavorite(id: id) }
    }.runOnQueue(engineQueue)

    AsyncFunction("setEntryDate") { (id: String, entryDate: Double) throws in
      guard entryDate.isFinite, let seconds = Int64(exactly: entryDate.rounded(.towardZero)) else {
        throw Exception(
          name: "MemloreFormat", description: "entry date out of range", code: "ERR_FORMAT")
      }
      try withEngine { engine in try engine.setEntryDate(id: id, entryDate: seconds) }
    }.runOnQueue(engineQueue)

    AsyncFunction("moveEntry") { (id: String, journalId: String) throws in
      try withEngine { engine in try engine.moveEntry(id: id, journalId: journalId) }
    }.runOnQueue(engineQueue)

    AsyncFunction("trashEntry") { (id: String) throws in
      try withEngine { engine in try engine.trashEntry(id: id) }
    }.runOnQueue(engineQueue)

    AsyncFunction("listTrash") { () throws -> [TrashRowRecord] in
      try withEngine { engine in try engine.listTrash().map { TrashRowRecord($0) } }
    }.runOnQueue(engineQueue)

    AsyncFunction("restoreEntry") { (id: String) throws in
      try withEngine { engine in try engine.restoreEntry(id: id) }
    }.runOnQueue(engineQueue)

    AsyncFunction("purgeEntry") { (id: String) throws in
      try withEngine { engine in try engine.purgeEntry(id: id) }
    }.runOnQueue(engineQueue)

    AsyncFunction("emptyTrash") { (ids: [String]) throws -> Int in
      try withEngine { engine in try Int(engine.emptyTrash(ids: ids)) }
    }.runOnQueue(engineQueue)

    AsyncFunction("listJournals") { () throws -> [JournalRecord] in
      try withEngine { engine in try engine.listJournals().map { JournalRecord($0) } }
    }.runOnQueue(engineQueue)

    AsyncFunction("createJournal") { (name: String) throws -> JournalRecord in
      try withEngine { engine in try JournalRecord(engine.createJournal(name: name)) }
    }.runOnQueue(engineQueue)

    AsyncFunction("renameJournal") { (id: String, name: String) throws -> JournalRecord in
      try withEngine { engine in try JournalRecord(engine.renameJournal(id: id, name: name)) }
    }.runOnQueue(engineQueue)

    AsyncFunction("setJournalColor") { (id: String, color: String) throws -> JournalRecord in
      try withEngine { engine in try JournalRecord(engine.setJournalColor(id: id, color: color)) }
    }.runOnQueue(engineQueue)

    AsyncFunction("journalEntryCount") { (id: String) throws -> Int in
      try withEngine { engine in try Int(clamping: engine.journalEntryCount(id: id)) }
    }.runOnQueue(engineQueue)

    AsyncFunction("listedEntryCount") { (journalId: String) throws -> Int in
      try withEngine { engine in
        try Int(clamping: engine.listedEntryCount(journalId: journalId))
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("deleteJournal") { (id: String) throws in
      try withEngine { engine in try engine.deleteJournal(id: id) }
    }.runOnQueue(engineQueue)

    AsyncFunction("listTags") { () throws -> [TagRecord] in
      try withEngine { engine in try engine.listTags().map { TagRecord($0) } }
    }.runOnQueue(engineQueue)

    AsyncFunction("createTag") { (name: String) throws -> TagRecord in
      try withEngine { engine in try TagRecord(engine.createTag(name: name)) }
    }.runOnQueue(engineQueue)

    AsyncFunction("renameTag") { (id: String, name: String) throws -> TagRecord in
      try withEngine { engine in try TagRecord(engine.renameTag(id: id, name: name)) }
    }.runOnQueue(engineQueue)

    AsyncFunction("deleteTag") { (id: String) throws in
      try withEngine { engine in try engine.deleteTag(id: id) }
    }.runOnQueue(engineQueue)

    AsyncFunction("addTagToEntry") { (entryId: String, tagId: String) throws in
      try withEngine { engine in try engine.addTagToEntry(entryId: entryId, tagId: tagId) }
    }.runOnQueue(engineQueue)

    AsyncFunction("removeTagFromEntry") { (entryId: String, tagId: String) throws in
      try withEngine { engine in try engine.removeTagFromEntry(entryId: entryId, tagId: tagId) }
    }.runOnQueue(engineQueue)

    // Yjs bytes cross the bridge as base64: the DOM editor decodes them, JS
    // never handles a byte array.
    AsyncFunction("loadEntryYjs") { (id: String) throws -> String in
      try withEngine { engine in try engine.loadEntryYjs(id: id).base64EncodedString() }
    }.runOnQueue(engineQueue)

    AsyncFunction("saveEntryYjs") {
      (id: String, fullStateB64: String, contentText: String, previewText: String) throws in
      guard let fullState = Data(base64Encoded: fullStateB64) else {
        throw Exception(
          name: "MemloreFormat", description: "fullState is not base64", code: "ERR_FORMAT")
      }
      try withEngine { engine in
        try engine.saveEntryYjs(
          id: id, fullState: fullState, contentText: contentText, previewText: previewText)
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("listEntryMedia") { (entryId: String) throws -> [EntryMediaRecord] in
      try withEngine { engine in
        try engine.listEntryMedia(entryId: entryId).map { EntryMediaRecord($0) }
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("entryThumbs") { (entryIds: [String]) throws -> [EntryThumbRecord] in
      try withEngine { engine in
        try engine.entryThumbs(entryIds: entryIds).map { EntryThumbRecord($0) }
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("localThumbnail") { (mediaId: String, promise: Promise) in
      MainActor.assumeIsolated {
        let dismissals = DeviceSecurity.dismissalCount
        onMediaQueue(previewQueue, promise) { engine in
          let thumbnail = try MediaBridge.localThumbnail(mediaId, engine: engine)
          DispatchQueue.main.async {
            MainActor.assumeIsolated {
              // As for `mediaPreview`.
              if DeviceSecurity.dismissalCount != dismissals { thumbnail.removePicture() }
              promise.resolve(thumbnail)
            }
          }
        }
      }
    }.runOnQueue(.main)

    AsyncFunction("mediaPreview") { (mediaId: String, promise: Promise) in
      MainActor.assumeIsolated {
        let dismissals = DeviceSecurity.dismissalCount
        onMediaQueue(previewQueue, promise) { engine in
          let preview = try MediaBridge.preview(mediaId, engine: engine)
          DispatchQueue.main.async {
            MainActor.assumeIsolated {
              // Locked, or the lock session ended, while the picture was made.
              if DeviceSecurity.dismissalCount != dismissals { preview.removePicture() }
              promise.resolve(preview)
            }
          }
        }
      }
    }.runOnQueue(.main)

    // Resolves once the viewer is up.
    AsyncFunction("openMedia") { (mediaId: String, promise: Promise) in
      MainActor.assumeIsolated {
        let dismissals = DeviceSecurity.dismissalCount
        onMediaQueue(openQueue, promise) { engine in
          let file = try MediaBridge.openableFile(mediaId, engine: engine)
          DispatchQueue.main.async {
            MainActor.assumeIsolated {
              do {
                // Locked, or the lock session ended, while the file came.
                guard DeviceSecurity.dismissalCount == dismissals else {
                  throw DeviceSecurity.vaultUnlocked
                    ? MemloreError.MediaUnavailable : MemloreError.Locked
                }
                // The viewer would sit above the privacy shield.
                guard UIApplication.shared.applicationState == .active else {
                  throw MemloreError.MediaUnavailable
                }
                let presenter = self.appContext?.utilities?.currentViewController()
                try MediaViewer.present(file, from: presenter) { promise.resolve() }
              } catch {
                promise.reject(toException(error))
              }
            }
          }
        }
      }
    }.runOnQueue(.main)

    // Both resolve once every picked item is attached or has failed.
    AsyncFunction("pickMedia") { (entryId: String, limit: Int, promise: Promise) in
      let presenter = self.appContext?.utilities?.currentViewController()
      MainActor.assumeIsolated {
        attachPicked(.library(limit: limit), to: entryId, from: presenter, promise) { added in
          promise.resolve(added)
        }
      }
    }.runOnQueue(.main)

    AsyncFunction("captureMedia") { (entryId: String, promise: Promise) in
      MainActor.assumeIsolated {
        captureMedia(
          to: entryId, from: { self.appContext?.utilities?.currentViewController() }, promise)
      }
    }.runOnQueue(.main)

    AsyncFunction("isCameraAvailable") { () -> Bool in
      MainActor.assumeIsolated { MediaPicker.isCameraAvailable }
    }.runOnQueue(.main)

    AsyncFunction("removeUnreferencedMedia") {
      (entryId: String, mediaIds: [String]) throws -> Int in
      try withEngine { engine in
        try Int(engine.removeUnreferencedMedia(entryId: entryId, mediaIds: mediaIds))
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("deleteAudioMemo") { (entryId: String, mediaId: String) throws in
      try withEngine { engine in
        try engine.deleteAudioMemo(entryId: entryId, mediaId: mediaId)
      }
    }.runOnQueue(engineQueue)

    // Voice memo. All but the save start on main, in the
    // order JS calls them, and wait for nothing there: the recorder settles the
    // promise. A start asks the engine for its entry first. Never log the entry's id.
    AsyncFunction("startVoiceMemo") { (entryId: String, promise: Promise) in
      MainActor.assumeIsolated {
        MicrophoneUse.startMemo(entryId: entryId, settle(promise))
      }
    }.runOnQueue(.main)

    AsyncFunction("pauseVoiceMemo") { (promise: Promise) in
      VoiceRecorder.shared.pause(settle(promise))
    }.runOnQueue(.main)

    AsyncFunction("resumeVoiceMemo") { (promise: Promise) in
      MainActor.assumeIsolated { VoiceRecorder.shared.resume(settle(promise)) }
    }.runOnQueue(.main)

    AsyncFunction("stopVoiceMemo") { (promise: Promise) in
      MainActor.assumeIsolated { MicrophoneUse.endMemoStarts() }
      VoiceRecorder.shared.stop(settle(promise))
    }.runOnQueue(.main)

    AsyncFunction("playVoiceMemo") { (promise: Promise) in
      MainActor.assumeIsolated { VoiceRecorder.shared.play(settle(promise)) }
    }.runOnQueue(.main)

    AsyncFunction("pauseVoicePlayback") { (promise: Promise) in
      VoiceRecorder.shared.pausePlayback(settle(promise))
    }.runOnQueue(.main)

    // On `engineQueue`, so a lock or a background right after the tap waits.
    AsyncFunction("saveVoiceMemo") { () throws -> EntryMediaRecord in
      try withEngine { engine in EntryMediaRecord(try VoiceRecorder.shared.save(engine)) }
    }.runOnQueue(engineQueue)

    AsyncFunction("discardVoiceMemo") { (promise: Promise) in
      MainActor.assumeIsolated { MicrophoneUse.endMemoStarts() }
      VoiceRecorder.shared.discard(settle(promise))
    }.runOnQueue(.main)

    AsyncFunction("voiceMemoStatus") { (promise: Promise) in
      VoiceRecorder.shared.status { promise.resolve(VoiceMemoRecord($0)) }
    }.runOnQueue(.main)

    // The entry the memo was started for, for the screen to know its own.
    AsyncFunction("voiceMemoEntry") { (promise: Promise) in
      VoiceRecorder.shared.entry { entryId in
        if let entryId {
          promise.resolve(entryId)
        } else {
          promise.resolve()
        }
      }
    }.runOnQueue(.main)

    AsyncFunction("takeLostVoiceMemo") { (promise: Promise) in
      MainActor.assumeIsolated { VoiceRecorder.shared.takeLost { promise.resolve($0) } }
    }.runOnQueue(.main)

    // Dictation, on the phone only. Never log what an `onDictation` event holds.
    AsyncFunction("dictationLanguages") { (promise: Promise) in
      Task {
        var states: [String: String] = [:]
        for language in DictationLanguage.allCases {
          states[language.rawValue] = await language.state().rawValue
        }
        promise.resolve(states)
      }
    }

    // Only after the user asked for it. ERR_IO: the download failed.
    AsyncFunction("downloadDictationLanguage") { (language: String, promise: Promise) in
      Task {
        do {
          try await dictationLanguage(language).download()
          promise.resolve()
        } catch {
          promise.reject(toException(error))
        }
      }
    }

    // Like the voice memo's calls, on main in the order JS makes them. Resolves the
    // session once it listens.
    AsyncFunction("startDictation") { (language: String, promise: Promise) in
      do {
        let language = try dictationLanguage(language)
        MainActor.assumeIsolated {
          Dictation.shared.start(language, isMicrophoneFree: { await MicrophoneUse.isFree() }) {
            switch $0 {
            case .success(let session): promise.resolve(session)
            case .failure(let error): promise.reject(toException(error))
            }
          }
        }
      } catch {
        promise.reject(toException(error))
      }
    }.runOnQueue(.main)

    AsyncFunction("stopDictation") { (promise: Promise) in
      MainActor.assumeIsolated { Dictation.shared.stop { promise.resolve() } }
    }.runOnQueue(.main)

    AsyncFunction("cancelDictation") {
      MainActor.assumeIsolated { Dictation.shared.cancel() }
    }.runOnQueue(.main)

    AsyncFunction("searchEntries") {
      (query: String, filters: SearchFiltersRecord) throws -> [SearchResultRecord] in
      let ffiFilters = SearchFiltersFfi(
        from: try searchBound(filters.from), toExclusive: try searchBound(filters.toExclusive),
        journalIds: filters.journalIds, tagIds: filters.tagIds, emotions: filters.emotions)
      return try withEngine { engine in
        try engine.searchEntries(query: query, filters: ffiFilters).map { SearchResultRecord($0) }
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("listEntryVersions") { (entryId: String) throws -> [VersionRecord] in
      try withEngine { engine in
        try engine.listEntryVersions(entryId: entryId).map { VersionRecord($0) }
      }
    }.runOnQueue(engineQueue)

    // Base64, like `loadEntryYjs`.
    AsyncFunction("getEntryVersionContent") {
      (entryId: String, versionId: String) throws -> String in
      try withEngine { engine in
        try engine.getEntryVersionContent(entryId: entryId, versionId: versionId)
          .base64EncodedString()
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("snapshotEntryVersion") { (entryId: String) throws -> String? in
      try withEngine { engine in try engine.snapshotEntryVersion(entryId: entryId) }
    }.runOnQueue(engineQueue)

    AsyncFunction("listTemplates") { () throws -> [TemplateRecord] in
      try withEngine { engine in try engine.listTemplates().map { TemplateRecord($0) } }
    }.runOnQueue(engineQueue)

    AsyncFunction("createTemplate") {
      (name: String, description: String?) throws -> TemplateRecord in
      try withEngine { engine in
        try TemplateRecord(engine.createTemplate(name: name, description: description))
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("updateTemplate") {
      (id: String, name: String, description: String?) throws -> TemplateRecord in
      try withEngine { engine in
        try TemplateRecord(engine.updateTemplate(id: id, name: name, description: description))
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("deleteTemplate") { (id: String) throws in
      try withEngine { engine in try engine.deleteTemplate(id: id) }
    }.runOnQueue(engineQueue)

    // Second lock and invisible vault: the session lives in Rust. Never log
    // the passwords these take.
    AsyncFunction("lockState") { () throws -> LockStateRecord in
      try withEngine { engine in try LockStateRecord(engine.lockState()) }
    }.runOnQueue(engineQueue)

    AsyncFunction("setSecondLockPassword") { (password: String) throws in
      try withEngine { engine in try engine.setSecondLockPassword(password: password) }
    }.runOnQueue(engineQueue)

    AsyncFunction("unlockSecondLock") { (password: String) throws -> Bool in
      try withEngine { engine in try engine.unlockSecondLock(password: password) }
    }.runOnQueue(engineQueue)

    AsyncFunction("lockSecondLock") { () throws in
      try withEngine { engine in
        VoiceRecorder.shared.finishBeforeLock(engine)
        engine.lockSecondLock()
        dropExports(engine)
      }
      dismissHiddenMedia()
    }.runOnQueue(engineQueue)

    AsyncFunction("changeSecondLockPassword") {
      (oldPassword: String, newPassword: String) throws in
      try withEngine { engine in
        try engine.changeSecondLockPassword(oldPassword: oldPassword, newPassword: newPassword)
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("disableSecondLock") { (password: String) throws in
      try withEngine { engine in
        VoiceRecorder.shared.finishBeforeLock(engine)
        try engine.disableSecondLock(password: password)
        dropExports(engine)
      }
      // It ends the reveal and closes the invisible vault.
      dismissHiddenMedia()
    }.runOnQueue(engineQueue)

    AsyncFunction("setSecondLockShowExistence") { (show: Bool) throws in
      try withEngine { engine in try engine.setSecondLockShowExistence(show: show) }
    }.runOnQueue(engineQueue)

    AsyncFunction("setSecondLockAutoLockMinutes") { (minutes: Int) throws in
      let value = try relockMinutes(minutes)
      try withEngine { engine in try engine.setSecondLockAutoLockMinutes(minutes: value) }
    }.runOnQueue(engineQueue)

    AsyncFunction("setInvisibleAutoLockMinutes") { (minutes: Int) throws in
      let value = try relockMinutes(minutes)
      try withEngine { engine in try engine.setInvisibleAutoLockMinutes(minutes: value) }
    }.runOnQueue(engineQueue)

    AsyncFunction("setEntryLocked") { (entryId: String, locked: Bool) throws in
      try withEngine { engine in
        if locked { VoiceRecorder.shared.finishBeforeLock(engine) }
        try engine.setEntryLocked(entryId: entryId, locked: locked)
        // A finished export can hold what is locked from now on.
        if locked { dropExports(engine) }
      }
      if locked { dismissHiddenMedia() }
    }.runOnQueue(engineQueue)

    AsyncFunction("setJournalLocked") { (journalId: String, locked: Bool) throws in
      try withEngine { engine in
        if locked { VoiceRecorder.shared.finishBeforeLock(engine) }
        try engine.setJournalLocked(journalId: journalId, locked: locked)
        if locked { dropExports(engine) }
      }
      if locked { dismissHiddenMedia() }
    }.runOnQueue(engineQueue)

    AsyncFunction("openInvisibleVault") { (password: String) throws in
      try withEngine { engine in
        // It closes another one that was open, with the memo's entry.
        VoiceRecorder.shared.finishBeforeLock(engine)
        try engine.openInvisibleVault(password: password)
        // It closes another one that was open.
        dropExports(engine)
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("closeInvisibleVault") { () throws in
      try withEngine { engine in
        VoiceRecorder.shared.finishBeforeLock(engine)
        engine.closeInvisibleVault()
        dropExports(engine)
      }
      dismissHiddenMedia()
    }.runOnQueue(engineQueue)

    AsyncFunction("changeInvisibleVaultPassword") {
      (oldPassword: String, newPassword: String) throws in
      try withEngine { engine in
        try engine.changeInvisibleVaultPassword(oldPassword: oldPassword, newPassword: newPassword)
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("removeEmptyInvisibleVaults") { () throws in
      try withEngine { engine in try engine.removeEmptyInvisibleVaults() }
    }.runOnQueue(engineQueue)

    AsyncFunction("setEntryInvisible") { (entryId: String, invisible: Bool) throws in
      try withEngine { engine in
        if invisible { VoiceRecorder.shared.finishBeforeLock(engine) }
        try engine.setEntryInvisible(entryId: entryId, invisible: invisible)
        if invisible { dropExports(engine) }
      }
      if invisible { dismissHiddenMedia() }
    }.runOnQueue(engineQueue)

    AsyncFunction("setJournalInvisible") { (journalId: String, invisible: Bool) throws in
      try withEngine { engine in
        if invisible { VoiceRecorder.shared.finishBeforeLock(engine) }
        try engine.setJournalInvisible(journalId: journalId, invisible: invisible)
        if invisible { dropExports(engine) }
      }
      if invisible { dismissHiddenMedia() }
    }.runOnQueue(engineQueue)

    // Google Drive and sync (ADR §13). The tokens, PKCE verifier and state
    // stay in Rust and the Keychain. Never log the callback URL, the phrase
    // or the passwords these take. A sync itself runs off `engineQueue` on
    // the FFI's runtime; these calls only start, query or cancel it.
    AsyncFunction("driveConnectBegin") { () throws -> DriveConnectStartRecord in
      try withEngine { engine in try DriveConnectStartRecord(engine.driveConnectBegin()) }
    }.runOnQueue(engineQueue)

    AsyncFunction("driveConnectComplete") {
      (sessionId: String, callbackUrl: String) throws -> ConnectOutcomeRecord in
      try withEngine { engine in
        try ConnectOutcomeRecord(
          engine.driveConnectComplete(sessionId: sessionId, callbackUrl: callbackUrl))
      }
    }.runOnQueue(engineQueue)

    // iCloud Drive (M2b): the picker stages the folder in `ICloudFolder`, the
    // connect promotes it and has the same outcomes as Drive's.
    AsyncFunction("icloudPickFolder") { (promise: Promise) in
      let presenter = self.appContext?.utilities?.currentViewController()
      MainActor.assumeIsolated {
        ICloudFolder.shared.pick(from: presenter, promise: promise)
      }
    }.runOnQueue(.main)

    AsyncFunction("icloudConnect") { () throws -> ConnectOutcomeRecord in
      try withEngine { engine in try ConnectOutcomeRecord(engine.icloudConnect()) }
    }.runOnQueue(engineQueue)

    AsyncFunction("driveConnectCancel") { (sessionId: String) throws in
      try withEngine { engine in engine.driveConnectCancel(sessionId: sessionId) }
    }.runOnQueue(engineQueue)

    AsyncFunction("driveDisconnect") { () throws in
      try withEngine { engine in try engine.driveDisconnect() }
    }.runOnQueue(engineQueue)

    AsyncFunction("driveStatus") { () throws -> DriveStatusRecord in
      try withEngine { engine in try DriveStatusRecord(engine.driveStatus()) }
    }.runOnQueue(engineQueue)

    AsyncFunction("onboardValidatePhrase") { (sessionId: String, phrase: String) throws in
      try withEngine { engine in
        try engine.onboardValidatePhrase(sessionId: sessionId, phrase: phrase)
      }
    }.runOnQueue(engineQueue)

    // Joins the cloud vault at first launch and leaves it unlocked, like
    // `createVault`.
    AsyncFunction("onboardComplete") {
      (sessionId: String, phrase: String, password: String) throws in
      try withEngine { engine in
        try waitForAccountCalls()
        try EngineHolder.shared.protectVault()
        try engine.onboardComplete(sessionId: sessionId, phrase: phrase, password: password)
        refreshAutoLockCache(engine)
        markVault(unlocked: true)
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("rePair") { (phrase: String, password: String) throws in
      try withEngine { engine in try engine.rePair(phrase: phrase, password: password) }
    }.runOnQueue(engineQueue)

    // Asks the cloud: on `accountQueue`, so reads and a lock do not wait.
    AsyncFunction("recheckRePair") { (promise: Promise) in
      onAccountQueue(promise) { engine in
        promise.resolve(try engine.recheckRePair())
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("syncNow") { (manual: Bool) throws -> Bool in
      try withEngine { engine in try engine.syncNow(manual: manual) }
    }.runOnQueue(engineQueue)

    AsyncFunction("syncTick") { () throws -> Bool in
      try withEngine { engine in try engine.syncTick() }
    }.runOnQueue(engineQueue)

    AsyncFunction("syncKick") { () throws in
      try withEngine { engine in engine.syncKick() }
    }.runOnQueue(engineQueue)

    AsyncFunction("syncStatus") { () throws -> SyncStatusRecord in
      try withEngine { engine in try SyncStatusRecord(engine.syncStatus()) }
    }.runOnQueue(engineQueue)

    // Account management. Never log a password, a phrase, or a device's name or
    // id. These are local: they run on `engineQueue` like every other call.
    AsyncFunction("changePassword") { (currentPassword: String, newPassword: String) throws in
      try withEngine { engine in
        try engine.changePassword(currentPassword: currentPassword, newPassword: newPassword)
      }
    }.runOnQueue(engineQueue)

    // Leaves the vault unlocked, like `unlock`.
    AsyncFunction("recoverWithPhrase") { (phrase: String, newPassword: String) throws in
      try withEngine { engine in
        try waitForAccountCalls()
        try engine.recoverWithPhrase(phrase: phrase, newPassword: newPassword)
        refreshAutoLockCache(engine)
        markVault(unlocked: true)
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("pendingRotation") { () throws -> PendingRotationRecord? in
      try withEngine { engine in
        try engine.pendingRotation().map { PendingRotationRecord($0) }
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("beginPhraseReset") { (password: String) throws -> String in
      try withEngine { engine in try engine.beginPhraseReset(password: password) }
    }.runOnQueue(engineQueue)

    AsyncFunction("cancelPhraseReset") { () throws in
      try withEngine { engine in try engine.cancelPhraseReset() }
    }.runOnQueue(engineQueue)

    AsyncFunction("listDevices") { () throws -> [DeviceRecord] in
      try withEngine { engine in try engine.listDevices().map { DeviceRecord($0) } }
    }.runOnQueue(engineQueue)

    AsyncFunction("renameThisDevice") { (name: String) throws in
      try withEngine { engine in try engine.renameThisDevice(name: name) }
    }.runOnQueue(engineQueue)

    // These wait for the cloud: `engineQueue` only hands them to
    // `accountQueue`. The rotations go on for a while in the background.
    AsyncFunction("rotateKeys") { (password: String, phrase: String, promise: Promise) in
      onAccountQueue(promise) { engine in
        try AccountTask.run { try engine.rotateKeys(password: password, phrase: phrase) }
        promise.resolve()
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("resetRecoveryPhrase") { (password: String, promise: Promise) in
      onAccountQueue(promise) { engine in
        try AccountTask.run { try engine.resetRecoveryPhrase(password: password) }
        promise.resolve()
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("revokeDevice") {
      (deviceId: String, password: String, phrase: String, promise: Promise) in
      onAccountQueue(promise) { engine in
        try AccountTask.run {
          try engine.revokeDevice(deviceId: deviceId, password: password, phrase: phrase)
        }
        promise.resolve()
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("resumeRotation") { (password: String, phrase: String?, promise: Promise) in
      onAccountQueue(promise) { engine in
        let resumed = try AccountTask.run {
          try engine.resumeRotation(password: password, phrase: phrase)
        }
        promise.resolve(resumed)
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("refreshDevices") { (promise: Promise) in
      onAccountQueue(promise) { engine in
        let devices = try engine.refreshDevices().map { DeviceRecord($0) }
        promise.resolve(devices)
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("removeDevice") { (deviceId: String, promise: Promise) in
      onAccountQueue(promise) { engine in
        try engine.removeDevice(deviceId: deviceId)
        promise.resolve()
      }
    }.runOnQueue(engineQueue)

    // Import, export and recovery sheet. JS gets tokens, never a path. Never log
    // the passwords and phrases these take or give, nor a file's name. Only the
    // two transfers run on `transferQueue`.
    AsyncFunction("exportPreview") { () throws -> ExportPreviewRecord in
      try withEngine { engine in try ExportPreviewRecord(engine.exportPreview()) }
    }.runOnQueue(engineQueue)

    AsyncFunction("exportVault") {
      (password: String, fetchMissing: Bool) throws -> ExportResultRecord in
      try exportVault(
        password: password, fetchMissing: fetchMissing,
        observer: TransferEventForwarder(module: self))
    }.runOnQueue(transferQueue)

    AsyncFunction("pickImport") { (source: String, promise: Promise) in
      let presenter = self.appContext?.utilities?.currentViewController()
      MainActor.assumeIsolated { pickImport(source, from: presenter, promise) }
    }.runOnQueue(.main)

    AsyncFunction("importArchive") {
      (token: String, journalId: String?) throws -> ImportResultRecord in
      try importArchive(
        token, journalId: journalId, observer: TransferEventForwarder(module: self))
    }.runOnQueue(transferQueue)

    AsyncFunction("cancelTransfer") {
      cancelTransferVault()
    }

    // Nothing to tell without an engine.
    AsyncFunction("lastInterruptedImport") { () -> Int? in
      let added = (try? EngineHolder.shared.get())?.lastInterruptedImport()
      return added.map { Int(clamping: $0) }
    }.runOnQueue(engineQueue)

    AsyncFunction("makeRecoverySheet") { (phrase: String) throws -> StagedTokenRecord in
      try makeSheet { engine, folder in
        try engine.renderRecoverySheet(phrase: phrase, destDir: folder)
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("makeVaultRecoverySheet") {
      (password: String, phrase: String) throws -> StagedTokenRecord in
      try makeSheet { engine, folder in
        try engine.renderVaultRecoverySheet(password: password, phrase: phrase, destDir: folder)
      }
    }.runOnQueue(engineQueue)

    AsyncFunction("pickRecoverySheet") { (promise: Promise) in
      let presenter = self.appContext?.utilities?.currentViewController()
      MainActor.assumeIsolated { pickRecoverySheet(from: presenter, promise) }
    }.runOnQueue(.main)

    // Resolves once the viewer is up.
    AsyncFunction("previewStaged") { (token: String, promise: Promise) in
      let presenter = self.appContext?.utilities?.currentViewController()
      MainActor.assumeIsolated {
        do {
          let file = try stagedFile(token).url
          try MediaViewer.present(staged: file, title: file.lastPathComponent, from: presenter) {
            promise.resolve()
          }
        } catch {
          promise.reject(toException(error))
        }
      }
    }.runOnQueue(.main)

    // Resolves once the sheet has closed.
    AsyncFunction("shareStaged") { (token: String, promise: Promise) in
      let presenter = self.appContext?.utilities?.currentViewController()
      MainActor.assumeIsolated {
        do {
          let file = try stagedFile(token)
          try ShareSheet.present(
            file.url, isRecoverySheet: file.isSheet, from: presenter
          ) { completed in
            promise.resolve(ShareResultRecord(completed: completed))
          }
        } catch {
          promise.reject(toException(error))
        }
      }
    }.runOnQueue(.main)

    AsyncFunction("discardStaged") { (token: String) in
      StagedFiles.shared.discard(token)
    }

    // Back to first launch on success. The next `createVault` or
    // `onboardComplete` re-applies the vault folder's protection first.
    AsyncFunction("deleteVault") { (password: String) throws in
      try withEngine { engine in
        do {
          try engine.deleteVault(password: password)
        } catch {
          markVaultIfLocked(engine)
          throw error
        }
        markVault(unlocked: false)
        // No journal is left to tell about.
        VoiceRecorder.clearMarker()
        cacheAutoLockSeconds(AutoLockCache.defaultSeconds)
      }
    }.runOnQueue(engineQueue)
  }
}
