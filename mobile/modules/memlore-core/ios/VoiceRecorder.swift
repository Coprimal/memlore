// Queue order, `engineQueue` -> the voice queue (`VoiceRecorder.queue`):
// - Only `engineQueue` ever waits for the voice queue, in one place (`take`) and at
//   most `stallLimit`: the system's audio can hang, and a lock must not hang with
//   it. Main and every other queue only `async` onto it.
// - No block on the voice queue ever waits for main or for `engineQueue`. What has
//   to run there is sent with `async` and comes back with another `async` (`start`
//   is such a chain), and events go out with `DispatchQueue.main.async`.
// So nobody can wait in a circle, and nobody waits for long.

import AVFoundation
import UIKit
import os

/// Why the microphone gives nothing. Not the system's error: its text can hold
/// the path of the file.
enum VoiceError: Error {
  case micDenied
  case micUnavailable
}

/// Keeps the screen on while anything holds it.
@MainActor
enum ScreenAwake {
  private static var holds = 0

  static func hold() {
    holds += 1
    UIApplication.shared.isIdleTimerDisabled = true
  }

  static func release() {
    holds = max(0, holds - 1)
    UIApplication.shared.isIdleTimerDisabled = holds > 0
  }
}

/// What JS hears about the memo (`VoiceMemoEvent` in `index.ts`).
struct VoiceMemoStatus: Sendable {
  enum Phase: String {
    case idle, starting, recording, paused, preview, saving
  }

  /// Why the memo is in this phase; nil when the user's own tap led there.
  enum Reason: String {
    case interrupted, away, capped, saved, lost
  }

  let phase: Phase
  /// Recorded so far; in `preview` the memo's length.
  let seconds: Double
  /// 0 to 1, 0 when not recording.
  let level: Double
  /// Only while the preview plays.
  let position: Double?
  let reason: Reason?
}

/// Records one voice memo at a time, plays it back and attaches it to its entry.
/// Process-wide, like the engine: a JS reload does not end a recording.
///
/// All state is confined to the serial `queue`; who may wait for whom is at the
/// top of this file.
///
/// The recording is decrypted audio, so it is in a folder of its own in the
/// app's `tmp`, closed while the device is locked, and wiped when the memo is
/// over, at a lock and at the engine's creation. Not in `MediaIngest`'s folder,
/// which is wiped after every attached photo. The file is no valid WAV until the
/// recorder has closed it: always `close()` before it is read or attached.
///
/// A lock attaches the memo first (`finishBeforeLock`). A memo that could not be
/// kept leaves a marker, which outlives the process, so that the user is told.
///
/// Logs hold whether the memo was attached, for a debugger its length and the time
/// that took, and that the audio system did not answer in time, nothing else.
final class VoiceRecorder: NSObject, @unchecked Sendable {
  static let shared = VoiceRecorder()

  /// What a lock does with an unsaved memo: attach it to its entry, or (false)
  /// delete it and tell the user that it is lost.
  static let keepsMemoAtLock = true

  /// Called once, on any thread, with why it failed or nil.
  typealias Done = (Error?) -> Void
  /// Queues the work on `engineQueue`, with the engine, and returns at once.
  typealias OnEngine = (@escaping (Result<MemloreEngine, Error>) -> Void) -> Void

  private typealias Phase = VoiceMemoStatus.Phase
  private typealias Reason = VoiceMemoStatus.Reason

  /// A closed file on its way into an entry.
  private struct Memo {
    let entryId: String
    let file: URL
    let seconds: Double
    /// Not once it is saved: an earlier memo was lost and nobody was told yet.
    let keepsMarker: Bool
  }

  /// What `engineQueue` has to know without waiting for `queue`.
  private struct Shared {
    /// Starts on their way to `queue`.
    var starts = 0
    /// A memo is there that nobody has taken yet.
    var live = false
    /// How often JS asked to stop or discard: a start that is still on
    /// `engineQueue` then is over.
    var stops = 0
    /// `engineQueue` gave up waiting for the memo. Until `endAbandoned` has run,
    /// nothing may start, be attached or be told.
    var abandoned = false
    /// What `take` waits for.
    var answer: Answer?
  }

  private enum Answer {
    case nothing
    case memo(Memo)
  }

