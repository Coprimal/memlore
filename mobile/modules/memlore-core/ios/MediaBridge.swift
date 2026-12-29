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

/// `InlineMedia` in `index.ts`.
struct InlineMediaRecord: Record {
  @Field var mediaId: String = ""
  /// `image` | `video` | `audio`.
  @Field var node: String = ""
  @Field var line: Int = 0
  @Field var width: Int? = nil
  @Field var height: Int? = nil

  init() {}

  init(_ media: InlineMediaFfi) {
    mediaId = media.mediaId
    node = media.node
    line = Int(media.line)
    width = media.width.map { Int(clamping: $0) }
    height = media.height.map { Int(clamping: $0) }
    // A video has no stored size: its poster has its shape.
    if width == nil || height == nil, let path = media.thumbnailPath,
      let size = MediaBridge.pixelSize(at: path)
    {
      width = size.width
      height = size.height
    }
  }
}

/// `EntryThumb` in `index.ts`.
struct EntryThumbRecord: Record {
  @Field var entryId: String = ""
  @Field var mediaId: String = ""

  init() {}

  init(_ thumb: EntryThumbFfi) {
    entryId = thumb.entryId
    mediaId = thumb.mediaId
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
  /// The same for a list thumbnail: a 56 pt square at 3x covered by a 16:9 picture.
  private static let listMaxEdge = 300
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
    result.dataUrl = dataUrl(picture)
    result.width = picture.width
    result.height = picture.height
    NSLog(
      "[MediaBridge] preview (%@): %ld x %ld, %ld bytes in %.0f ms", result.source, picture.width,
      picture.height, picture.jpeg.count, Date().timeIntervalSince(started) * 1000)
    return result
  }

  /// A small picture of an image or a video for a list row, only from the
  /// files on this device: the list never fetches anything. The thumbnail
  /// first, since it decodes much faster than an original.
  static func localThumbnail(_ mediaId: String, engine: MemloreEngine) throws -> MediaPreviewRecord {
    let media = try engine.mediaPreview(mediaId: mediaId)
    let result = MediaPreviewRecord()
    result.kind = kind(ofType: media.fileType)
    guard result.kind == "image" || result.kind == "video" else { return result }
    let original = result.kind == "image" ? media.filePath : nil
    for (source, path) in [("thumbnail", media.thumbnailPath), ("file", original)] {
      guard let path, let picture = picture(at: path, within: listMaxEdge) else { continue }
      result.source = source
      result.dataUrl = dataUrl(picture)
      result.width = picture.width
      result.height = picture.height
      break
    }
    return result
  }

  /// The size of the image at `path`, from its header only.
  static func pixelSize(at path: String) -> (width: Int, height: Int)? {
    let options = [kCGImageSourceShouldCache: false] as CFDictionary
    guard let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, options),
      let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, options) as? [CFString: Any],
      let width = properties[kCGImagePropertyPixelWidth] as? Int,
      let height = properties[kCGImagePropertyPixelHeight] as? Int
    else { return nil }
    return (width, height)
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

  private static func dataUrl(_ picture: Picture) -> String {
    "data:image/jpeg;base64,\(picture.jpeg.base64EncodedString())"
  }

  /// Decodes the image at `path`, upright and at most `longestEdge` long, and
  /// encodes it as JPEG. Nil when it is gone or is no image. A thumbnail goes
  /// through it too, so another device's bytes never reach the editor as is.
  private static func picture(at path: String, within longestEdge: Int = maxEdge) -> Picture? {
    let sourceOptions = [kCGImageSourceShouldCache: false] as CFDictionary
    let decodeOptions =
      [
        // Not the small thumbnail embedded in the file.
        kCGImageSourceCreateThumbnailFromImageAlways: true,
        kCGImageSourceCreateThumbnailWithTransform: true,
        kCGImageSourceThumbnailMaxPixelSize: longestEdge,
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
