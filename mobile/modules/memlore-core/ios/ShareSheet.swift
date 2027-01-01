import UIKit

/// The system share sheet of one staged file, over whatever is on screen. The
/// system offers Print for a PDF by itself. `TransferScreen` presents and closes
/// it. It never deletes the file: its owner does.
@MainActor
enum ShareSheet {
  /// Presents the sheet and calls `onDone` once, on the main thread: true when a
  /// target took the file; false when the user closed the sheet, or it was closed
  /// by a lock or could not be presented. A call while a picker or a share sheet
  /// is up (a second tap) changes nothing and calls `onDone` with false. Throws
  /// `NotFound`, without calling `onDone`, when `file` is gone.
  ///
  /// Its header and the print preview show the page, so a recovery sheet is not
  /// shared while the screen is recorded: that throws `MediaUnavailable`, and a
  /// recording that starts later closes it.
  static func present(
    _ file: URL, isRecoverySheet: Bool, from presenter: UIViewController?,
    onDone: @escaping (_ completed: Bool) -> Void
  ) throws {
    guard !isRecoverySheet || !DeviceSecurity.isScreenCaptured() else {
      throw MemloreError.MediaUnavailable
    }
    guard !TransferScreen.isBusy else {
      onDone(false)
      return
    }
    guard FileManager.default.fileExists(atPath: file.path) else { throw MemloreError.NotFound }
    let controller = UIActivityViewController(activityItems: [file], applicationActivities: nil)
    let screen = TransferScreen(controller, hiddenFromCapture: isRecoverySheet, onEnd: onDone)
    // Weak: the controller keeps this closure, and the screen the controller.
    controller.completionWithItemsHandler = { [weak screen] _, completed, _, _ in
      // Also called when the user goes back from one target to the sheet.
      MainActor.assumeIsolated { screen?.endOnceGone(answered: completed) }
    }
    screen.present(from: presenter)
  }
}
