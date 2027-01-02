import AVFoundation
import Foundation
import ImageIO
import UniformTypeIdentifiers
import os

/// One thing the user picked, not read yet.
enum MediaSource {
  /// A photo or a video of the photo library.
  case library(NSItemProvider)
  /// A photo just taken: its pixels as the sensor gave them, how to turn them
  /// and its tags.
  case camera(CGImage, CGImagePropertyOrientation, [CFString: Any])
  /// A video just filmed, where `MediaIngest.stageCapture` put it. It is in no
  /// library: what is not attached is lost.
  case cameraVideo(URL)
}

/// Brings picked photos and videos into an entry: each item in turn is copied to
/// a staging folder of its own, turned into what every peer can show (an
/// upright sRGB JPEG, a smaller MP4) and attached. `run` blocks (iCloud
/// originals, ImageIO, AVFoundation): only on the serial `ingestQueue`, never on
/// `engineQueue`.
///
/// The staging folder holds decrypted media, so it is in the app's `tmp`, never
/// in Caches, closed while the device is locked, and wiped after each run, at a
/// lock and at the engine's creation. A lock, the end of a reveal or of the open
/// invisible vault and a trip to the background also interrupt a run: items
/// attached by then stay, the rest is dropped.
///
/// A filmed video waits for its run in a folder of its own: the end of another run,
/// which wipes the staging folder, must not take it.
///
/// Logs hold error codes only, never a path, a file name or a tag.
final class MediaIngest: @unchecked Sendable {
  private static let stagingRoot = FileManager.default.temporaryDirectory
    .appendingPathComponent("memlore-ingest", isDirectory: true)
  private static let captureRoot = FileManager.default.temporaryDirectory
    .appendingPathComponent("memlore-capture", isDirectory: true)
  private static let protection: [FileAttributeKey: Any] = [
    .protectionKey: FileProtectionType.complete
  ]
  /// How the system names its temporary copy of a picked file, in our `tmp`.
  private static let providerCopyPrefix = ".com.apple.Foundation.NSItemProvider."

  /// Photos every peer shows as they are, with the extension the engine gets.
  private static let plainPhotoExtensions: [UTType: String] = [
    .jpeg: "jpg", .png: "png", .gif: "gif", .webP: "webp",
  ]
  /// JPEG quality of a baked photo when photo compression is off.
  private static let defaultPhotoQuality = 0.9
  /// The video containers the engine takes.
  private static let videoExtensions: Set<String> = ["mp4", "mov", "m4v", "webm"]
  /// Of a video's poster, as on the desktop.
  private static let posterMaxEdge = 512
  private static let posterQuality = 0.8
  /// For a filmed video that is still over the size limit, and the presets that
  /// make no larger file than it.
  private static let smallPreset = AVAssetExportPreset960x540
  private static let smallPresets: Set<String> = [smallPreset, AVAssetExportPreset640x480]

  private struct State {
    /// Why the run ends early.
    var interruption: MemloreError?
    /// Cancels the load or export `wait` is waiting for.
    var cancel: (() -> Void)?
  }

  /// What `attachMediaFile` gets.
  private struct Prepared {
    let file: URL
    let fileExtension: String
    var poster: URL?
    var durationSeconds: Double?
  }

  private let sources: [MediaSource]
  private let state = OSAllocatedUnfairLock(uncheckedState: State())
  @MainActor private var dismissal: UUID?

  /// Can be interrupted from here on, before `run` starts too.
  @MainActor
  init(_ sources: [MediaSource]) {
    self.sources = sources
    dismissal = DeviceSecurity.registerDismissal { self.interrupt() }
  }

