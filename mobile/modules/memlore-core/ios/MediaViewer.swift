import QuickLook
import UIKit

/// The full-screen QuickLook viewer of one media file or one staged file, over
/// whatever is on screen. `DeviceSecurity` closes it on a lock, when a reveal or the open
/// invisible vault ends and when the app resigns active, so it never stays up
/// over a locked app, a hidden entry or the privacy shield. It shows a media
/// file in the vault's media folder itself, never a copy, and never deletes a
/// file.
@MainActor
final class MediaViewer: NSObject {
  /// The viewer on screen: `QLPreviewController` keeps its data source and
  /// delegate weakly, and only one is up at a time.
  private static var current: MediaViewer?

  private let item: MediaItem
  /// It shows a file of `TransferStaging`.
  private let isStaged: Bool
  private let controller = QLPreviewController()
  /// Called once: when the viewer is up, or was closed before that.
  private var onShown: (() -> Void)?
  private var dismissal: UUID?
  private var closed = false

  private init(_ item: MediaItem, isStaged: Bool, onShown: @escaping () -> Void) {
    self.item = item
    self.isStaged = isStaged
    self.onShown = onShown
    super.init()
    controller.dataSource = self
    controller.delegate = self
  }

  /// Presents `file` over `presenter`. A call while a viewer is up (a second
  /// tap) changes nothing and calls `onShown`.
  static func present(
    _ file: MediaFileFfi, from presenter: UIViewController?, onShown: @escaping () -> Void
  ) throws {
    try present(MediaItem(file), isStaged: false, from: presenter, onShown: onShown)
  }

  /// Presents `file` of `TransferStaging` under `title`, likewise. It can be a
  /// recovery sheet, so nothing opens while the screen is recorded (a recording
  /// that starts later closes it, `closeStaged`): that, and an app that is not
  /// active, throws `MediaUnavailable`. Throws `NotFound` when
  /// `file` is gone.
  static func present(
    staged file: URL, title: String, from presenter: UIViewController?,
    onShown: @escaping () -> Void
  ) throws {
    guard !DeviceSecurity.isScreenCaptured(), UIApplication.shared.applicationState == .active
    else { throw MemloreError.MediaUnavailable }
    guard FileManager.default.fileExists(atPath: file.path) else { throw MemloreError.NotFound }
    try present(
      MediaItem(file, title: title), isStaged: true, from: presenter, onShown: onShown)
  }

  private static func present(
    _ item: MediaItem, isStaged: Bool, from presenter: UIViewController?,
    onShown: @escaping () -> Void
  ) throws {
    guard current?.controller.presentingViewController == nil else {
      onShown()
      return
    }
    // One that went without telling its delegate.
    current?.ended()
    // UIKit never calls back for a presenter that is not on screen.
    guard let presenter, presenter.viewIfLoaded?.window != nil else {
      throw MediaError.noPresenter
    }
    let viewer = MediaViewer(item, isStaged: isStaged, onShown: onShown)
    current = viewer
    viewer.dismissal = DeviceSecurity.registerDismissal { viewer.close() }
    presenter.present(viewer.controller, animated: true) { viewer.presented() }
  }

  /// Closes the viewer on screen, if any: the app resigned active.
  static func closeCurrent() {
    current?.close()
  }

  /// Closes it only when it shows a staged file: a recording of the screen began.
  static func closeStaged() {
    if let current, current.isStaged { current.close() }
  }

  private func presented() {
    // UIKit ignores a dismissal during the presentation: repeat it. Not
    // active any more: the viewer would sit above the privacy shield.
    if closed || UIApplication.shared.applicationState != .active { close() }
    shown()
  }

  /// `DeviceSecurity` closes the viewer, at once.
  private func close() {
    closed = true
    dismissController()
    ended()
  }

  /// Through the presenter, so a sheet QuickLook opened goes too.
  private func dismissController() {
    controller.presentingViewController?.dismiss(animated: false)
  }

  private func shown() {
    onShown?()
    onShown = nil
  }

  private func ended() {
    shown()
    if let dismissal { DeviceSecurity.unregisterDismissal(dismissal) }
    dismissal = nil
    if Self.current === self { Self.current = nil }
  }
}

extension MediaViewer: QLPreviewControllerDataSource, QLPreviewControllerDelegate {
  func numberOfPreviewItems(in controller: QLPreviewController) -> Int { 1 }

  func previewController(_ controller: QLPreviewController, previewItemAt index: Int)
    -> QLPreviewItem
  {
    item
  }

  /// No Markup: it would edit the vault's own file.
  func previewController(
    _ controller: QLPreviewController, editingModeFor previewItem: QLPreviewItem
  ) -> QLPreviewItemEditingMode {
    .disabled
  }

  /// Closed by the user.
  func previewControllerDidDismiss(_ controller: QLPreviewController) {
    ended()
  }
}

/// The file under the name another device gave it, or a title of ours, which is
/// only shown.
private final class MediaItem: NSObject, QLPreviewItem {
  let previewItemURL: URL?
  let previewItemTitle: String?

  init(_ file: MediaFileFfi) {
    previewItemURL = URL(fileURLWithPath: file.path)
    previewItemTitle = file.fileName
  }

  init(_ file: URL, title: String) {
    previewItemURL = file
    previewItemTitle = title
  }
}
