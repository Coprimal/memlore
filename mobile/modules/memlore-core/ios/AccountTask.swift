import UIKit

/// Time from iOS for a key rotation (rotate, phrase reset, revoke, resume) that
/// is still running when the app leaves the foreground: a background task
/// around the engine call. When iOS ends that time early, only the background
/// task ends: the rotation is suspended with the app, and one that never
/// finishes stays pending and can be resumed. It keeps no lock away: a lock
/// that is due in the background still ends the call.
final class AccountTask: @unchecked Sendable {
  /// Main thread only. `.invalid` before the begin and after the one end.
  private var identifier = UIBackgroundTaskIdentifier.invalid

  /// Runs `body` on the calling thread. The begin and the end are queued on
  /// main in this order, and nothing here waits for main.
  static func run<T>(_ body: () throws -> T) rethrows -> T {
    let task = AccountTask()
    DispatchQueue.main.async { task.begin() }
    defer { DispatchQueue.main.async { task.end() } }
    return try body()
  }

  private func begin() {
    MainActor.assumeIsolated {
      identifier = UIApplication.shared.beginBackgroundTask(withName: "memlore-account-task") {
        self.end()
      }
    }
  }

  /// The call returned, or iOS ended the time: whichever is first.
  private func end() {
    MainActor.assumeIsolated {
      guard identifier != .invalid else { return }
      UIApplication.shared.endBackgroundTask(identifier)
      identifier = .invalid
    }
  }
}