  private static let stagingRoot = FileManager.default.temporaryDirectory
    .appendingPathComponent("memlore-voice", isDirectory: true)
  private static let protection: [FileAttributeKey: Any] = [
    .protectionKey: FileProtectionType.complete
  ]
  /// UserDefaults. Says only that a recording began and was neither saved nor
  /// discarded: no entry, name or time.
  private static let marker = "memlore.voice.unsaved"
  private static let log = Logger(subsystem: "app.memlore.mobile", category: "voice")
  /// A lock drops a shorter memo, and nobody is told.
  private static let shortestKept = 1.0
  private static let tickInterval: DispatchTimeInterval = .milliseconds(100)
  /// The level meter's zero, in dBFS.
  private static let quietest = -50.0
  /// How long a start waits for the app to become active again once the
  /// permission alert is answered.
  private static let activeTimeout: DispatchTimeInterval = .seconds(2)
  /// How long `engineQueue`, and so a lock, waits at most for the audio system to
  /// stop and close the file. The memo is lost then.
  private static let stallLimit: DispatchTimeInterval = .seconds(3)

  private let queue = DispatchQueue(label: "app.memlore.mobile.voice", qos: .userInitiated)
  private let shared = OSAllocatedUnfairLock(uncheckedState: Shared())

  /// Gets every status. Of the newest module instance.
  @MainActor var listener: ((VoiceMemoStatus) -> Void)?

  // Only on `queue`, from here to `init`.
  private var phase = Phase.idle
  private var reason: Reason?
  private var entryId: String?
  private var file: URL?
  private var seconds = 0.0
  private var level = 0.0
  private var maxSeconds = 0.0
  private var recorder: AVAudioRecorder?
  private var player: AVAudioPlayer?
  private var timer: DispatchSourceTimer?
  /// Tells a start that was cancelled from the one that runs now.
  private var attempt = 0
  /// The marker was set before this memo: see `Memo.keepsMarker`.
  private var keepsMarker = false
  /// Of the running start.
  private var started: Done?
  private var holdsScreen = false
  private var sessionActive = false
  /// What the app had set before `openSession`, until `closeSession`.
  private var sessionBefore:
    (
      category: AVAudioSession.Category, mode: AVAudioSession.Mode,
      options: AVAudioSession.CategoryOptions
    )?

  private override init() {
    super.init()
    let session = AVAudioSession.self
    observe(session.interruptionNotification) { recorder, info in
      guard info?[AVAudioSessionInterruptionTypeKey] as? UInt
        == AVAudioSession.InterruptionType.began.rawValue
      else { return }
      // It never goes on by itself when the interruption ends.
      recorder.pauseRecording(.interrupted)
      recorder.stopPlaying()
    }
    observe(session.routeChangeNotification) { recorder, info in
      recorder.pauseIfStopped()
      // The headphones are gone: not aloud through the speaker.
      if info?[AVAudioSessionRouteChangeReasonKey] as? UInt
        == AVAudioSession.RouteChangeReason.oldDeviceUnavailable.rawValue
      {
        recorder.stopPlaying()
      }
    }
    observe(session.mediaServicesWereResetNotification) { recorder, _ in recorder.servicesReset() }
  }

  /// `body` runs on `queue`.
  private func observe(
    _ name: Notification.Name, _ body: @escaping (VoiceRecorder, [AnyHashable: Any]?) -> Void
  ) {
    // Never removed: `shared` is never freed.
    NotificationCenter.default.addObserver(forName: name, object: nil, queue: nil) {
      [weak self] notification in
      guard let self else { return }
      self.queue.async { body(self, notification.userInfo) }
    }
  }

  // MARK: - Calls of the sheet

