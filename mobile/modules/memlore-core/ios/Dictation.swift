// Who runs where:
// - Main holds the whole state of a dictation (`Dictation`), and sends its events.
//   It waits for nothing: what can block is sent away and comes back with a hop.
// - The microphone queue (`Microphone.queue`) opens and closes the microphone. Only
//   it waits for the system's audio. Nobody waits for it, `engineQueue` included.
// - An engine has a queue or tasks of its own and reports from there, always with a
//   hop to main, where what a session that is over still says is dropped.

import AVFoundation
import Speech
import UIKit
import os

/// Why no dictation starts. Not the system's error, as in `VoiceError`.
enum DictationError: Error {
  case speechDenied
  case speechUnavailable
}

/// What JS hears about the dictation (`DictationEvent` in `index.ts`). `text` is
/// what the user said: never log or describe one.
struct DictationEvent: Sendable {
  enum Kind: String {
    case listening, partial, final, ended
  }

  enum Reason: String {
    case stopped, silence, interrupted, failed, privacy
    case noSound = "no_sound"
  }

  let session: Int
  let kind: Kind
  let text: String
  let reason: Reason?
}

private let log = Logger(subsystem: "app.memlore.mobile", category: "dictation")

/// Hops to main, in order.
private func onMain(_ body: @escaping @MainActor () -> Void) {
  DispatchQueue.main.async { MainActor.assumeIsolated { body() } }
}

/// Turns speech into text, on the phone only, one session at a time. Nothing is
/// written to a file, and text and audio are in no log and no error.
///
/// Whoever ends a session closes it on main at once: its `ended` is the last JS
/// hears of it, whatever the engine still says. The microphone closes right after
/// that, on its own queue.
///
/// Who may have the microphone, the voice memo or this, is decided in
/// `MemloreCoreModule.swift`.
@MainActor
final class Dictation {
  static let shared = Dictation()

  private typealias Reason = DictationEvent.Reason

  private enum Phase {
    case idle, starting, listening
    /// The microphone is closed, the engine still works on the last words.
    case finishing
  }

  /// How long a start waits for the app to become active again once the
  /// permission alerts are answered.
  private static let activeTimeout: DispatchTimeInterval = .seconds(2)
  /// How long a stop waits for the last words.
  private static let finishTimeout: DispatchTimeInterval = .seconds(2)
  /// Without a word before the dictation ends.
  private static let silenceLimit: DispatchTimeInterval = .seconds(60)
  /// Without one sample that is not zero (a muted or missing microphone).
  private static let noSoundLimit: DispatchTimeInterval = .seconds(5)

  /// Gets every event. Of the newest module instance.
  var listener: ((DictationEvent) -> Void)?

  private var phase = Phase.idle
  /// The newest session, also once it is over.
  private var session = 0
  /// Of the running start.
  private var started: ((Result<Int, Error>) -> Void)?
  /// A permission alert is, or may be, on screen.
  private var asking = false
  private var engine: DictationEngine?
  private var microphone: Microphone?
  private var dismissal: UUID?
  /// What the engine has not made final yet.
  private var partial = ""
  private var lastWord = DispatchTime.now()
  private var watch: DispatchSourceTimer?
  private var finishReason = Reason.stopped
  /// Of the stops that wait for `ended`.
  private var stopped: [@MainActor () -> Void] = []

  private init() {
    observe(AVAudioSession.interruptionNotification) { dictation, info in
      guard info?[AVAudioSessionInterruptionTypeKey] as? UInt
        == AVAudioSession.InterruptionType.began.rawValue
      else { return }
      dictation.lost()
    }
    observe(AVAudioSession.mediaServicesWereResetNotification) { dictation, _ in dictation.lost() }
  }

