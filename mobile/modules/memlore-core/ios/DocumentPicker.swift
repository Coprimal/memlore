import UIKit
import UniformTypeIdentifiers
import os

/// The system file picker, over whatever is on screen, for one file or one
/// folder. `TransferScreen` presents and closes it. It runs in its own process:
/// the app only sees what the user picks.
@MainActor
final class DocumentPicker: NSObject {
  enum Kind {
    /// A zip to import.
    case archive
    /// A recovery sheet: a PDF or a picture.
    case recoverySheet
    /// A folder to import.
    case folder
  }

  enum Picked {
    /// The file, in a `TransferStaging` folder of its own. The caller deletes it
    /// with `TransferStaging.remove`. A recovery sheet still has to go through
    /// `TransferStaging.readableSheet`.
    case file(URL)
    /// The folder itself. The caller calls `end()` when the transfer is over.
    case folder(PickedFolder)
  }

  /// The last picker, kept after its end: the controller keeps its delegate
  /// weakly, and a pick on its way when a lock closed the picker can still come.
  /// Its copy has to be deleted then.
  private static var latest: DocumentPicker?

  private let kind: Kind
  private let onEnd: (Result<Picked?, Error>) -> Void
  /// Nil once the picker ended.
  private var screen: TransferScreen?
  /// What the user picked, until it is taken.
  private var url: URL?

  /// Whether one is up, or has gone and its answer may still come.
  static var isPending: Bool { latest?.screen != nil }

  private init(_ kind: Kind, onEnd: @escaping (Result<Picked?, Error>) -> Void) {
    self.kind = kind
    self.onEnd = onEnd
  }

  /// Presents the picker and calls `onEnd` once, on the main thread: with what
  /// was picked; with nil when the picker was cancelled, closed by a lock or
  /// could not be presented; with an error when the pick cannot be used. A call
  /// while a picker or a share sheet is up (a second tap) changes nothing and
  /// ends with nil. Works while the vault is locked too: a recovery sheet is read
  /// before there is one.
  static func present(
    _ kind: Kind, from presenter: UIViewController?,
    onEnd: @escaping (Result<Picked?, Error>) -> Void
  ) {
    guard !TransferScreen.isBusy else {
      onEnd(.success(nil))
      return
    }
    // Copies of earlier picks that never arrived.
    TransferStaging.emptyInbox()
    let controller: UIDocumentPickerViewController
    switch kind {
    case .archive:
      controller = UIDocumentPickerViewController(forOpeningContentTypes: [.zip], asCopy: true)
    case .recoverySheet:
      controller = UIDocumentPickerViewController(
        forOpeningContentTypes: [.pdf, .image], asCopy: true)
    case .folder:
      controller = UIDocumentPickerViewController(forOpeningContentTypes: [.folder])
    }
    controller.allowsMultipleSelection = false
    let picker = DocumentPicker(kind, onEnd: onEnd)
    controller.delegate = picker
    // A swipe down.
    controller.presentationController?.delegate = picker
    let screen = TransferScreen(controller) { picker.ended(answered: $0) }
    picker.screen = screen
    latest = picker
    screen.present(from: presenter)
  }

  /// Called once by `screen`.
  private func ended(answered: Bool) {
    screen = nil
    guard answered, let url else {
      onEnd(.success(nil))
      return
    }
    self.url = nil
    onEnd(Result { try take(url) })
  }

  private func take(_ url: URL) throws -> Picked {
    switch kind {
    case .archive:
      let file = try TransferStaging.adopt(
        url, as: "import.zip", protection: .completeUntilFirstUserAuthentication)
      return .file(file)
    case .recoverySheet:
      return .file(try TransferStaging.adopt(url, as: "sheet"))
    case .folder: return .folder(try PickedFolder(url))
    }
  }
}

extension DocumentPicker: UIDocumentPickerDelegate {
  /// The system takes the picker away by itself.
  func documentPicker(
    _ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]
  ) {
    url = urls.first
    screen?.end(answered: true)
    // Not taken: a lock came first. A folder was not opened yet.
    if let url, kind != .folder { TransferStaging.discardSystemCopy(url) }
    url = nil
  }

  func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) {
    screen?.end(answered: false)
  }
}

extension DocumentPicker: UIAdaptivePresentationControllerDelegate {
  func presentationControllerDidDismiss(_ presentationController: UIPresentationController) {
    screen?.end(answered: false)
  }
}