  /// Attaches the items to `entryId` and returns what was added. A failed item
  /// does not stop the others; with nothing added it throws the first item's
  /// error. Call once.
  func run(entryId: String, engine: MemloreEngine) throws -> [EntryMediaFfi] {
    defer { end() }
    try checkInterrupted()
    let policy = try engine.mediaIngestPolicy()
    var added: [EntryMediaFfi] = []
    var firstError: MemloreError?
    for source in sources {
      do {
        added.append(
          try autoreleasepool { try add(source, to: entryId, policy: policy, engine: engine) })
      } catch {
        NSLog("[MediaIngest] an item was not added (%@)", errorCode(error))
        // An interruption also shows as a missing file or a failed export.
        let interruption = state.withLockUnchecked { $0.interruption }
        // Not the system's text: it can hold a file name.
        let coded =
          interruption ?? error as? MemloreError
          ?? .Io(msg: "The media could not be prepared (\(errorCode(error)))")
        firstError = firstError ?? coded
        if interruption != nil || coded == .Locked { break }
      }
    }
    if added.isEmpty, let firstError { throw firstError }
    return added
  }

  /// What `run` does last. Call it on `ingestQueue` when `run` cannot start; twice is
  /// fine.
  func end() {
    Self.wipeStaging()
    // Of a run that ended before it took them. Not the folder: the camera may
    // be filming again.
    for case .cameraVideo(let file) in sources { try? FileManager.default.removeItem(at: file) }
    DispatchQueue.main.async {
      MainActor.assumeIsolated { self.unregister() }
    }
  }

  /// Deletes every staged file, and the system's copies of picked files that a
  /// killed app left. Any thread. During a run only an interruption or a lock
  /// calls it, so it never takes a copy that is still needed.
  static func wipeStaging() {
    let fileManager = FileManager.default
    let temporary = fileManager.temporaryDirectory
    let names = (try? fileManager.contentsOfDirectory(atPath: temporary.path)) ?? []
    for name in names where name.hasPrefix(providerCopyPrefix) {
      try? fileManager.removeItem(at: temporary.appendingPathComponent(name))
    }
    guard fileManager.fileExists(atPath: stagingRoot.path) else { return }
    do {
      try fileManager.removeItem(at: stagingRoot)
    } catch {
      NSLog("[MediaIngest] the staging folder was not wiped (%@)", errorCode(error))
    }
  }

  /// Takes the camera's movie out of plain `tmp`, where the system leaves it. Call
  /// at once. When that fails there is no file at the URL it returns, so the run
  /// fails and the user hears of it.
  static func stageCapture(_ movie: URL) -> URL {
    let fileManager = FileManager.default
    let file = captureRoot.appendingPathComponent(UUID().uuidString).appendingPathExtension("mov")
    do {
      try fileManager.createDirectory(
        at: captureRoot, withIntermediateDirectories: true, attributes: protection)
      try fileManager.moveItem(at: movie, to: file)
      // A moved file keeps the class it had.
      try fileManager.setAttributes(protection, ofItemAtPath: file.path)
    } catch {
      NSLog("[MediaIngest] a filmed video was not staged (%@)", errorCode(error))
      // Left nowhere without our protection, moved or not.
      try? fileManager.removeItem(at: movie)
      try? fileManager.removeItem(at: file)
    }
    return file
  }

  /// Deletes every filmed video. Any thread, but never at the end of a run: the
  /// camera may be filming again.
  static func wipeCapture() {
    wipeCameraLeftovers()
    guard FileManager.default.fileExists(atPath: captureRoot.path) else { return }
    do {
      try FileManager.default.removeItem(at: captureRoot)
    } catch {
      NSLog("[MediaIngest] the capture folder was not wiped (%@)", errorCode(error))
    }
  }

  /// Deletes the movies the camera itself left in `tmp`: takes the user did again or
  /// did not use. Never the system's copy of a picked video: a run may need it.
  static func wipeCameraLeftovers() {
    let fileManager = FileManager.default
    let temporary = fileManager.temporaryDirectory
    let names = (try? fileManager.contentsOfDirectory(atPath: temporary.path)) ?? []
    for name in names
    where name.lowercased().hasSuffix(".mov") && !name.hasPrefix(providerCopyPrefix) {
      try? fileManager.removeItem(at: temporary.appendingPathComponent(name))
    }
  }

  // MARK: - Interruption