  private func observe(
    _ name: Notification.Name, _ body: @escaping @MainActor (Dictation, [AnyHashable: Any]?) -> Void
  ) {
    // Never removed: `shared` is never freed.
    NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) {
      [weak self] notification in
      let info = notification.userInfo
      MainActor.assumeIsolated {
        if let self { body(self, info) }
      }
    }
  }

  // MARK: - Calls of the bar

  /// Starts a session, asking for the permissions when the user was never asked. A
  /// session that still runs ends first, without its last words. `done` comes once
  /// it listens, right before `listening`, or with `Locked`, `MediaUnavailable` (the
  /// app is not active, or a stop, a lock or an inactive app ended the start),
  /// `VoiceError`, or `DictationError`. A start that fails sends no event.
  ///
  /// The permission alert makes the app inactive, and its answer can come before the
  /// app is active again: see `endForInactive` and `waitUntilActive`.
  func start(
    _ language: DictationLanguage, isMicrophoneFree: @escaping @MainActor () async -> Bool,
    _ done: @escaping (Result<Int, Error>) -> Void
  ) {
    do {
      try checkActive()
    } catch {
      done(.failure(error))
      return
    }
    end(.stopped)
    session += 1
    let session = self.session
    phase = .starting
    started = done
    // A lock, a re-lock, a closed invisible vault, and the background.
    dismissal = DeviceSecurity.registerDismissal { self.end(.privacy) }
    Task { await self.open(session, language, isMicrophoneFree) }
  }

  /// Closes the microphone and waits, at most `finishTimeout`, until the last words
  /// are final. `done` comes after `ended`. Ends a start too.
  func stop(_ done: @escaping @MainActor () -> Void) {
    switch phase {
    case .idle:
      done()
    case .starting:
      end(.stopped)
      done()
    case .listening:
      stopped.append(done)
      finish(.stopped)
    case .finishing:
      stopped.append(done)
    }
  }

  /// Ends at once, without the last words.
  func cancel() {
    end(.stopped)
  }

  /// Ends at once. `then` comes when the microphone is closed and the audio session
  /// is as it was: also for a session that ended just before.
  func giveUpMicrophone(_ then: @escaping @MainActor () -> Void) {
    end(.interrupted)
    Microphone.queue.async { onMain(then) }
  }

  /// The app resigns active. Nothing when that is for the permission alert; what
  /// happens to the app behind the alert is then seen by `waitUntilActive` and, in
  /// the background, by the dismissal.
  func endForInactive() {
    if !asking { end(.privacy) }
  }

  // MARK: - Start

  private func checkActive() throws {
    guard DeviceSecurity.vaultUnlocked else { throw MemloreError.Locked }
    guard UIApplication.shared.applicationState == .active else {
      throw MemloreError.MediaUnavailable
    }
  }

  /// After every wait: somebody may have ended the start.
  private func checkStarting(_ session: Int) throws {
    guard phase == .starting, self.session == session else { throw MemloreError.MediaUnavailable }
  }

  private func open(
    _ session: Int, _ language: DictationLanguage, _ isMicrophoneFree: @MainActor () async -> Bool
  ) async {
    var opened: Microphone?
    do {
      guard await isMicrophoneFree() else { throw VoiceError.micUnavailable }
      try checkStarting(session)
      let engine = try await language.engine()
      try checkStarting(session)
      self.engine = engine
      try await askPermissions(session, speech: engine.asksForSpeech)
      try await waitUntilActive(session)
      try await engine.start { heard in onMain { self.hear(heard, session) } }
      try checkStarting(session)
      let microphone = Microphone()
      opened = microphone
      self.microphone = microphone
      try await microphone.open(
        format: engine.format, feed: { engine.feed($0) },
        onLost: {
          onMain {
            if self.session == session { self.lost() }
          }
        })
      try checkStarting(session)
    } catch {
      // Its own one: `self.microphone` can be nil by now, or of a newer session.
      opened?.close()
      if phase == .starting, self.session == session { end(.failed, startError: error) }
      return
    }
    phase = .listening
    ScreenAwake.hold()
    lastWord = .now()
    beginWatching()
    log.notice("session \(session) listens")
    let started = self.started
    self.started = nil
    started?(.success(session))
    send(.listening)
  }

  private func askPermissions(_ session: Int, speech: Bool) async throws {
    asking =
      AVAudioApplication.shared.recordPermission == .undetermined
      || (speech && SFSpeechRecognizer.authorizationStatus() == .notDetermined)
    let mayRecord = await AVAudioApplication.requestRecordPermission()
    try checkStarting(session)
    guard mayRecord else { throw VoiceError.micDenied }
    if speech {
      let mayRecognize = await Self.askForSpeech()
      try checkStarting(session)
      guard mayRecognize else { throw DictationError.speechDenied }
    }
    asking = false
  }

  /// Not on main: the system answers on a queue of its own.
  private nonisolated static func askForSpeech() async -> Bool {
    await withCheckedContinuation { continuation in
      SFSpeechRecognizer.requestAuthorization { continuation.resume(returning: $0 == .authorized) }
    }
  }

  private func waitUntilActive(_ session: Int) async throws {
    let deadline = DispatchTime.now() + Self.activeTimeout
    while UIApplication.shared.applicationState == .inactive, DispatchTime.now() < deadline {
      try await Task.sleep(nanoseconds: 50 * NSEC_PER_MSEC)
      try checkStarting(session)
    }
    try checkActive()
  }

  // MARK: - While it runs

  private func hear(_ heard: Heard, _ session: Int) {
    guard self.session == session else { return }
    switch phase {
    case .idle:
      return
    case .starting:
      switch heard {
      case .partial, .final: break
      case .finished, .failed: end(.failed, startError: DictationError.speechUnavailable)
      }
    case .listening, .finishing:
      switch heard {
      case .partial(let text):
        show(text)
      case .final(let text):
        guard text.contains(where: { !$0.isWhitespace }) else {
          show("")
          return
        }
        partial = ""
        lastWord = .now()
        send(.final, text)
      case .finished, .failed:
        if phase == .finishing { endFinished() } else { end(.failed) }
      }
    }
  }

  private func show(_ text: String) {
    guard text != partial else { return }
    partial = text
    if !text.isEmpty { lastWord = .now() }
    send(.partial, text)
  }

  private func finish(_ reason: Reason) {
    guard phase == .listening, let engine, let microphone else { return }
    phase = .finishing
    finishReason = reason
    endListening()
    // The engine hears all that the microphone has given first.
    microphone.close { engine.finish() }
    self.microphone = nil
    let session = self.session
    DispatchQueue.main.asyncAfter(deadline: .now() + Self.finishTimeout) {
      MainActor.assumeIsolated {
        if self.session == session, self.phase == .finishing { self.endFinished() }
      }
    }
  }

  /// The user saw the words that are still partial and asked for no cancel. The
  /// engine need not repeat as final what it did not change, or had no time to.
  private func endFinished() {
    if !partial.isEmpty { send(.final, partial) }
    end(finishReason)
  }

  /// The system took the microphone.
  private func lost() {
    switch phase {
    case .idle, .finishing: break
    case .starting, .listening: end(.interrupted, startError: VoiceError.micUnavailable)
    }
  }

  /// The one way back to `idle`, from every phase. A start that is not done yet gets
  /// `startError`, and JS no event: it does not know the session.
  private func end(_ reason: Reason, startError: Error = MemloreError.MediaUnavailable) {
    guard phase != .idle else { return }
    if phase == .listening { endListening() }
    phase = .idle
    asking = false
    partial = ""
    if let dismissal { DeviceSecurity.unregisterDismissal(dismissal) }
    dismissal = nil
    engine?.cancel()
    engine = nil
    microphone?.close()
    microphone = nil
    log.notice("session \(self.session) ended: \(reason.rawValue, privacy: .public)")
    if let started {
      self.started = nil
      started(.failure(startError))
    } else {
      send(.ended, reason: reason)
    }
    let stopped = self.stopped
    self.stopped = []
    stopped.forEach { $0() }
  }

  private func endListening() {
    watch?.cancel()
    watch = nil
    ScreenAwake.release()
  }

  private func beginWatching() {
    let watch = DispatchSource.makeTimerSource(queue: .main)
    watch.schedule(deadline: .now() + .seconds(1), repeating: .seconds(1))
    watch.setEventHandler { [weak self] in
      MainActor.assumeIsolated { self?.checkSilence() }
    }
    self.watch = watch
    watch.resume()
  }

  private func checkSilence() {
    guard phase == .listening, let microphone else { return }
    let now = DispatchTime.now()
    if now >= microphone.lastSound + Self.noSoundLimit {
      finish(.noSound)
    } else if now >= lastWord + Self.silenceLimit {
      finish(.silence)
    }
  }

  private func send(_ kind: DictationEvent.Kind, _ text: String = "", reason: Reason? = nil) {
    listener?(DictationEvent(session: session, kind: kind, text: text, reason: reason))
  }
}

