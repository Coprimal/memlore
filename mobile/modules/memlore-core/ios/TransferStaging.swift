import Foundation
import ImageIO
import UniformTypeIdentifiers

/// The folder of an import or export: an export, a recovery sheet to share and
/// a picked file each get a folder of their own in it. They hold the journal or
/// its phrase in the clear, so the folder is in the app's `tmp`, closed while the
/// device is locked (but for a file to import, see `adopt`), and wiped by
/// `MemloreCoreModule` when a transfer is over, at a lock and at the engine's
/// creation. Not in `MediaIngest`'s folder, which is wiped after every attached
/// photo.
///
/// Any thread. Logs hold error codes only, never a path or a file name.
enum TransferStaging {
  private static let root = FileManager.default.temporaryDirectory
    .appendingPathComponent("memlore-transfer", isDirectory: true)
  /// A wipe must not land between the making of the root and of a folder in it.
  private static let lock = NSLock()

  /// A new empty folder, for the engine's `destDir` or a picked file. Files made
  /// in it inherit its protection class.
  static func create(_ protection: FileProtectionType = .complete) throws -> URL {
    lock.lock()
    defer { lock.unlock() }
    let folder = root.appendingPathComponent(UUID().uuidString, isDirectory: true)
    do {
      // The root on its own: `createDirectory` need not protect a parent it makes.
      for (url, type) in [(root, FileProtectionType.complete), (folder, protection)] {
        try FileManager.default.createDirectory(
          at: url, withIntermediateDirectories: true, attributes: [.protectionKey: type])
      }
    } catch {
      // Not the system's text: it can hold a path.
      throw MemloreError.Io(msg: "The transfer folder could not be made (\(errorCode(error)))")
    }
    return folder
  }

  /// Deletes one folder `create` made, given as itself or as a file in it.
  /// Anything else, or one that is already gone, changes nothing.
  static func remove(_ item: URL) {
    let parent = item.deletingLastPathComponent()
    let folder = parent.path == root.path ? item : parent
    guard folder.deletingLastPathComponent().path == root.path else { return }
    lock.lock()
    defer { lock.unlock() }
    delete(folder)
  }

  /// Deletes every staged file, and the system's copies of picked files that a
  /// killed app left. Safe at any time: who still uses one of them gets an error.
  static func wipe() {
    lock.lock()
    defer { lock.unlock() }
    delete(root)
    deleteSystemCopies()
  }

  /// Deletes the system's copies of picked files that nobody took. Not while a
  /// picker is pending: one of them can be its answer.
  static func emptyInbox() {
    lock.lock()
    defer { lock.unlock() }
    deleteSystemCopies()
  }

  private static func deleteSystemCopies() {
    // Only what is in it: the folder is the system's.
    guard let inbox = systemInbox,
      let copies = try? FileManager.default.contentsOfDirectory(
        at: inbox, includingPropertiesForKeys: nil)
    else { return }
    copies.forEach(delete)
  }

  /// Moves `copy`, the system's copy of a picked file, into a new folder and
  /// returns it there under `name`, never under the user's name. `copy` is gone
  /// afterwards, also when this throws. A rename, so fast enough for the main
  /// thread. A file to import takes the vault's own `protection` class: the import
  /// goes on in the background, where the device can lock.
  static func adopt(
    _ copy: URL, as name: String, protection: FileProtectionType = .complete
  ) throws -> URL {
    let folder: URL
    do {
      folder = try create(protection)
    } catch {
      discardSystemCopy(copy)
      throw error
    }
    let file = folder.appendingPathComponent(name)
    do {
      try FileManager.default.moveItem(at: copy, to: file)
      // A moved file keeps the class it had.
      try FileManager.default.setAttributes(
        [.protectionKey: protection], ofItemAtPath: file.path)
      return file
    } catch {
      discardSystemCopy(copy)
      remove(folder)
      throw MemloreError.Io(msg: "The picked file could not be staged (\(errorCode(error)))")
    }
  }

  /// Deletes the system's copy of a picked file nobody wants any more.
  static func discardSystemCopy(_ copy: URL) {
    delete(copy)
  }

  /// Where the document picker puts its copies (`asCopy`), in our `tmp`.
  private static var systemInbox: URL? {
    Bundle.main.bundleIdentifier.map {
      FileManager.default.temporaryDirectory
        .appendingPathComponent("\($0)-Inbox", isDirectory: true)
    }
  }

  private static func delete(_ url: URL) {
    guard FileManager.default.fileExists(atPath: url.path) else { return }
    do {
      try FileManager.default.removeItem(at: url)
    } catch {
      NSLog("[TransferStaging] a staged item was not deleted (%@)", errorCode(error))
    }
  }

  // MARK: - A picked recovery sheet