  /// `DeviceSecurity`'s dismissal.
  @MainActor
  private func interrupt() {
    dismissal = nil
    let reason = DeviceSecurity.vaultUnlocked ? MemloreError.MediaUnavailable : .Locked
    let cancel = state.withLockUnchecked { state in
      state.interruption = reason
      return state.cancel
    }
    cancel?()
    // Now, not only when the run ends: the app may be suspended before that. In this
    // order: the run moves a filmed video from the first folder to the second.
    Self.wipeCapture()
    Self.wipeStaging()
  }

  @MainActor
  private func unregister() {
    if let dismissal { DeviceSecurity.unregisterDismissal(dismissal) }
    dismissal = nil
  }

  private func checkInterrupted() throws {
    if let interruption = state.withLockUnchecked({ $0.interruption }) { throw interruption }
  }

  /// Waits until what `start` started calls `done`. `start` returns how to
  /// cancel it, which must lead to a `done` too.
  private func wait(for start: (_ done: @escaping @Sendable () -> Void) -> () -> Void) throws {
    let finished = DispatchSemaphore(value: 0)
    let cancel = start { finished.signal() }
    let interrupted = state.withLockUnchecked { state in
      state.cancel = cancel
      return state.interruption != nil
    }
    if interrupted { cancel() }
    finished.wait()
    state.withLockUnchecked { $0.cancel = nil }
    try checkInterrupted()
  }

  // MARK: - One item

  private func add(
    _ source: MediaSource, to entryId: String, policy: MediaIngestPolicyFfi, engine: MemloreEngine
  ) throws -> EntryMediaFfi {
    try checkInterrupted()
    let folder = try Self.makeStagingFolder()
    defer { try? FileManager.default.removeItem(at: folder) }
    let prepared: Prepared
    switch source {
    case .library(let provider):
      let (type, isVideo) = Self.fileType(of: provider)
      let file = try load(provider, as: type, into: folder)
      prepared =
        isVideo
        ? try prepareVideo(file, in: folder, policy: policy)
        : try Self.preparePhoto(file, in: folder, policy: policy)
    case .camera(let image, let orientation, let metadata):
      let file = folder.appendingPathComponent("capture.jpg")
      try Self.writeCapture(image, orientation, metadata, to: file)
      // Always baked: this file is close to lossless, so far too large.
      prepared = try Self.bakePhoto(file, in: folder, policy: policy)
    case .cameraVideo(let capture):
      let file = folder.appendingPathComponent("original.mov")
      try FileManager.default.moveItem(at: capture, to: file)
      let video = try prepareVideo(file, in: folder, policy: policy)
      prepared = try shrinkIfTooLarge(video, original: file, in: folder, policy: policy)
    }
    try checkInterrupted()
    return try engine.attachMediaFile(
      entryId: entryId, sourcePath: prepared.file.path, extension: prepared.fileExtension,
      posterPath: prepared.poster?.path, durationSeconds: prepared.durationSeconds)
  }

  private static func makeStagingFolder() throws -> URL {
    let fileManager = FileManager.default
    let folder = stagingRoot.appendingPathComponent(UUID().uuidString, isDirectory: true)
    // The root on its own: `createDirectory` need not protect a parent it makes.
    for url in [stagingRoot, folder] {
      try fileManager.createDirectory(
        at: url, withIntermediateDirectories: true, attributes: protection)
    }
    return folder
  }

  /// The most specific type the provider has a file of, so the original comes
  /// rather than a conversion. An image first: a Live Photo has a movie too.
  private static func fileType(of provider: NSItemProvider) -> (UTType, isVideo: Bool) {
    let has = { (type: UTType) in provider.hasItemConformingToTypeIdentifier(type.identifier) }
    if has(.image) {
      let types: [UTType] = [.heic, .heif, .gif, .png, .webP, .jpeg]
      return (types.first(where: has) ?? .image, false)
    }
    let webm = UTType("org.webmproject.webm")
    let types = [.mpeg4Movie, .appleProtectedMPEG4Video, .quickTimeMovie, webm].compactMap { $0 }
    return (types.first(where: has) ?? .movie, true)
  }