// MARK: - Microphone

/// One opening of the microphone. Its state is confined to `queue`, but for
/// `lastSound`.
private final class Microphone: @unchecked Sendable {
  /// One for all: what opens next waits until the one before has closed.
  static let queue = DispatchQueue(
    label: "app.memlore.mobile.dictation.microphone", qos: .userInitiated)

  private let sound = OSAllocatedUnfairLock(initialState: DispatchTime.now())

  private lazy var audio = AVAudioEngine()
  private var hasTap = false
  /// Set by the first `close`, for good: it can come before the block of `open`.
  private var closed = false
  private var observer: NSObjectProtocol?
  private var sessionActive = false
  /// What the app had set before `open`, as in `VoiceRecorder`.
  private var sessionBefore:
    (
      category: AVAudioSession.Category, mode: AVAudioSession.Mode,
      options: AVAudioSession.CategoryOptions
    )?

  /// When the last sample came that was not zero, or when it was opened. Any thread.
  var lastSound: DispatchTime { sound.withLock { $0 } }

  /// `feed` gets the sound in `format`, on a thread of the audio system. `onLost`
  /// comes on any thread when the system stopped the microphone, for another route
  /// too. Call `close` also after an error. Throws, and opens nothing, once closed.
  func open(
    format: AVAudioFormat, feed: @escaping @Sendable (AVAudioPCMBuffer) -> Void,
    onLost: @escaping @Sendable () -> Void
  ) async throws {
    try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
      Self.queue.async {
        guard !self.closed else {
          continuation.resume(throwing: VoiceError.micUnavailable)
          return
        }
        do {
          try self.openSession()
          try self.listen(format, feed, onLost)
          continuation.resume()
        } catch {
          log.error("the microphone did not open (\(errorCode(error), privacy: .public))")
          continuation.resume(throwing: VoiceError.micUnavailable)
        }
      }
    }
  }

  /// `then` comes on `queue` once no sound is fed any more. At any time, also before
  /// `open` or twice: the second one touches nothing.
  func close(_ then: (@Sendable () -> Void)? = nil) {
    Self.queue.async {
      self.closed = true
      if let observer = self.observer { NotificationCenter.default.removeObserver(observer) }
      self.observer = nil
      if self.hasTap {
        self.hasTap = false
        self.audio.inputNode.removeTap(onBus: 0)
        self.audio.stop()
      }
      then?()
      self.closeSession()
    }
  }

  private func listen(
    _ format: AVAudioFormat, _ feed: @escaping @Sendable (AVAudioPCMBuffer) -> Void,
    _ onLost: @escaping @Sendable () -> Void
  ) throws {
    let input = audio.inputNode
    // Only valid once the session is active. A tap in a format without a rate or a
    // channel (no microphone) raises an exception that Swift cannot catch.
    let native = input.outputFormat(forBus: 0)
    guard native.sampleRate > 0, native.channelCount > 0,
      let converter = AVAudioConverter(from: native, to: format)
    else { throw VoiceError.micUnavailable }
    converter.primeMethod = .none
    let sound = self.sound
    input.installTap(onBus: 0, bufferSize: 4096, format: native) { buffer, _ in
      if Self.hasSound(buffer) { sound.withLock { $0 = .now() } }
      if let converted = Self.convert(buffer, with: converter) { feed(converted) }
    }
    hasTap = true
    observer = NotificationCenter.default.addObserver(
      forName: .AVAudioEngineConfigurationChange, object: audio, queue: nil
    ) { [weak self] _ in
      Self.queue.async {
        if let self, self.hasTap, !self.audio.isRunning { onLost() }
      }
    }
    audio.prepare()
    try audio.start()
    sound.withLock { $0 = .now() }
  }

  private static func hasSound(_ buffer: AVAudioPCMBuffer) -> Bool {
    guard let samples = buffer.floatChannelData?[0] else { return true }
    return UnsafeBufferPointer(start: samples, count: Int(buffer.frameLength)).contains { $0 != 0 }
  }

  /// Nil when nothing came out.
  private static func convert(
    _ buffer: AVAudioPCMBuffer, with converter: AVAudioConverter
  ) -> AVAudioPCMBuffer? {
    let format = converter.outputFormat
    let frames = Double(buffer.frameLength) * format.sampleRate / buffer.format.sampleRate
    guard
      let converted = AVAudioPCMBuffer(
        pcmFormat: format, frameCapacity: AVAudioFrameCount(frames.rounded(.up)) + 16)
    else { return nil }
    var given = false
    var error: NSError?
    converter.convert(to: converted, error: &error) { _, status in
      if given {
        status.pointee = .noDataNow
        return nil
      }
      given = true
      status.pointee = .haveData
      return buffer
    }
    return error == nil && converted.frameLength > 0 ? converted : nil
  }

  private func openSession() throws {
    let session = AVAudioSession.sharedInstance()
    sessionBefore = (session.category, session.mode, session.categoryOptions)
    try session.setCategory(.record, mode: .default)
    try session.setActive(true)
    sessionActive = true
  }

  private func closeSession() {
    let session = AVAudioSession.sharedInstance()
    if sessionActive {
      sessionActive = false
      try? session.setActive(false, options: .notifyOthersOnDeactivation)
    }
    if let before = sessionBefore {
      sessionBefore = nil
      try? session.setCategory(before.category, mode: before.mode, options: before.options)
    }
  }
}