  /// Starts a memo for `entryId`, asking for the microphone when the user was
  /// never asked. A memo that is still there, of a screen that has gone, is first
  /// attached to its own entry, as at a lock. `done` comes once it records, or with `Locked`,
  /// `NotFound` or `SecondLockRequired` (the entry is not listed now),
  /// `MediaUnavailable` (the app is not active, or a lock, a stop or a discard
  /// ended the start), `VoiceError` (also while another start or an attach runs),
  /// or `Io`.
  ///
  /// It goes over `engineQueue` first (`startIfListed`): the locks run there too.
  ///
  /// The permission alert makes the app inactive, and its answer can come before
  /// the app is active again. So `pauseForInactive` leaves a start alone, and
  /// `checkAgain` decides, on main, once the app is active. From there the start
  /// is queued: an app that resigns active after the check queues its pause
  /// behind it. A trip to the background ends the start through
  /// `finishBeforeLock`, and changes `dismissalCount`.
  @MainActor
  func start(entryId: String, onEngine: @escaping OnEngine, _ done: @escaping Done) {
    do {
      try Self.checkActive()
    } catch {
      done(error)
      return
    }
    let dismissals = DeviceSecurity.dismissalCount
    let stops = shared.withLockUnchecked { $0.stops }
    onEngine { self.startIfListed(entryId, dismissals, stops, $0, onEngine, done) }
  }

  func pause(_ done: @escaping Done) {
    run(done) { self.pauseRecording(nil) }
  }

  @MainActor
  func resume(_ done: @escaping Done) {
    runActive(done) {
      guard self.phase == .paused, let recorder = self.recorder else { return }
      do {
        try self.openSession(.record)
        try self.checkNotAbandoned()
      } catch {
        throw VoiceError.micUnavailable
      }
      guard recorder.record() else { throw VoiceError.micUnavailable }
      self.beginTicking()
      self.holdScreen(true)
      self.enter(.recording)
    }
  }

  /// Closes the file: the memo can be played, saved or discarded. Ends a start
  /// too, as the screen that asked for it may be gone.
  func stop(_ done: @escaping Done) {
    endQueuedStarts()
    run(done) {
      if self.phase == .starting { self.end() }
      self.stopRecording(nil)
    }
  }

  @MainActor
  func play(_ done: @escaping Done) {
    runActive(done) {
      guard self.phase == .preview, let file = self.file, self.player?.isPlaying != true
      else { return }
      do {
        try self.openSession(.playback)
        try self.checkNotAbandoned()
        let player = try self.player ?? AVAudioPlayer(contentsOf: file)
        self.player = player
        guard player.play() else { throw MemloreError.MediaUnavailable }
      } catch {
        self.player = nil
        self.closeSession()
        throw MemloreError.MediaUnavailable
      }
      self.beginTicking()
      self.send()
    }
  }

  func pausePlayback(_ done: @escaping Done) {
    run(done) { self.stopPlaying() }
  }

  /// Attaches the memo to the entry it was started for, whoever asks, after
  /// stopping it when it still records. Call on `engineQueue`: a lock right after
  /// the tap waits for it. An error leaves the memo in `preview`, but for
  /// `NotFound`, `SecondLockRequired` and `Locked`: its entry is not listed any
  /// more, so nobody may hear it again, and it is lost. `MediaUnavailable` when
  /// there is none, or when the audio system does not answer in time (the memo is
  /// lost then, as at a lock).
  func save(_ engine: MemloreEngine) throws -> EntryMediaFfi {
    let memo = take {
      switch self.phase {
      case .idle, .saving:
        return nil
      case .starting:
        self.end()
        return nil
      case .recording, .paused:
        guard self.close() else {
          self.endUnreadable()
          return nil
        }
      case .preview:
        self.close()
      }
      return self.takeMemo()
    }
    guard let memo else { throw MemloreError.MediaUnavailable }
    do {
      let media = try Self.attach(memo, engine)
      finish(memo, .saved)
      return media
    } catch {
      switch error {
      case MemloreError.NotFound, MemloreError.SecondLockRequired, MemloreError.Locked:
        finish(memo, .lost)
      default:
        // Now: a lock that comes next has to wait for the block.
        shared.withLockUnchecked { $0.live = true }
        queue.async {
          guard self.phase == .saving else { return }
          self.enter(.preview, self.reason)
          self.closeSession()
        }
      }
      throw error
    }
  }

  /// Deletes the memo, or ends its start. One that is being attached stays.
  func discard(_ done: @escaping Done) {
    endQueuedStarts()
    run(done) {
      switch self.phase {
      case .idle, .saving: return
      case .starting: break
      case .recording, .paused, .preview: self.settleMarker()
      }
      self.end()
    }
  }

  func status(_ done: @escaping (VoiceMemoStatus) -> Void) {
    queue.async { done(self.current) }
  }