/// A folder the user picked for an import. Its security scope is open until
/// `end()`. Any thread, but `prepare` blocks. Nothing here looks at a lock: the
/// caller cancels and ends it.
final class PickedFolder: @unchecked Sendable {
  private struct State {
    var scopeOpen = true
    var cancelled = false
    /// The coordinated read `prepare` is waiting for.
    var coordinator: NSFileCoordinator?
  }

  private static let pollInterval: TimeInterval = 0.5
  /// Polls in a row without one more finished download: a download's error counts
  /// only after 5 s (it can be that of an earlier try), and after 5 minutes
  /// iCloud is not expected to bring anything. Polls, not a clock: the app can be
  /// suspended meanwhile.
  private static let errorPolls = 10
  private static let maxIdlePolls = 600

  /// For `importArchive(path: url.path, …)`.
  let url: URL
  private let state = OSAllocatedUnfairLock(uncheckedState: State())

  /// Opens the scope of `url`, which must be the picker's own URL.
  fileprivate init(_ url: URL) throws {
    guard url.startAccessingSecurityScopedResource() else {
      throw MemloreError.Io(msg: "No access to the picked folder")
    }
    self.url = url
  }

  deinit { end() }

  /// The transfer is over, or never started: cancels a running `prepare` and
  /// closes the scope. Safe to call twice.
  func end() {
    cancel()
    let wasOpen = state.withLockUnchecked { state in
      let wasOpen = state.scopeOpen
      state.scopeOpen = false
      return wasOpen
    }
    if wasOpen { url.stopAccessingSecurityScopedResource() }
  }

  /// Ends a running `prepare`, within half a second, and every later one.
  func cancel() {
    let coordinator = state.withLockUnchecked { state in
      state.cancelled = true
      return state.coordinator
    }
    coordinator?.cancel()
  }

  /// Brings the files the engine reads for `source` to the phone when they are
  /// only in iCloud: the engine reads with plain I/O, which can wait for such a
  /// file for good. Call it before `importArchive`, off the main thread. Throws
  /// `TransferCancelled`, or `MediaUnavailable` when a file cannot be fetched
  /// now.
  func prepare(for source: ImportSourceFfi) throws {
    var waiting: [URL] = []
    for file in try neededFiles(for: source) where Self.isElsewhere(file) {
      try checkCancelled()
      do {
        try FileManager.default.startDownloadingUbiquitousItem(at: file)
        waiting.append(file)
      } catch {
        // Not iCloud's: its own provider fetches it for a coordinated read.
        try coordinatedRead(file) { _ in }
        guard !Self.isElsewhere(file) else { throw MemloreError.MediaUnavailable }
      }
    }
    try awaitDownloads(waiting)
  }

  private func checkCancelled() throws {
    if state.withLockUnchecked({ $0.cancelled }) { throw MemloreError.TransferCancelled }
  }

  /// Only what the engine opens: the user can pick a folder that holds far more.
  private func neededFiles(for source: ImportSourceFfi) throws -> [URL] {
    switch source {
    case .markdownFolder:
      return try list(url).filter { ["md", "markdown"].contains($0.pathExtension.lowercased()) }
    case .plainTextFolder:
      return try list(url).filter { $0.pathExtension.lowercased() == "txt" }
    default:
      // Apple Journal's export.
      var files: [URL] = []
      for item in try list(url) {
        switch item.lastPathComponent {
        case "index.html": files.append(item)
        case "Entries", "Resources":
          if Self.isFolder(item) { files += try list(item) }
        default: break
        }
      }
      return files
    }
  }

  /// In a coordinated read: it has the provider fill a folder that is not on the
  /// phone yet (one level), where a plain `readdir` could block for good.
  private func list(_ folder: URL) throws -> [URL] {
    var items: [URL]?
    try coordinatedRead(folder) { url in
      items = try? FileManager.default.contentsOfDirectory(
        at: url, includingPropertiesForKeys: nil, options: [])
    }
    guard let items else { throw MemloreError.MediaUnavailable }
    return items.map(Self.realURL)
  }

  private func coordinatedRead(_ item: URL, _ body: (URL) -> Void) throws {
    let coordinator = NSFileCoordinator()
    // Before the check: a cancel after it finds the coordinator.
    state.withLockUnchecked { $0.coordinator = coordinator }
    defer { state.withLockUnchecked { $0.coordinator = nil } }
    try checkCancelled()
    var failure: NSError?
    coordinator.coordinate(readingItemAt: item, options: [], error: &failure) { body($0) }
    try checkCancelled()
    if let failure {
      NSLog("[PickedFolder] a coordinated read failed (%@)", errorCode(failure))
      throw MemloreError.MediaUnavailable
    }
  }