// MARK: - Engines

/// What an engine reports. Holds the user's words: never log one.
private enum Heard: Sendable {
  /// All that may still change, replacing the partial before. Empty: nothing may.
  case partial(String)
  /// Replaces the partial.
  case final(String)
  /// Nothing more comes.
  case finished
  /// Nothing more comes. Logged where it happened.
  case failed
}

/// Recognises speech on the phone, never over the network. Used for one session.
private protocol DictationEngine: AnyObject, Sendable {
  /// What `feed` takes.
  var format: AVAudioFormat { get }
  /// It needs the permission for speech recognition.
  var asksForSpeech: Bool { get }
  /// `report` is called on any thread. Throws a `DictationError`.
  func start(_ report: @escaping @Sendable (Heard) -> Void) async throws
  func feed(_ audio: AVAudioPCMBuffer)
  /// No more audio: the last words become final, then `finished` comes.
  func finish()
  /// Drops everything, at any time.
  func cancel()
}

enum DictationLanguageState: String {
  case ready, download, unavailable
}

enum DictationLanguage: String, CaseIterable {
  case en, vi

  fileprivate var locale: Locale {
    switch self {
    case .en: return Locale(identifier: "en-US")
    case .vi: return Locale(identifier: "vi-VN")
    }
  }

  func state() async -> DictationLanguageState {
    if #available(iOS 26, *) { return await AnalyzerEngine.find(self).state }
    return RecognizerEngine(self) == nil ? .unavailable : .ready
  }

