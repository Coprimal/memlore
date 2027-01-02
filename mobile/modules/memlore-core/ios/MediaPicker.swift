import ImageIO
import PhotosUI
import UIKit
import UniformTypeIdentifiers

/// The system photo picker, or the camera for one photo or video, over whatever is on
/// screen. `DeviceSecurity` closes it on a lock, when a reveal or the open
/// invisible vault ends and on every trip to the background, and nothing is
/// picked then. Resigning active does not close it: the camera's permission
/// alert does that too. The photo picker runs in its own process, so it needs no
/// photo-library permission: the app only sees what the user picks.
@MainActor
final class MediaPicker: NSObject {
  enum Kind {
    /// Photos and videos, at most `limit` (kept within 1 to `maxItems`).
    case library(limit: Int)
    /// One photo, or one video of at most `maxSeconds`; needs `isCameraAvailable`.
    /// It films with sound: the caller sees to it that the microphone is free.
    case camera(maxSeconds: TimeInterval)
  }

  static var isCameraAvailable: Bool {
    UIImagePickerController.isSourceTypeAvailable(.camera)
  }

  /// From `present` until the camera is done or closed.
  static var isCameraOpen: Bool { current?.isCamera == true }

  private static let maxItems = 10
  /// How long a picker waits for the screen below it to settle.
  private static let settleTimeout: TimeInterval = 1
  private static let settleInterval: TimeInterval = 0.05
  private static let watchInterval: TimeInterval = 0.5
  /// How long UIKit may take to bring a picker up: the first photo picker of a
  /// session needs about 3 s.
  private static let presentTimeout: TimeInterval = 15

  /// The picker on screen or about to be: both controllers keep their delegate
  /// weakly, and only one is up at a time.
  private static var current: MediaPicker?

  private let controller: UIViewController
  private var isCamera: Bool { controller is UIImagePickerController }
  /// Called once, with nothing when the picker was cancelled or closed.
  private var onPicked: (([MediaSource]) -> Void)?
  private var dismissal: UUID?
  /// `DeviceSecurity.dismissalCount` when the picker opened.
  private let dismissals = DeviceSecurity.dismissalCount
  /// Until UIKit says that the picker is up.
  private var waiting = true
  private var closed = false

  private init(_ controller: UIViewController, onPicked: @escaping ([MediaSource]) -> Void) {
    self.controller = controller
    self.onPicked = onPicked
    super.init()
    // A swipe down.
    controller.presentationController?.delegate = self
  }

  /// Presents a picker over what is on top of `presenter`'s scene, once a sheet
  /// that is still going away has gone. Calls `onPicked` once, with nothing also
  /// when the picker cannot be presented, unless it throws. A call while one is
  /// up (a second tap) changes nothing and calls `onPicked` with nothing.
  static func present(
    _ kind: Kind, from presenter: UIViewController?,
    onPicked: @escaping ([MediaSource]) -> Void
  ) throws {
    if let current, current.waiting || current.controller.presentingViewController != nil {
      onPicked([])
      return
    }
    // One that went without telling its delegate.
    current?.finish([])
    guard let scene = presenter?.viewIfLoaded?.window?.windowScene else {
      onPicked([])
      return
    }
    let picker: MediaPicker
    switch kind {
    case .library(let limit):
      // Without a photo library: asks for no permission.
      var configuration = PHPickerConfiguration()
      configuration.filter = .any(of: [.images, .videos])
      // 0 would mean "no limit".
      configuration.selectionLimit = min(max(limit, 1), maxItems)
      // The file as it is: the system converts nothing before the ingest does.
      configuration.preferredAssetRepresentationMode = .current
      let controller = PHPickerViewController(configuration: configuration)
      picker = MediaPicker(controller, onPicked: onPicked)
      controller.delegate = picker
    case .camera(let maxSeconds):
      // UIKit raises an exception for a source type the device lacks.
      guard isCameraAvailable else {
        throw MemloreError.Io(msg: "This device has no camera")
      }
      MediaIngest.wipeCapture()
      let controller = UIImagePickerController()
      controller.sourceType = .camera
      // UIKit raises for a type the camera lacks, too.
      let available = UIImagePickerController.availableMediaTypes(for: .camera) ?? []
      controller.mediaTypes = [UTType.image, .movie].map(\.identifier)
        .filter { available.contains($0) }
      controller.videoQuality = .typeHigh
      controller.videoMaximumDuration = maxSeconds
      controller.modalPresentationStyle = .fullScreen
      picker = MediaPicker(controller, onPicked: onPicked)
      controller.delegate = picker
    }
    current = picker
    picker.dismissal = DeviceSecurity.registerDismissal { picker.close() }
    picker.present(in: scene, until: Date(timeIntervalSinceNow: settleTimeout))
  }

