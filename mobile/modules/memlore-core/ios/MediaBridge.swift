import ExpoModulesCore
import Foundation
import ImageIO
import UniformTypeIdentifiers

/// `EntryMedia` in `index.ts`.
struct EntryMediaRecord: Record {
  @Field var id: String = ""
  @Field var fileName: String = ""
  /// MIME type.
  @Field var fileType: String = ""
  /// `inline` or `attached`.
  @Field var insertionMode: String = ""
  @Field var width: Int? = nil
  @Field var height: Int? = nil
  @Field var durationSeconds: Double? = nil
  /// Bytes.
  @Field var fileSize: Int? = nil
  @Field var hasLocalFile: Bool = false

  init() {}

  init(_ media: EntryMediaFfi) {
    id = media.id
    fileName = media.fileName
    fileType = media.fileType
    insertionMode = media.insertionMode
    width = media.width.map { Int(clamping: $0) }
    height = media.height.map { Int(clamping: $0) }
    durationSeconds = media.durationSeconds
    fileSize = media.fileSize.map { Int(clamping: $0) }
    hasLocalFile = media.hasLocalFile
  }
}

/// `MediaPreview` in `index.ts`.
struct MediaPreviewRecord: Record {
  @Field var dataUrl: String? = nil
  /// `file` | `thumbnail` | `none`.
  @Field var source: String = "none"
  /// `image` | `video` | `audio` | `file`.
  @Field var kind: String = "file"
  /// Pixels of the picture in `dataUrl`; nil without one (the FFI's preview
  /// has no row size: JS has it in `EntryMedia`).
  @Field var width: Int? = nil
  @Field var height: Int? = nil

  init() {}

  /// Turns it into "no picture".
  func removePicture() {
    dataUrl = nil
    source = "none"
    width = nil
    height = nil
  }
}

/// What Swift refuses itself; `toException` maps it like a `MemloreError`.
enum MediaError: Error {
  /// QuickLook must not open a file of this extension.
  case notPreviewable
  case noPresenter
}

/// Pictures and files of media items. Every call blocks (ImageIO, and Rust
/// waiting for iCloud or the network): only on `previewQueue` or `openQueue`,
/// never on `engineQueue`. File names, MIME types, extensions and bytes come from
/// another device. Logs hold sizes and durations only, never a path, a media
/// id or a file name.
enum MediaBridge {
  /// Longest edge of a picture for the editor, in pixels.
  private static let maxEdge = 1280
  private static let jpegQuality = 0.8

  /// The extensions QuickLook may open: it picks its renderer from the
  /// extension, which another device chose.
  private static let openableExtensions: Set<String> = [
    "jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "mp4", "mov", "m4v", "m4a", "mp3", "wav",
    "aac", "pdf",
  ]

  private struct Picture {
    let jpeg: Data
    let width: Int
    let height: Int
  }

  /// The picture of one media item: an image's original when it is here,
  /// else the thumbnail, fetched when it is not (never for audio, which has
  /// none in the cloud). A file that is gone or does not decode, and a
  /// thumbnail that cannot be fetched now, are "no picture", not an error.
  static func preview(_ mediaId: String, engine: MemloreEngine) throws -> MediaPreviewRecord {
    let started = Date()
    let media = try engine.mediaPreview(mediaId: mediaId)
    let result = MediaPreviewRecord()
    result.kind = kind(ofType: media.fileType)
    guard result.kind != "file" else { return result }

    var picture: Picture?
    if result.kind == "image", let path = media.filePath {
      picture = self.picture(at: path)
      result.source = "file"
    }
    var thumbnail = media.thumbnailPath
    if picture == nil, thumbnail == nil, result.kind != "audio" {
      thumbnail = try fetchThumbnail(mediaId, engine)
    }
    if picture == nil, let path = thumbnail {
      picture = self.picture(at: path)
      result.source = "thumbnail"
    }
    guard let picture else {
      result.source = "none"
      return result
    }
    result.dataUrl = "data:image/jpeg;base64,\(picture.jpeg.base64EncodedString())"
    result.width = picture.width
    result.height = picture.height
    NSLog(
      "[MediaBridge] preview (%@): %ld x %ld, %ld bytes in %.0f ms", result.source, picture.width,
      picture.height, picture.jpeg.count, Date().timeIntervalSince(started) * 1000)
    return result
  }

  /// The full file, fetched when it is not here, if QuickLook may open it. A
  /// type it may not open is refused before any fetch, but only once the
  /// entry's gate has passed: a hidden item never answers "not previewable".
  static func openableFile(_ mediaId: String, engine: MemloreEngine) throws -> MediaFileFfi {
    let media = try engine.mediaPreview(mediaId: mediaId)
    guard media.filePath != nil || openableExtensions.contains(media.cacheExtension) else {
      throw MediaError.notPreviewable
    }
    let file = try engine.fetchMediaFile(mediaId: mediaId)
    let fileExtension = URL(fileURLWithPath: file.path).pathExtension.lowercased()
    guard openableExtensions.contains(fileExtension) else { throw MediaError.notPreviewable }
    // A file over the cache limit can be evicted as soon as it is stored.
    guard FileManager.default.fileExists(atPath: file.path) else {
      throw MemloreError.MediaUnavailable
    }
    return file
  }

  /// SVG counts as a plain file: it is never rendered.
  private static func kind(ofType fileType: String) -> String {
    let type = fileType.lowercased()
    if type.hasPrefix("image/svg") { return "file" }
    for kind in ["image", "video", "audio"] where type.hasPrefix("\(kind)/") { return kind }
    return "file"
  }

  /// Nil when the cloud has no thumbnail or it cannot be fetched now.
  private static func fetchThumbnail(_ mediaId: String, _ engine: MemloreEngine) throws -> String? {
    do {
      return try engine.fetchMediaThumbnail(mediaId: mediaId)
    } catch MemloreError.MediaUnavailable {
      return nil
    }
  }

  /// Decodes the image at `path`, upright and at most `maxEdge` long, and
  /// encodes it as JPEG. Nil when it is gone or is no image. A thumbnail goes
  /// through it too, so another device's bytes never reach the editor as is.
  private static func picture(at path: String) -> Picture? {
    let sourceOptions = [kCGImageSourceShouldCache: false] as CFDictionary
    let decodeOptions =
      [
        // Not the small thumbnail embedded in the file.
        kCGImageSourceCreateThumbnailFromImageAlways: true,
        kCGImageSourceCreateThumbnailWithTransform: true,
        kCGImageSourceThumbnailMaxPixelSize: maxEdge,
      ] as CFDictionary
    let encodeOptions =
      [
        kCGImageDestinationLossyCompressionQuality: jpegQuality,
        // JPEG has no transparency.
        kCGImageDestinationBackgroundColor: CGColor(gray: 1, alpha: 1),
      ] as CFDictionary
    let jpeg = NSMutableData()
    guard
      let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, sourceOptions),
      let image = CGImageSourceCreateThumbnailAtIndex(source, 0, decodeOptions),
      let destination = CGImageDestinationCreateWithData(
        jpeg, UTType.jpeg.identifier as CFString, 1, nil)
    else { return nil }
    CGImageDestinationAddImage(destination, image, encodeOptions)
    guard CGImageDestinationFinalize(destination) else { return nil }
    return Picture(jpeg: jpeg as Data, width: image.width, height: image.height)
  }
}