  /// The entry of the memo that is not `idle`. For JS only, never for a log.
  func entry(_ done: @escaping (String?) -> Void) {
    queue.async { done(self.phase == .idle ? nil : self.entryId) }
  }

  // MARK: - Calls of the app's lifecycle and locks

  /// The app resigns active: for Control Center, Siri or an alert, or on its way
  /// to the background, where `finishBeforeLock` follows. A start is left alone,
  /// see `start`.
  func pauseForInactive() {
    queue.async {
      self.pauseRecording(.away)
      self.stopPlaying()
    }
  }

  /// Attaches an unsaved memo while its entry can still be written. Call on
  /// `engineQueue`, before every engine call that locks the vault or hides
  /// entries. Returns at once when there is no memo, and after `stallLimit` when
  /// the audio system hangs: the memo is lost then. When the attach fails the
  /// marker stays. Nothing is staged afterwards.
  func finishBeforeLock(_ engine: MemloreEngine) {
    finishMemo(nil, engine)
  }

  /// After a lock: nothing may be recorded or staged any more. What
  /// `finishBeforeLock` did not get to is lost; its marker stays and tells so
  /// after the unlock. Does not wait. Called on `engineQueue` after the lock, and
  /// once more on main when the vault counts as locked: a start that main still
  /// let through in between ends then, and any later one is refused.
  func drop() {
    queue.async {
      if self.phase == .idle {
        Self.wipeStaging()
      } else {
        self.end()
      }
    }
  }

  /// The user knows, or there is no journal left to tell about. Any thread.
  static func clearMarker() {
    UserDefaults.standard.removeObject(forKey: marker)
  }

  /// True once after a memo was lost, also by a process that was ended. False
  /// while the vault is locked: the marker waits for the unlock.
  @MainActor
  func takeLost(_ done: @escaping (Bool) -> Void) {
    guard DeviceSecurity.vaultUnlocked else {
      done(false)
      return
    }
    queue.async {
      switch self.phase {
      case .idle, .starting:
        let lost = Self.isMarked
        if lost { Self.clearMarker() }
        done(lost)
      // The marker is that of the memo at hand.
      case .recording, .paused, .preview, .saving:
        done(false)
      }
    }
  }

  private static var isMarked: Bool { UserDefaults.standard.bool(forKey: marker) }

  /// Deletes every staged file. Only on `queue`, or while nobody else can use one:
  /// at the engine's creation, once a memo is attached and once it is abandoned.
  static func wipeStaging() {
    guard FileManager.default.fileExists(atPath: stagingRoot.path) else { return }
    try? FileManager.default.removeItem(at: stagingRoot)
  }

  // MARK: - The hand-over to the engine queue

  private var isAbandoned: Bool { shared.withLockUnchecked { $0.abandoned } }

  /// The one wait for `queue`. Call on `engineQueue`. `body` runs on `queue` and
  /// gives the closed memo to attach, or nil. The wait is over after `stallLimit`,
  /// whether the audio system hangs in `body` or in a block before it: the memo is
  /// then abandoned, and `endAbandoned` cleans up when the system answers after all.
  /// The answer and the giving up exclude each other, so a memo is attached once
  /// or never. Until the clean-up nobody waits again.
  private func take(_ body: @escaping () -> Memo?) -> Memo? {
    let waits = shared.withLockUnchecked { shared in
      shared.answer = nil
      return !shared.abandoned && (shared.live || shared.starts > 0)
    }
    guard waits else { return nil }
    let answered = DispatchSemaphore(value: 0)
    queue.async {
      let memo = self.isAbandoned ? nil : body()
      let inTime = self.shared.withLockUnchecked { shared in
        guard !shared.abandoned else { return false }
        shared.answer = memo.map { .memo($0) } ?? .nothing
        return true
      }
      if !inTime { self.endAbandoned() }
      answered.signal()
    }
    _ = answered.wait(timeout: .now() + Self.stallLimit)
    let answer = shared.withLockUnchecked { shared in
      if shared.answer == nil { shared.abandoned = true }
      return shared.answer
    }
    switch answer {
    case .memo(let memo): return memo
    case .nothing: return nil
    case nil:
      Self.log.error("the audio system did not answer in time")
      // The open file goes too; the recorder keeps nothing but its handle.
      Self.wipeStaging()
      return nil
    }
  }