  /// Downloads Apple's speech pack, once the user has asked for that. Returns when
  /// the language is `ready`; throws `Io` when the download failed and
  /// `speechUnavailable` when the pack is there but does not work.
  func download() async throws {
    if #available(iOS 26, *) { try await AnalyzerEngine.download(self) }
    guard await state() == .ready else { throw DictationError.speechUnavailable }
  }

  fileprivate func engine() async throws -> DictationEngine {
    var engine: DictationEngine?
    if #available(iOS 26, *) {
      if case .ready(let transcriber, let format) = await AnalyzerEngine.find(self) {
        engine = AnalyzerEngine(transcriber, format)
      }
    } else {
      engine = RecognizerEngine(self)
    }
    guard let engine else { throw DictationError.speechUnavailable }
    return engine
  }
}

/// `SpeechAnalyzer`. It has no way to the network.
@available(iOS 26, *)
private final class AnalyzerEngine: DictationEngine, @unchecked Sendable {
  let format: AVAudioFormat
  let asksForSpeech = false
  private let transcriber: DictationTranscriber
  private let analyzer: SpeechAnalyzer
  private let inputs: AsyncStream<AnalyzerInput>
  private let input: AsyncStream<AnalyzerInput>.Continuation
  private let reader = OSAllocatedUnfairLock<Task<Void, Never>?>(initialState: nil)