  /// Presents now, or looks again shortly until `deadline`.
  private func present(in scene: UIWindowScene, until deadline: Date) {
    // Closed by a lock during the wait.
    guard !closed else { return }
    // The picker would sit above the privacy shield.
    guard UIApplication.shared.applicationState == .active else {
      close()
      return
    }
    if let presenter = Self.settledTop(of: scene) {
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

  /// The top view controller. Nil while it comes or goes: UIKit refuses to
  /// present over it then, without calling back. An alert or action sheet always
  /// counts as going: its button was tapped.
  private static func settledTop(of scene: UIWindowScene) -> UIViewController? {
    guard var top = scene.keyWindow?.rootViewController else { return nil }
    while let presented = top.presentedViewController { top = presented }
    guard top.viewIfLoaded?.window != nil, top.transitionCoordinator == nil,
      !top.isBeingPresented, !top.isBeingDismissed, !(top is UIAlertController)
    else { return nil }
    return top
  }

  /// UIKit tells nobody when it refuses to present the picker, or when the
  /// picker goes together with the screen below it. A picker still coming up
  /// looks like a refused one (nothing presents it yet), so before `presented()`
  /// only `deadline` tells.
  private func watch(until deadline: Date) {
    DispatchQueue.main.asyncAfter(deadline: .now() + Self.watchInterval) {
      MainActor.assumeIsolated {
        guard self.onPicked != nil else { return }
        let gone =
          self.controller.presentingViewController == nil && !self.controller.isBeingPresented
        if gone, !self.waiting || Date() >= deadline {
          self.close()
        } else {
          self.watch(until: deadline)
        }
      }
    }
  }

  private func presented() {
    waiting = false
    // UIKit ignores a dismissal during the presentation: repeat it. Inactive
    // is fine: the camera's permission alert, or a shield that
    // `didEnterBackground` brings back to the front.
    if closed || UIApplication.shared.applicationState == .background { close() }
  }

  /// `DeviceSecurity` closes the picker, at once. No delegate call follows.
  private func close() {
    closed = true
    controller.presentingViewController?.dismiss(animated: false)
    finish([])
  }

  /// The user is done with the picker.
  private func picked(_ sources: [MediaSource]) {
    controller.presentingViewController?.dismiss(animated: true)
    finish(sources)
  }

  /// A pick from before a lock or the end of a reveal is dropped, and a video with it.
  private func finish(_ sources: [MediaSource]) {
    if let dismissal { DeviceSecurity.unregisterDismissal(dismissal) }
    dismissal = nil
    if Self.current === self { Self.current = nil }
    let onPicked = onPicked
    self.onPicked = nil
    let given =
      onPicked != nil && DeviceSecurity.dismissalCount == dismissals ? sources : []
    // Nothing when it was over before: the video it gave may not be attached yet.
    if isCamera, onPicked != nil || !sources.isEmpty {
      if case .cameraVideo? = given.first {
        MediaIngest.wipeCameraLeftovers()
      } else {
        MediaIngest.wipeCapture()
      }
    }
    onPicked?(given)
  }
}

extension MediaPicker: PHPickerViewControllerDelegate {
  /// Also called by the Cancel button, with no result.
  func picker(_ picker: PHPickerViewController, didFinishPicking results: [PHPickerResult]) {
    picked(results.map { .library($0.itemProvider) })
  }
}

extension MediaPicker: UIImagePickerControllerDelegate, UINavigationControllerDelegate {
  func imagePickerController(
    _ picker: UIImagePickerController,
    didFinishPickingMediaWithInfo info: [UIImagePickerController.InfoKey: Any]
  ) {
    if info[.mediaType] as? String == UTType.movie.identifier {
      if let movie = info[.mediaURL] as? URL {
        picked([.cameraVideo(MediaIngest.stageCapture(movie))])
      } else {
        picked([])
      }
      return
    }
    guard let photo = info[.originalImage] as? UIImage, let image = photo.cgImage else {
      picked([])
      return
    }
    // The capture's EXIF and TIFF tags (date, camera); the image has none.
    let metadata = info[.mediaMetadata] as? [CFString: Any] ?? [:]
    picked([.camera(image, CGImagePropertyOrientation(photo.imageOrientation), metadata)])
  }

  func imagePickerControllerDidCancel(_ picker: UIImagePickerController) {
    picked([])
  }
}

extension MediaPicker: UIAdaptivePresentationControllerDelegate {
  func presentationControllerDidDismiss(_ presentationController: UIPresentationController) {
    finish([])
  }
}

extension CGImagePropertyOrientation {
  /// The same orientation under its EXIF number.
  fileprivate init(_ orientation: UIImage.Orientation) {
    switch orientation {
    case .upMirrored: self = .upMirrored
    case .down: self = .down
    case .downMirrored: self = .downMirrored
    case .left: self = .left
    case .leftMirrored: self = .leftMirrored
    case .right: self = .right
    case .rightMirrored: self = .rightMirrored
    default: self = .up
    }
  }
}