  /// The audio system answered after `engineQueue` gave up, perhaps behind a
  /// lock: the memo goes nowhere, and its marker stays. JS hears only how it ended.
  private func endAbandoned() {
    let wasMemo: Bool
    switch phase {
    case .idle, .starting: wasMemo = false
    case .recording, .paused, .preview, .saving: wasMemo = true
    }
    end(wasMemo ? .lost : nil)
    shared.withLockUnchecked { $0.abandoned = false }
    send()
  }

  /// Attaches the unsaved memo, or with `only` the memo of that attempt and no
  /// other. Call on `engineQueue`.
  private func finishMemo(_ only: Int?, _ engine: MemloreEngine) {
    let memo = take {
      if let only, only != self.attempt { return nil }
      switch self.phase {
      // `saving` is over before `engineQueue` gets here.
      case .idle, .saving:
        return nil
      case .starting:
        self.end()
        return nil
      case .recording, .paused, .preview:
        self.close()
        if self.seconds < Self.shortestKept {
          self.settleMarker()
          self.end()
          return nil
        }
        return self.takeMemo()
      }
    }
    guard let memo else { return }
    let kept = Self.keepsMemoAtLock && (try? Self.attach(memo, engine)) != nil
    finish(memo, kept ? .saved : .lost)
  }

  /// After the attach, on `engineQueue`: a lock that follows waits for nothing
  /// more. The phase is still `saving`, so the folder is nobody else's.
  private func finish(_ memo: Memo, _ reason: Reason) {
    if reason == .saved, !memo.keepsMarker { Self.clearMarker() }
    Self.wipeStaging()
    queue.async {
      if self.phase == .saving { self.end(reason) }
    }
  }

  // MARK: - Start

  /// The sheet's calls need an open vault and an active app.
  @MainActor
  private static func checkActive() throws {
    guard DeviceSecurity.vaultUnlocked else { throw MemloreError.Locked }
    guard UIApplication.shared.applicationState == .active else {
      throw MemloreError.MediaUnavailable
    }
  }

  /// A stop or a discard ends the starts that came before it. One that is still on
  /// `engineQueue` finds out in `beginStart`. Call before the block that ends the
  /// running one is queued, so that no start slips in between.
  private func endQueuedStarts() {
    shared.withLockUnchecked { $0.stops += 1 }
  }

  /// Passes a start on when the lock session lists its entry, else `done` gets the
  /// engine's refusal. Only on `engineQueue`, where every lock and hide runs too:
  /// one that ran before makes the engine refuse, and one that comes later finds
  /// the start in `take`, as `queueStart` has counted it when this returns.
  /// `onEngine` is nil once it has dealt with the memo left behind.
  private func startIfListed(
    _ entryId: String, _ dismissals: Int, _ stops: Int,
    _ engine: Result<MemloreEngine, Error>, _ onEngine: OnEngine?, _ done: @escaping Done
  ) {
    do {
      // The cheapest read behind the gate of `getEntry`.
      _ = try engine.get().listEntryMedia(entryId: entryId)
    } catch {
      done(error)
      return
    }
    queueStart(entryId, dismissals, stops, onEngine, done)
  }

  /// Only from `startIfListed`.
  private func queueStart(
    _ entryId: String, _ dismissals: Int, _ stops: Int, _ onEngine: OnEngine?,
    _ done: @escaping Done
  ) {
    let refused = shared.withLockUnchecked { shared in
      if !shared.abandoned { shared.starts += 1 }
      return shared.abandoned
    }
    if refused {
      done(VoiceError.micUnavailable)
      return
    }
    queue.async {
      self.beginStart(entryId, dismissals, stops, onEngine, done)
      // Last: a lock has to find the start here or in `live`.
      self.shared.withLockUnchecked { $0.starts -= 1 }
    }
  }