  enum Found {
    case ready(DictationTranscriber, AVAudioFormat)
    case download, unavailable

    var state: DictationLanguageState {
      switch self {
      case .ready: return .ready
      case .download: return .download
      case .unavailable: return .unavailable
      }
    }
  }

  init(_ transcriber: DictationTranscriber, _ format: AVAudioFormat) {
    self.transcriber = transcriber
    self.format = format
    analyzer = SpeechAnalyzer(modules: [transcriber])
    (inputs, input) = AsyncStream.makeStream(of: AnalyzerInput.self)
  }

  static func find(_ language: DictationLanguage) async -> Found {
    guard let transcriber = await transcriber(language) else { return .unavailable }
    let status = await AssetInventory.status(forModules: [transcriber])
    if status == .unsupported { return .unavailable }
    if status != .installed {
      guard await isInstalled(transcriber) else { return .download }
      // The status can be behind what is installed. The request sets it right; it
      // downloads nothing by itself.
      _ = try? await AssetInventory.assetInstallationRequest(supporting: [transcriber])
    }
    // "Installed" alone is no proof that it works.
    guard let format = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: [transcriber])
    else { return .unavailable }
    return .ready(transcriber, format)
  }

  static func download(_ language: DictationLanguage) async throws {
    guard let transcriber = await transcriber(language) else { return }
    do {
      // Nil: nothing to install.
      let request = try await AssetInventory.assetInstallationRequest(supporting: [transcriber])
      try await request?.downloadAndInstall()
    } catch {
      throw MemloreError.Io(
        msg: "The speech pack could not be installed (\(errorCode(error)))")
    }
  }

  private static func transcriber(_ language: DictationLanguage) async -> DictationTranscriber? {
    guard let locale = await DictationTranscriber.supportedLocale(equivalentTo: language.locale)
    else { return nil }
    return DictationTranscriber(locale: locale, preset: .progressiveLongDictation)
  }

  private static func isInstalled(_ transcriber: DictationTranscriber) async -> Bool {
    let wanted = transcriber.selectedLocales.map { $0.identifier(.bcp47) }
    let installed = await DictationTranscriber.installedLocales.map { $0.identifier(.bcp47) }
    return wanted.allSatisfy(installed.contains)
  }

  func start(_ report: @escaping @Sendable (Heard) -> Void) async throws {
    let transcriber = self.transcriber
    let task = Task { await Self.read(transcriber, report) }
    reader.withLock { $0 = task }
    do {
      try await analyzer.prepareToAnalyze(in: format)
      try await analyzer.start(inputSequence: inputs)
    } catch {
      log.error("the analyzer did not start (\(errorCode(error), privacy: .public))")
      throw DictationError.speechUnavailable
    }
  }

  func feed(_ audio: AVAudioPCMBuffer) {
    input.yield(AnalyzerInput(buffer: audio))
  }

  func finish() {
    input.finish()
    Task {
      do {
        try await analyzer.finalizeAndFinishThroughEndOfInput()
      } catch {
        // Ends the results, and so `read`.
        await analyzer.cancelAndFinishNow()
      }
    }
  }

  func cancel() {
    input.finish()
    reader.withLock {
      $0?.cancel()
      $0 = nil
    }
    Task { await analyzer.cancelAndFinishNow() }
  }

  private static func read(
    _ transcriber: DictationTranscriber, _ report: @Sendable (Heard) -> Void
  ) async {
    /// What may still change, in the order of the audio.
    var open: [(range: CMTimeRange, text: String)] = []
    do {
      for try await result in transcriber.results {
        let range = result.range
        let fixed = result.resultsFinalizationTime
        open.removeAll { $0.range.start < range.end && range.start < $0.range.end }
        // What became final unchanged need not come again. Only what is before this
        // result: the rest may still come, and would be in the entry twice.
        let isSettled = { (piece: (range: CMTimeRange, text: String)) in
          piece.range.end <= fixed && piece.range.end <= range.start
        }
        for piece in open where isSettled(piece) { report(.final(piece.text)) }
        open.removeAll(where: isSettled)
        let text = String(result.text.characters)
        if result.isFinal {
          report(.final(text))
        } else {
          open.append((range, text))
        }
        report(.partial(open.map(\.text).joined()))
      }
      report(.finished)
    } catch {
      if !Task.isCancelled {
        log.error("the analyzer failed (\(errorCode(error), privacy: .public))")
      }
      report(.failed)
    }
  }
}