  /// Waits until every file in `files` is on the phone.
  private func awaitDownloads(_ files: [URL]) throws {
    var waiting = files
    var idlePolls = 0
    while true {
      try checkCancelled()
      let left = waiting.filter(Self.isElsewhere)
      if left.isEmpty { return }
      idlePolls = left.count < waiting.count ? 0 : idlePolls + 1
      waiting = left
      let failed = idlePolls >= Self.errorPolls && left.contains(where: Self.downloadFailed)
      if failed || idlePolls >= Self.maxIdlePolls {
        NSLog("[PickedFolder] %ld downloads did not finish", left.count)
        throw MemloreError.MediaUnavailable
      }
      Thread.sleep(forTimeInterval: Self.pollInterval)
    }
  }

  private static func downloadFailed(_ file: URL) -> Bool {
    // Resource values are cached per URL: read a fresh one.
    var fresh = file
    fresh.removeAllCachedResourceValues()
    let values = try? fresh.resourceValues(forKeys: [.ubiquitousItemDownloadingErrorKey])
    return values?.ubiquitousItemDownloadingError != nil
  }

  /// Whether `file` is a regular file whose bytes are not on the phone, or is
  /// not there at all (only a legacy placeholder is, see `realURL`).
  private static func isElsewhere(_ file: URL) -> Bool {
    var info = stat()
    guard lstat(file.path, &info) == 0 else { return true }
    return info.st_mode & S_IFMT == S_IFREG && info.st_flags & UInt32(SF_DATALESS) != 0
  }

  private static func isFolder(_ item: URL) -> Bool {
    var info = stat()
    return lstat(item.path, &info) == 0 && info.st_mode & S_IFMT == S_IFDIR
  }

  /// `.a.txt.icloud` is the legacy name of a placeholder for `a.txt` (older
  /// iOS), as in `ICloudFolder`.
  private static func realURL(_ url: URL) -> URL {
    let raw = url.lastPathComponent
    let suffix = ".icloud"
    guard raw.hasPrefix("."), raw.hasSuffix(suffix), raw.count > suffix.count + 1 else {
      return url
    }
    let name = String(raw.dropFirst().dropLast(suffix.count))
    return url.deletingLastPathComponent().appendingPathComponent(name)
  }
}

/// Presents the file picker or the share sheet, one at a time, by the rules of
/// `MediaPicker`: over what is on top once a sheet that is still going away has
/// gone, and closed by `DeviceSecurity` on a lock, when a reveal or the open
/// invisible vault ends and on a trip to the background of an open vault.
/// Resigning active does not close it: some share targets do that.
@MainActor
final class TransferScreen {
  /// How long it waits for the screen below it to settle.
  private static let settleTimeout: TimeInterval = 1
  private static let settleInterval: TimeInterval = 0.05
  private static let watchInterval: TimeInterval = 0.5
  /// How long UIKit may take to bring the controller up.
  private static let presentTimeout: TimeInterval = 15
  /// How long an answer may come after the controller has gone: the file picker
  /// leaves by itself, and its copy of a large file can take a while.
  private static let answerTimeout: TimeInterval = 10

  /// The one on screen or about to be.
  private static var current: TransferScreen?

  private let controller: UIViewController
  /// It shows a recovery sheet.
  private let hiddenFromCapture: Bool
  /// Called once.
  private var onEnd: ((_ answered: Bool) -> Void)?
  /// What the controller was presented over.
  private weak var presenter: UIViewController?
  private var dismissal: UUID?
  /// `DeviceSecurity.dismissalCount` when this was made.
  private let dismissals = DeviceSecurity.dismissalCount
  /// Until UIKit says that the controller is up.
  private var waiting = true
  private var closed = false
  /// What `endOnceGone` was told.
  private var answer: Bool?

  /// Whether one is up. One that went without an answer is none.
  static var isBusy: Bool {
    guard let current else { return false }
    return current.waiting || current.controller.presentingViewController != nil
  }

  /// `onEnd` gets what `end` or `endOnceGone` was told, and false when the
  /// controller was closed or could not be presented, or a lock came first.
  init(
    _ controller: UIViewController, hiddenFromCapture: Bool = false,
    onEnd: @escaping (_ answered: Bool) -> Void
  ) {
    self.controller = controller
    self.hiddenFromCapture = hiddenFromCapture
    self.onEnd = onEnd
  }