  private func beginStart(
    _ entryId: String, _ dismissals: Int, _ stops: Int, _ onEngine: OnEngine?,
    _ done: @escaping Done
  ) {
    guard shared.withLockUnchecked({ $0.stops }) == stops else {
      done(MemloreError.MediaUnavailable)
      return
    }
    switch phase {
    case .idle where !isAbandoned:
      break
    case .recording, .paused, .preview:
      guard let onEngine else { fallthrough }
      // This one only: another start may come first.
      let leftover = attempt
      onEngine { engine in
        if let engine = try? engine.get() { self.finishMemo(leftover, engine) }
        // Asked again: a lock or hide can have come first.
        self.startIfListed(entryId, dismissals, stops, engine, nil, done)
      }
      return
    default:
      done(VoiceError.micUnavailable)
      return
    }
    attempt += 1
    let attempt = self.attempt
    self.entryId = entryId
    started = done
    enter(.starting)
    switch AVAudioApplication.shared.recordPermission {
    case .granted:
      askMain(attempt, dismissals)
    case .undetermined:
      AVAudioApplication.requestRecordPermission { granted in
        self.queue.async {
          guard self.isStarting(attempt) else { return }
          if granted {
            self.askMain(attempt, dismissals)
          } else {
            self.end(startError: VoiceError.micDenied)
          }
        }
      }
    default:
      end(startError: VoiceError.micDenied)
    }
  }

  private func isStarting(_ attempt: Int) -> Bool {
    phase == .starting && self.attempt == attempt
  }

  private func askMain(_ attempt: Int, _ dismissals: Int) {
    DispatchQueue.main.async {
      MainActor.assumeIsolated {
        self.checkAgain(attempt, dismissals, until: .now() + Self.activeTimeout)
      }
    }
  }