/// `SFSpeechRecognizer`, for iOS 17 to 25, and only where it works on the phone.
///
/// A request makes its words final only when its audio ends. So after a pause it is
/// ended and another one follows; what is said between the two is held back for the
/// second. One request at a time: the order of the words is then that of the
/// requests. All state is confined to `queue`, where the recogniser answers too.
private final class RecognizerEngine: DictationEngine, @unchecked Sendable {
  let format: AVAudioFormat
  let asksForSpeech = true

  /// Without a new word before the request is ended.
  private static let pauseLimit: DispatchTimeInterval = .milliseconds(1500)
  /// How long an ended request may take for its last words.
  private static let answerTimeout: DispatchTimeInterval = .seconds(2)
  /// A request that ends sooner, without a word, would fail again and again.
  private static let shortestRequest: DispatchTimeInterval = .seconds(1)

  private let recognizer: SFSpeechRecognizer
  private let queue = DispatchQueue(
    label: "app.memlore.mobile.dictation.recognizer", qos: .userInitiated)

  /// Nil before the start and once it is over.
  private var report: (@Sendable (Heard) -> Void)?
  /// Takes the audio; nil while an ended one still answers.
  private var request: SFSpeechAudioBufferRecognitionRequest?
  private var task: SFSpeechRecognitionTask?
  /// Tells the running request from the ones before.
  private var attempt = 0
  private var begun = DispatchTime.now()
  private var words = ""
  private var held: [AVAudioPCMBuffer] = []
  private var pause: DispatchWorkItem?
  private var finishing = false