  /// The engine's limit for a sheet, `MAX_QR_IMAGE_BYTES`.
  private static let maxSheetBytes = 8 * 1024 * 1024
  private static let sheetMaxEdge = 3000
  /// A picked picture over one of these is not decoded.
  private static let maxPictureBytes = 50 * 1024 * 1024
  private static let maxPicturePixels = 100_000_000.0
  /// The second one only when the first file is over the limit.
  private static let sheetQualities = [0.9, 0.6]

  /// Turns `file`, a staged pick, into what `decodeRecoverySheet` reads and
  /// returns it, in the same folder. A PDF stays as it is; anything else ImageIO
  /// reads (HEIC too) becomes an upright JPEG without tags, and the original is
  /// deleted. Throws `Format` for a PDF or picture over its limit and for what is
  /// no picture. Blocks (ImageIO): never on the main thread. The caller deletes the
  /// folder, also after an error.
  static func readableSheet(_ file: URL) throws -> URL {
    // By what it holds, as the engine does: ImageIO would draw a PDF.
    if try isPDF(file) {
      guard try size(of: file) <= maxSheetBytes else {
        throw MemloreError.Format(msg: "This file is too large for a recovery sheet")
      }
      return file
    }
    guard try size(of: file) <= maxPictureBytes else { throw unreadable() }
    let jpeg = file.deletingLastPathComponent().appendingPathComponent("sheet.jpg")
    try autoreleasepool {
      let image = try sheetImage(file)
      for quality in sheetQualities {
        try writeJPEG(image, quality: quality, to: jpeg)
        if try size(of: jpeg) <= maxSheetBytes { return }
      }
      throw unreadable()
    }
    delete(file)
    return jpeg
  }

  private static func isPDF(_ file: URL) throws -> Bool {
    do {
      let handle = try FileHandle(forReadingFrom: file)
      defer { try? handle.close() }
      return try handle.read(upToCount: 5) == Data("%PDF-".utf8)
    } catch {
      throw notRead(error)
    }
  }

  private static func size(of file: URL) throws -> Int {
    do {
      // Not `resourceValues`: a URL keeps those, and the JPEG can be written twice.
      let attributes = try FileManager.default.attributesOfItem(atPath: file.path)
      return (attributes[.size] as? NSNumber)?.intValue ?? 0
    } catch {
      throw notRead(error)
    }
  }

  private static func sheetImage(_ file: URL) throws -> CGImage {
    let sourceOptions = [kCGImageSourceShouldCache: false] as CFDictionary
    let decodeOptions =
      [
        // Not the small thumbnail embedded in the file.
        kCGImageSourceCreateThumbnailFromImageAlways: true,
        kCGImageSourceCreateThumbnailWithTransform: true,
        kCGImageSourceThumbnailMaxPixelSize: sheetMaxEdge,
      ] as CFDictionary
    guard let source = CGImageSourceCreateWithURL(file as CFURL, sourceOptions),
      CGImageSourceGetCount(source) > 0
    else { throw unreadable() }
    let index = CGImageSourceGetPrimaryImageIndex(source)
    guard pixelCount(source, index, sourceOptions) <= maxPicturePixels,
      let image = CGImageSourceCreateThumbnailAtIndex(source, index, decodeOptions)
    else { throw unreadable() }
    return image
  }

  /// From the file's header, without a decode; infinite when it does not say. A
  /// `Double`: the numbers are the file's own and could overflow an `Int`.
  private static func pixelCount(
    _ source: CGImageSource, _ index: Int, _ options: CFDictionary
  ) -> Double {
    guard
      let properties = CGImageSourceCopyPropertiesAtIndex(source, index, options)
        as? [CFString: Any],
      let width = properties[kCGImagePropertyPixelWidth] as? NSNumber,
      let height = properties[kCGImagePropertyPixelHeight] as? NSNumber
    else { return .infinity }
    return width.doubleValue * height.doubleValue
  }

  private static func writeJPEG(_ image: CGImage, quality: Double, to file: URL) throws {
    let options =
      [
        kCGImageDestinationLossyCompressionQuality: quality,
        // JPEG has no transparency.
        kCGImageDestinationBackgroundColor: CGColor(gray: 1, alpha: 1),
      ] as CFDictionary
    guard
      let destination = CGImageDestinationCreateWithURL(
        file as CFURL, UTType.jpeg.identifier as CFString, 1, nil)
    else { throw notWritten() }
    CGImageDestinationAddImage(destination, image, options)
    guard CGImageDestinationFinalize(destination) else { throw notWritten() }
  }

  private static func unreadable() -> MemloreError {
    .Format(msg: "This picture cannot be read")
  }

  private static func notRead(_ error: Error) -> MemloreError {
    .Io(msg: "The picked file could not be read (\(errorCode(error)))")
  }

  private static func notWritten() -> MemloreError {
    .Io(msg: "The picture could not be converted")
  }
}