  /// The picked file, copied into `folder` under a name of our own.
  /// `loadFileRepresentation`, not `loadDataRepresentation`: that one can
  /// convert the photo and drop its date and location.
  private func load(_ provider: NSItemProvider, as type: UTType, into folder: URL) throws -> URL {
    let copy = OSAllocatedUnfairLock<Result<URL, Error>>(
      uncheckedState: .failure(MemloreError.MediaUnavailable))
    try wait { done in
      let progress = provider.loadFileRepresentation(forTypeIdentifier: type.identifier) {
        url, _ in
        // `url` is gone once this returns. Without one the original could not be
        // fetched from iCloud.
        if let url {
          let result = Result { try self.copyPicked(url, into: folder) }
          copy.withLockUnchecked { $0 = result }
        }
        done()
      }
      return {
        progress.cancel()
        // A cancelled load need not call back.
        done()
      }
    }
    return try copy.withLockUnchecked { $0 }.get()
  }

  private func copyPicked(_ url: URL, into folder: URL) throws -> URL {
    try checkInterrupted()
    let file = folder.appendingPathComponent("original")
      .appendingPathExtension(url.pathExtension.lowercased())
    try FileManager.default.copyItem(at: url, to: file)
    // A copy can keep the class of the file it was made from.
    try FileManager.default.setAttributes(Self.protection, ofItemAtPath: file.path)
    return file
  }

  // MARK: - Photos

  /// Goes by what the file holds, not by its name.
  private static func preparePhoto(
    _ file: URL, in folder: URL, policy: MediaIngestPolicyFfi
  ) throws -> Prepared {
    let source = try imageSource(file)
    let type = (CGImageSourceGetType(source) as String?).flatMap { UTType($0) }
    if let type, let fileExtension = plainPhotoExtensions[type],
      type != .jpeg || orientation(of: source) == 1
    {
      return Prepared(file: file, fileExtension: fileExtension)
    }
    return try bakePhoto(file, in: folder, policy: policy)
  }

  /// Bakes a photo some peer cannot show, or would show turned, into an upright
  /// sRGB JPEG that keeps the date, camera and location tags. Never decodes
  /// more pixels than the policy's longest edge needs, when it has one.
  private static func bakePhoto(
    _ file: URL, in folder: URL, policy: MediaIngestPolicyFfi
  ) throws -> Prepared {
    let source = try imageSource(file)
    let index = CGImageSourceGetPrimaryImageIndex(source)
    let tags = CGImageSourceCopyPropertiesAtIndex(source, index, nil) as? [CFString: Any] ?? [:]
    let edges = [kCGImagePropertyPixelWidth, kCGImagePropertyPixelHeight]
      .compactMap { tags[$0] as? Int }
    var decodeOptions: [CFString: Any] = [
      // Not the small thumbnail embedded in the file.
      kCGImageSourceCreateThumbnailFromImageAlways: true,
      kCGImageSourceCreateThumbnailWithTransform: true,
    ]
    decodeOptions[kCGImageSourceThumbnailMaxPixelSize] =
      policy.photoMaxEdge.map { Int($0) } ?? edges.max()
    guard
      let image = CGImageSourceCreateThumbnailAtIndex(
        source, index, decodeOptions as CFDictionary)
    else { throw unreadable() }

    var exif = tags[kCGImagePropertyExifDictionary] as? [CFString: Any] ?? [:]
    // The engine reads the size from these two first.
    exif[kCGImagePropertyExifPixelXDimension] = image.width
    exif[kCGImagePropertyExifPixelYDimension] = image.height
    exif[kCGImagePropertyExifColorSpace] = 1
    // In the pixels before the turn.
    exif[kCGImagePropertyExifSubjectArea] = nil
    var tiff = tags[kCGImagePropertyTIFFDictionary] as? [CFString: Any] ?? [:]
    tiff[kCGImagePropertyTIFFOrientation] = 1
    var properties: [CFString: Any] = [
      kCGImagePropertyOrientation: 1,
      kCGImagePropertyExifDictionary: exif,
      kCGImagePropertyTIFFDictionary: tiff,
    ]
    properties[kCGImagePropertyGPSDictionary] = tags[kCGImagePropertyGPSDictionary]

    let baked = folder.appendingPathComponent("baked.jpg")
    let quality = policy.photoQuality.map { Double($0) / 100 } ?? defaultPhotoQuality
    try writeSRGB(image, quality: quality, properties: properties, to: baked)
    return Prepared(file: baked, fileExtension: "jpg")
  }