  /// Nil when this phone cannot recognise the language without the network now.
  init?(_ language: DictationLanguage) {
    let locale = language.locale
    guard let recognizer = SFSpeechRecognizer(locale: locale), recognizer.isAvailable,
      recognizer.supportsOnDeviceRecognition,
      // It falls back to the keyboard's language.
      recognizer.locale.language.languageCode == locale.language.languageCode
    else { return nil }
    self.recognizer = recognizer
    format = SFSpeechAudioBufferRecognitionRequest().nativeAudioFormat
    let answers = OperationQueue()
    answers.underlyingQueue = queue
    recognizer.queue = answers
  }

  func start(_ report: @escaping @Sendable (Heard) -> Void) async throws {
    queue.async {
      self.report = report
      self.openRequest()
    }
  }

  func feed(_ audio: AVAudioPCMBuffer) {
    queue.async {
      guard self.report != nil else { return }
      if let request = self.request {
        request.append(audio)
      } else {
        self.held.append(audio)
      }
    }
  }

  func finish() {
    queue.async {
      self.finishing = true
      self.closeRequest()
    }
  }

  func cancel() {
    queue.async { self.close() }
  }

  private func openRequest() {
    // Without it the request would not keep to the phone.
    guard recognizer.supportsOnDeviceRecognition else {
      fail()
      return
    }
    attempt += 1
    let attempt = self.attempt
    let request = SFSpeechAudioBufferRecognitionRequest()
    request.requiresOnDeviceRecognition = true
    request.shouldReportPartialResults = true
    request.addsPunctuation = true
    request.taskHint = .dictation
    begun = .now()
    self.request = request
    task = recognizer.recognitionTask(with: request) { [weak self] result, error in
      self?.answered(attempt, result, error)
    }
    held.forEach { request.append($0) }
    held = []
    if finishing { closeRequest() }
  }

  /// Audio is held from here until the request has answered.
  private func closeRequest() {
    pause?.cancel()
    pause = nil
    guard let request else { return }
    self.request = nil
    request.endAudio()
    let attempt = self.attempt
    queue.asyncAfter(deadline: .now() + Self.answerTimeout) { [weak self] in
      if let self, self.attempt == attempt { self.requestEnded(nil) }
    }
  }

  private func answered(_ attempt: Int, _ result: SFSpeechRecognitionResult?, _ error: Error?) {
    guard attempt == self.attempt, report != nil else { return }
    if let result {
      let text = result.bestTranscription.formattedString
      // The last answer can be empty although there were words.
      if text != words, !text.isEmpty {
        words = text
        report?(.partial(text))
        if request != nil { waitForPause() }
      }
      if !result.isFinal, error == nil { return }
    }
    requestEnded(error)
  }

  private func waitForPause() {
    pause?.cancel()
    let pause = DispatchWorkItem { [weak self] in self?.closeRequest() }
    self.pause = pause
    queue.asyncAfter(deadline: .now() + Self.pauseLimit, execute: pause)
  }

  /// By itself too: the recogniser ends a request that hears nothing for long, with
  /// an error.
  private func requestEnded(_ error: Error?) {
    guard let report else { return }
    let spoken = words
    dropRequest()
    if !spoken.isEmpty { report(.final(spoken)) }
    if finishing, held.isEmpty {
      close()
      report(.finished)
    } else if spoken.isEmpty, .now() < begun + Self.shortestRequest {
      log.error("the recognizer failed (\(error.map(errorCode) ?? "no error", privacy: .public))")
      fail()
    } else {
      openRequest()
    }
  }

  private func fail() {
    let report = self.report
    close()
    report?(.failed)
  }

  /// Its later answers are nobody's.
  private func dropRequest() {
    attempt += 1
    pause?.cancel()
    pause = nil
    task?.cancel()
    task = nil
    request = nil
    words = ""
  }

  private func close() {
    report = nil
    dropRequest()
    held = []
  }
}