  /// All that `start` checked, and that nothing was locked or hidden since.
  @MainActor
  private func checkAgain(_ attempt: Int, _ dismissals: Int, until deadline: DispatchTime) {
    if DeviceSecurity.vaultUnlocked, DeviceSecurity.dismissalCount == dismissals,
      UIApplication.shared.applicationState == .inactive, DispatchTime.now() < deadline
    {
      DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(50)) {
        MainActor.assumeIsolated { self.checkAgain(attempt, dismissals, until: deadline) }
      }
      return
    }
    var refusal: Error?
    do {
      try Self.checkActive()
      guard DeviceSecurity.dismissalCount == dismissals else {
        throw MemloreError.MediaUnavailable
      }
    } catch {
      refusal = error
    }
    queue.async {
      guard self.isStarting(attempt) else { return }
      if let refusal {
        self.end(startError: refusal)
      } else {
        self.beginRecording()
      }
    }
  }

  private func beginRecording() {
    do {
      let limits = voiceMemoLimits()
      maxSeconds = Double(limits.maxSeconds)
      let file = try Self.makeStagingFolder().appendingPathComponent("memo.wav")
      self.file = file
      try openSession(.record)
      try checkNotAbandoned()
      let recorder = try AVAudioRecorder(
        url: file,
        settings: [
          AVFormatIDKey: Int(kAudioFormatLinearPCM),
          AVSampleRateKey: Double(limits.sampleRate),
          AVNumberOfChannelsKey: 1,
          AVLinearPCMBitDepthKey: 16,
          AVLinearPCMIsBigEndianKey: false,
          AVLinearPCMIsFloatKey: false,
        ])
      recorder.delegate = self
      recorder.isMeteringEnabled = true
      self.recorder = recorder
      // It makes the file, which need not have the folder's class.
      guard recorder.prepareToRecord() else { throw VoiceError.micUnavailable }
      try checkNotAbandoned()
      try FileManager.default.setAttributes(Self.protection, ofItemAtPath: file.path)
      guard recorder.record() else { throw VoiceError.micUnavailable }
      try checkNotAbandoned()
    } catch {
      end(startError: error is MemloreError ? error : VoiceError.micUnavailable)
      return
    }
    keepsMarker = Self.isMarked
    UserDefaults.standard.set(true, forKey: Self.marker)
    beginTicking()
    holdScreen(true)
    enter(.recording)
    let started = self.started
    self.started = nil
    started?(nil)
  }

  /// After a call that can hang: a lock may have gone on without it.
  private func checkNotAbandoned() throws {
    if isAbandoned { throw VoiceError.micUnavailable }
  }

  private static func makeStagingFolder() throws -> URL {
    let folder = stagingRoot.appendingPathComponent(UUID().uuidString, isDirectory: true)
    do {
      // The root on its own: `createDirectory` need not protect a parent it makes.
      for url in [stagingRoot, folder] {
        try FileManager.default.createDirectory(
          at: url, withIntermediateDirectories: true, attributes: protection)
      }
    } catch {
      // Not the system's text: it can hold a path.
      throw MemloreError.Io(msg: "The recording folder could not be made (\(errorCode(error)))")
    }
    return folder
  }

  // MARK: - On the queue

  private func run(_ done: @escaping Done, _ body: @escaping () throws -> Void) {
    queue.async {
      do {
        try body()
        done(nil)
      } catch {
        done(error)
      }
    }
  }

  /// For what makes or takes sound. Checked on main: an app that resigns active
  /// after it queues its pause behind `body`.
  @MainActor
  private func runActive(_ done: @escaping Done, _ body: @escaping () throws -> Void) {
    do {
      try Self.checkActive()
    } catch {
      done(error)
      return
    }
    run(done, body)
  }

  private func pauseRecording(_ reason: Reason?) {
    guard phase == .recording, let recorder else { return }
    // Before the pause: the recorder's clock is only valid while it records.
    readClock(recorder)
    recorder.pause()
    endTicking()
    holdScreen(false)
    enter(.paused, reason)
  }

  /// The system stopped the recorder without an interruption.
  private func pauseIfStopped() {
    if phase == .recording, recorder?.isRecording != true { pauseRecording(.interrupted) }
  }

  /// Into the preview, or to the end when the file does not read.
  private func stopRecording(_ reason: Reason?) {
    guard phase == .recording || phase == .paused else { return }
    if close() {
      enter(.preview, reason)
      closeSession()
    } else {
      endUnreadable()
    }
  }

  private func endUnreadable() {
    if seconds < Self.shortestKept {
      // Stopped before the first sample.
      settleMarker()
      end()
    } else {
      end(.lost)
    }
  }

  /// This memo is nothing to tell about.
  private func settleMarker() {
    if !keepsMarker { Self.clearMarker() }
  }

  private func stopPlaying() {
    guard phase == .preview, let player, timer != nil else { return }
    player.pause()
    endTicking()
    send()
    closeSession()
  }

  /// The recorder and the player died with the audio server.
  private func servicesReset() {
    sessionActive = false
    stopRecording(.interrupted)
    if phase == .preview, player != nil {
      player = nil
      endTicking()
      send()
      closeSession()
    }
  }

  /// Ends the recorder, which closes its file, and the player. `seconds` is then
  /// the length of the file, when that reads; returns whether it does.
  @discardableResult
  private func close() -> Bool {
    endTicking()
    holdScreen(false)
    player?.stop()
    player = nil
    if let recorder {
      readClock(recorder)
      recorder.delegate = nil
      recorder.stop()
      self.recorder = nil
    }
    guard let file, let length = Self.length(of: file) else { return false }
    seconds = length
    return true
  }

  /// Nil for a file that does not read or holds no sound.
  private static func length(of file: URL) -> Double? {
    guard let audio = try? AVAudioFile(forReading: file), audio.length > 0 else { return nil }
    return Double(audio.length) / audio.fileFormat.sampleRate
  }

  /// The closed memo, for `attach`. The phase keeps everyone else off it.
  private func takeMemo() -> Memo? {
    guard let entryId, let file else { return nil }
    enter(.saving, reason)
    return Memo(entryId: entryId, file: file, seconds: seconds, keepsMarker: keepsMarker)
  }

  /// On `engineQueue`, never on `queue`.
  private static func attach(_ memo: Memo, _ engine: MemloreEngine) throws -> EntryMediaFfi {
    let begin = DispatchTime.now().uptimeNanoseconds
    let result = Result {
      try engine.attachAudioMemo(entryId: memo.entryId, sourcePath: memo.file.path)
    }
    let milliseconds = (DispatchTime.now().uptimeNanoseconds - begin) / NSEC_PER_MSEC
    let outcome: String
    switch result {
    case .success: outcome = "attached"
    case .failure: outcome = "not attached"
    }
    log.notice("memo \(outcome, privacy: .public)")
    log.debug("memo: \(memo.seconds, format: .fixed(precision: 1)) s, \(milliseconds) ms")
    return try result.get()
  }

  /// The one way back to `idle`, from every phase: nothing runs and nothing is
  /// staged afterwards. A start that is not done yet gets `startError`. The
  /// marker is the caller's.
  private func end(
    _ reason: Reason? = nil, startError: Error = MemloreError.MediaUnavailable
  ) {
    close()
    Self.wipeStaging()
    file = nil
    entryId = nil
    seconds = 0
    let started = self.started
    self.started = nil
    enter(.idle, reason)
    started?(startError)
    closeSession()
  }

  // MARK: - Session, clock and events

  private func openSession(_ category: AVAudioSession.Category) throws {
    let session = AVAudioSession.sharedInstance()
    if sessionBefore == nil {
      sessionBefore = (session.category, session.mode, session.categoryOptions)
    }
    try session.setCategory(category, mode: .default)
    try session.setActive(true)
    sessionActive = true
  }

  /// What played before goes on, and the app's session is as `openSession` found
  /// it. Nothing when the session is not ours: the media viewer plays too.
  private func closeSession() {
    let session = AVAudioSession.sharedInstance()
    if sessionActive {
      sessionActive = false
      try? session.setActive(false, options: .notifyOthersOnDeactivation)
    }
    // Also after an `openSession` that failed halfway, or a reset.
    if let before = sessionBefore {
      sessionBefore = nil
      try? session.setCategory(before.category, mode: before.mode, options: before.options)
    }
  }

  private func beginTicking() {
    guard timer == nil else { return }
    let timer = DispatchSource.makeTimerSource(queue: queue)
    timer.schedule(deadline: .now() + Self.tickInterval, repeating: Self.tickInterval)
    timer.setEventHandler { [weak self] in self?.tick() }
    self.timer = timer
    timer.resume()
  }

  private func endTicking() {
    timer?.cancel()
    timer = nil
    level = 0
  }

  private func tick() {
    switch phase {
    case .recording:
      pauseIfStopped()
      guard phase == .recording, let recorder else { return }
      readClock(recorder)
      if seconds >= maxSeconds {
        stopRecording(.capped)
        return
      }
      recorder.updateMeters()
      let power = Double(recorder.averagePower(forChannel: 0))
      level = min(1, max(0, 1 - power / Self.quietest))
      send()
    case .preview:
      // It has played to its end, or the system stopped it.
      if player?.isPlaying == true { send() } else { stopPlaying() }
    case .idle, .starting, .paused, .saving:
      break
    }
  }

  /// Never back: the clock reads 0 once the recorder has stopped.
  private func readClock(_ recorder: AVAudioRecorder) {
    seconds = max(seconds, recorder.currentTime)
  }

  private func holdScreen(_ hold: Bool) {
    guard holdsScreen != hold else { return }
    holdsScreen = hold
    DispatchQueue.main.async {
      MainActor.assumeIsolated {
        if hold { ScreenAwake.hold() } else { ScreenAwake.release() }
      }
    }
  }

  private func enter(_ phase: Phase, _ reason: Reason? = nil) {
    self.phase = phase
    self.reason = reason
    let live = phase != .idle && phase != .saving
    shared.withLockUnchecked { $0.live = live }
    send()
  }

  /// The reason stays as long as the phase: JS asks after a time in the
  /// background, where events can get lost.
  private var current: VoiceMemoStatus {
    VoiceMemoStatus(
      phase: phase, seconds: seconds, level: level,
      position: player.flatMap { $0.isPlaying ? $0.currentTime : nil }, reason: reason)
  }

  private func send() {
    guard !isAbandoned else { return }
    let status = current
    DispatchQueue.main.async {
      MainActor.assumeIsolated { self.listener?(status) }
    }
  }
}

extension VoiceRecorder: AVAudioRecorderDelegate {
  /// Only when the recorder ends by itself (a full disk): `close` takes the
  /// delegate off first. What it has written can still be kept.
  func audioRecorderDidFinishRecording(_ recorder: AVAudioRecorder, successfully flag: Bool) {
    endedByItself(recorder)
  }

  func audioRecorderEncodeErrorDidOccur(_ recorder: AVAudioRecorder, error: Error?) {
    endedByItself(recorder)
  }

  private func endedByItself(_ recorder: AVAudioRecorder) {
    queue.async {
      if self.recorder === recorder { self.stopRecording(.interrupted) }
    }
  }
}