  private static func imageSource(_ file: URL) throws -> CGImageSource {
    let options = [kCGImageSourceShouldCache: false] as CFDictionary
    guard let source = CGImageSourceCreateWithURL(file as CFURL, options),
      CGImageSourceGetCount(source) > 0
    else { throw unreadable() }
    return source
  }

  /// The EXIF orientation; 1 (upright) without the tag.
  private static func orientation(of source: CGImageSource) -> Int {
    let tags = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any]
    return tags?[kCGImagePropertyOrientation] as? Int ?? 1
  }

  private static func unreadable() -> MemloreError {
    .Format(msg: "This photo cannot be read")
  }

  /// The camera's photo as a file, for `bakePhoto`.
  private static func writeCapture(
    _ image: CGImage, _ orientation: CGImagePropertyOrientation, _ metadata: [CFString: Any],
    to file: URL
  ) throws {
    var properties = metadata
    properties[kCGImagePropertyOrientation] = orientation.rawValue
    try writeJPEG(image, quality: 1, properties: properties, to: file)
  }

  /// Redraws `image` in 8-bit sRGB, over white: JPEG has no transparency.
  private static func writeSRGB(
    _ image: CGImage, quality: Double, properties: [CFString: Any], to file: URL
  ) throws {
    guard let space = CGColorSpace(name: CGColorSpace.sRGB),
      let context = CGContext(
        data: nil, width: image.width, height: image.height, bitsPerComponent: 8, bytesPerRow: 0,
        space: space, bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)
    else { throw notWritten() }
    let frame = CGRect(x: 0, y: 0, width: image.width, height: image.height)
    context.setFillColor(CGColor(gray: 1, alpha: 1))
    context.fill(frame)
    context.draw(image, in: frame)
    guard let flat = context.makeImage() else { throw notWritten() }
    try writeJPEG(flat, quality: quality, properties: properties, to: file)
  }

  private static func writeJPEG(
    _ image: CGImage, quality: Double, properties: [CFString: Any], to file: URL
  ) throws {
    var properties = properties
    properties[kCGImageDestinationLossyCompressionQuality] = quality
    guard
      let destination = CGImageDestinationCreateWithURL(
        file as CFURL, UTType.jpeg.identifier as CFString, 1, nil)
    else { throw notWritten() }
    CGImageDestinationAddImage(destination, image, properties as CFDictionary)
    guard CGImageDestinationFinalize(destination) else { throw notWritten() }
  }

  private static func notWritten() -> MemloreError {
    .Io(msg: "The photo could not be converted")
  }

  // MARK: - Videos

  /// The original, or an MP4 export at the policy's preset if that is smaller.
  /// With video compression off, only a clip over the size limit is exported. The
  /// engine checks that limit.
  private func prepareVideo(
    _ file: URL, in folder: URL, policy: MediaIngestPolicyFfi
  ) throws -> Prepared {
    let asset = Self.videoAsset(file)
    var prepared = Prepared(file: file, fileExtension: file.pathExtension.lowercased())
    // Not a WebM: AVFoundation cannot read one, so it is attached as it is.
    if prepared.fileExtension != "webm", try !hasVideoTrack(asset) {
      throw MemloreError.Format(msg: "This video cannot be read")
    }
    prepared.durationSeconds = try duration(of: asset)
    prepared.poster = Self.writePoster(of: asset, in: folder)
    try checkInterrupted()
    let size = try Self.fileSize(file)
    // The engine refuses other containers, so for those the export always wins.
    let refused = !Self.videoExtensions.contains(prepared.fileExtension)
    guard policy.videoCompress || size > policy.maxVideoBytes || refused,
      let preset = policy.videoPreset,
      let export = try export(asset, preset: preset, in: folder)
    else { return prepared }
    if try refused || Self.fileSize(export) < size {
      return Prepared(
        file: export, fileExtension: "mp4", poster: prepared.poster,
        durationSeconds: prepared.durationSeconds)
    }
    return prepared
  }

  /// A filmed video that `prepareVideo` left over the size limit, exported once more
  /// from `original` at a smaller preset: a refusal would lose it. The engine checks
  /// the result.
  private func shrinkIfTooLarge(
    _ video: Prepared, original: URL, in folder: URL, policy: MediaIngestPolicyFfi
  ) throws -> Prepared {
    guard try Self.fileSize(video.file) > policy.maxVideoBytes,
      // The first export was as small already.
      !Self.smallPresets.contains(policy.videoPreset ?? ""),
      let export = try export(
        Self.videoAsset(original), preset: Self.smallPreset, in: folder, name: "small.mp4")
    else { return video }
    return Prepared(
      file: export, fileExtension: "mp4", poster: video.poster,
      durationSeconds: video.durationSeconds)
  }

  /// A crafted movie can point at other files or the network for its media.
  private static func videoAsset(_ file: URL) -> AVURLAsset {
    AVURLAsset(
      url: file,
      options: [
        AVURLAssetReferenceRestrictionsKey: AVAssetReferenceRestrictions.forbidAll.rawValue
      ])
  }

  /// False also when AVFoundation cannot read the file.
  private func hasVideoTrack(_ asset: AVURLAsset) throws -> Bool {
    let found = OSAllocatedUnfairLock(initialState: false)
    try wait { done in
      let task = Task {
        let tracks = try? await asset.loadTracks(withMediaType: .video)
        found.withLock { $0 = tracks?.isEmpty == false }
        done()
      }
      return { task.cancel() }
    }
    return found.withLock { $0 }
  }

  /// Nil when AVFoundation cannot tell.
  private func duration(of asset: AVURLAsset) throws -> Double? {
    let seconds = OSAllocatedUnfairLock<Double?>(initialState: nil)
    try wait { done in
      let task = Task {
        let value = try? await asset.load(.duration).seconds
        seconds.withLock { $0 = value }
        done()
      }
      return { task.cancel() }
    }
    return seconds.withLock { $0 }.flatMap { $0.isFinite && $0 > 0 ? $0 : nil }
  }

  /// The first frame as a small JPEG. Nil when there is none: the video is
  /// attached without a poster.
  private static func writePoster(of asset: AVURLAsset, in folder: URL) -> URL? {
    let generator = AVAssetImageGenerator(asset: asset)
    generator.appliesPreferredTrackTransform = true
    generator.maximumSize = CGSize(width: posterMaxEdge, height: posterMaxEdge)
    // The nearest frame that decodes fast, as on the desktop.
    generator.requestedTimeToleranceBefore = .positiveInfinity
    generator.requestedTimeToleranceAfter = .positiveInfinity
    let poster = folder.appendingPathComponent("poster.jpg")
    do {
      let frame = try generator.copyCGImage(at: .zero, actualTime: nil)
      try writeSRGB(frame, quality: posterQuality, properties: [:], to: poster)
      return poster
    } catch {
      NSLog("[MediaIngest] a video has no poster (%@)", errorCode(error))
      return nil
    }
  }

  /// Nil when the video cannot be exported: the original is used. `name` must be new
  /// in `folder`.
  private func export(
    _ asset: AVURLAsset, preset: String, in folder: URL, name: String = "export.mp4"
  ) throws -> URL? {
    guard let session = AVAssetExportSession(asset: asset, presetName: preset) else { return nil }
    let file = folder.appendingPathComponent(name)
    session.outputURL = file
    session.outputFileType = .mp4
    session.shouldOptimizeForNetworkUse = true
    // Its temporary files too go with the staging folder.
    session.directoryForTemporaryFiles = folder
    try wait { done in
      session.exportAsynchronously { done() }
      return { session.cancelExport() }
    }
    guard session.status == .completed else {
      if let error = session.error {
        NSLog("[MediaIngest] a video was not converted (%@)", errorCode(error))
      }
      return nil
    }
    return file
  }

  private static func fileSize(_ file: URL) throws -> Int {
    try file.resourceValues(forKeys: [.fileSizeKey]).fileSize ?? 0
  }
}