  /// Presents over what is on top of `presenter`'s scene. Call once, when not
  /// `isBusy`.
  func present(from presenter: UIViewController?) {
    // One that went without an answer.
    Self.current?.end(answered: false)
    guard let scene = presenter?.viewIfLoaded?.window?.windowScene else {
      end(answered: false)
      return
    }
    Self.current = self
    dismissal = DeviceSecurity.registerDismissal { self.close() }
    present(in: scene, until: Date(timeIntervalSinceNow: Self.settleTimeout))
  }

  /// A recording of the screen began: closes the one that shows a recovery sheet,
  /// with its print preview.
  static func closeHiddenFromCapture() {
    if let current, current.hiddenFromCapture { current.close() }
  }

  /// The user is done, and the controller is on its way out.
  func end(answered: Bool) {
    if let dismissal { DeviceSecurity.unregisterDismissal(dismissal) }
    dismissal = nil
    if Self.current === self { Self.current = nil }
    let onEnd = onEnd
    self.onEnd = nil
    onEnd?(answered && DeviceSecurity.dismissalCount == dismissals)
  }

  /// An answer from a controller that can still be up, and can give another:
  /// until it has gone, a lock still has to close it. One true answer counts.
  func endOnceGone(answered: Bool) {
    answer = answer == true || answered
    endIfGone()
  }

  /// Presents now, or looks again shortly until `deadline`.
  private func present(in scene: UIWindowScene, until deadline: Date) {
    // Closed by a lock during the wait.
    guard !closed else { return }
    // The controller would sit above the privacy shield.
    guard UIApplication.shared.applicationState == .active else {
      close()
      return
    }
    if hiddenFromCapture, DeviceSecurity.isScreenCaptured() {
      close()
      return
    }
    if let presenter = Self.settledTop(of: scene) {
      self.presenter = presenter
      presenter.present(controller, animated: true) { self.presented() }
      watch(until: Date(timeIntervalSinceNow: Self.presentTimeout))
    } else if Date() < deadline {
      DispatchQueue.main.asyncAfter(deadline: .now() + Self.settleInterval) {
        MainActor.assumeIsolated { self.present(in: scene, until: deadline) }
      }
    } else {
      close()
    }
  }

  /// As `MediaPicker.settledTop`.
  private static func settledTop(of scene: UIWindowScene) -> UIViewController? {
    guard var top = scene.keyWindow?.rootViewController else { return nil }
    while let presented = top.presentedViewController { top = presented }
    guard top.viewIfLoaded?.window != nil, top.transitionCoordinator == nil,
      !top.isBeingPresented, !top.isBeingDismissed, !(top is UIAlertController)
    else { return nil }
    return top
  }

  /// UIKit tells nobody when it refuses to present the controller, or when the
  /// controller goes together with the screen below it. Before `presented()` a
  /// controller still coming up looks like a refused one, so only `deadline`
  /// tells; afterwards it is how long an answer may still come, and starts anew
  /// while there is something on screen.
  private func watch(until deadline: Date) {
    DispatchQueue.main.asyncAfter(deadline: .now() + Self.watchInterval) {
      MainActor.assumeIsolated {
        self.endIfGone()
        guard self.onEnd != nil else { return }
        if !self.waiting, !self.isGone {
          self.watch(until: Date(timeIntervalSinceNow: Self.answerTimeout))
        } else if self.isUp || Date() < deadline {
          self.watch(until: deadline)
        } else {
          self.close()
        }
      }
    }
  }

  private var isUp: Bool {
    controller.presentingViewController != nil || controller.isBeingPresented
  }

  /// Neither the controller is up nor what it put in its place (a share target's
  /// own screen). Only once it was up.
  private var isGone: Bool {
    !isUp && presenter?.presentedViewController == nil
  }

  private func endIfGone() {
    if let answer, !waiting, isGone { end(answered: answer) }
  }

  private func presented() {
    waiting = false
    // UIKit ignores a dismissal during the presentation: repeat it.
    if closed || UIApplication.shared.applicationState == .background { close() }
  }

  /// `DeviceSecurity` closes the controller, at once, with what it presented.
  private func close() {
    closed = true
    // Once it was up, what `presenter` shows is the controller's own.
    let holder = controller.presentingViewController ?? (waiting ? nil : presenter)
    // Without one it would dismiss itself.
    if let holder, holder.presentedViewController != nil { holder.dismiss(animated: false) }
    end(answered: false)
  }
}
