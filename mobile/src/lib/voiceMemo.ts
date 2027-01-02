import type { MemloreErrorCode, VoiceMemoEvent, VoiceMemoPhase } from '@/modules/memlore-core';

/** How long one memo can be; native stops it there (the engine's `voiceMemoLimits`). */
export const MEMO_MAX_MINUTES = 30;

/**
 * `denied`: the microphone permission is refused. `unavailable`: it could not be opened.
 * `save_failed`: the memo is still there and can be saved again.
 */
export type MemoError = 'denied' | 'unavailable' | 'save_failed' | null;

/** One screen's memo, as its sheet shows it. */
export interface MemoView {
  /** `starting` from the tap on, in the same frame. */
  phase: VoiceMemoPhase;
  /** Whole seconds recorded; in `preview` the memo's length. */
  seconds: number;
  /** The preview is playing. */
  playing: boolean;
  /** Whole seconds of playback, 0 when not playing. */
  position: number;
  /** Why the memo is in this phase; null when the user's own tap led there. */
  reason: VoiceMemoEvent['reason'];
  error: MemoError;
}

/** What a tap asks for is shown at once; `event` is what native says, and it wins. */
export type MemoAction =
  | { type: 'start' }
  /** The recorder runs. */
  | { type: 'started' }
  | { type: 'start_failed'; code: MemloreErrorCode | null }
  | { type: 'pause' }
  | { type: 'resume' }
  | { type: 'resume_failed'; code: MemloreErrorCode | null }
  | { type: 'stop' }
  | { type: 'play' }
  | { type: 'pause_playback' }
  | { type: 'save' }
  | { type: 'saved' }
  | { type: 'save_failed'; code: MemloreErrorCode | null }
  | { type: 'discard' }
  /** The discard came too late: native had saved the memo before. */
  | { type: 'already_saved' }
  /** `onVoiceMemo`, or the status as it was read. */
  | { type: 'event'; event: VoiceMemoEvent };

export const NO_MEMO: MemoView = {
  phase: 'idle',
  seconds: 0,
  playing: false,
  position: 0,
  reason: null,
  error: null,
};

/**
 * The next view, or the SAME object when nothing visible changed (a recording sends ten events a
 * second). An action that does not fit the phase changes nothing.
 *
 * Events count only from `started` to the end of the memo. Before, they are those of a memo that
 * another screen left, which native first saves into its own entry; afterwards they are late.
 */
export function memoReducer(view: MemoView, action: MemoAction): MemoView {
  const next = reduce(view, action);
  const same =
    next.phase === view.phase &&
    next.seconds === view.seconds &&
    next.playing === view.playing &&
    next.position === view.position &&
    next.reason === view.reason &&
    next.error === view.error;
  return same ? view : next;
}

function reduce(view: MemoView, action: MemoAction): MemoView {
  const { phase } = view;
  switch (action.type) {
    case 'start':
      return phase === 'idle' ? { ...NO_MEMO, phase: 'starting' } : view;
    case 'started':
      return phase === 'starting' ? { ...view, phase: 'recording' } : view;
    case 'start_failed':
      return phase === 'starting' ? over(view, null, microphoneError(action.code)) : view;
    case 'pause':
      return phase === 'recording' ? moved(view, 'paused') : view;
    case 'resume':
      return phase === 'paused' ? moved(view, 'recording') : view;
    case 'resume_failed':
      if (phase !== 'recording') return view;
      return { ...moved(view, 'paused'), error: microphoneError(action.code) };
    case 'stop':
      return phase === 'recording' || phase === 'paused' ? moved(view, 'preview') : view;
    case 'play':
      return phase === 'preview' ? { ...view, playing: true, error: null } : view;
    case 'pause_playback':
      return phase === 'preview' ? { ...view, playing: false, position: 0 } : view;
    case 'save':
      return phase === 'recording' || phase === 'paused' || phase === 'preview'
        ? moved(view, 'saving')
        : view;
    case 'saved':
      return phase === 'saving' ? over(view, 'saved') : view;
    case 'save_failed':
      if (phase !== 'saving') return view;
      return isGone(action.code)
        ? over(view, 'lost')
        : { ...moved(view, 'preview'), error: 'save_failed' };
    case 'discard':
      // In `idle` there is none of this screen's, and native could have another's.
      return phase === 'idle' || phase === 'saving' ? view : over(view, null);
    case 'already_saved':
      // Not once another one has begun.
      return phase === 'idle' ? over(view, 'saved') : view;
    case 'event':
      return phase === 'idle' || phase === 'starting' ? view : told(view, action.event);
  }
}

function told(view: MemoView, event: VoiceMemoEvent): MemoView {
  // A nil may arrive as undefined.
  const reason = event.reason ?? null;
  if (event.phase === 'idle') return over(view, reason);
  // The memo's own, sent before `started`.
  if (event.phase === 'starting') return view;
  const playing = event.phase === 'preview' && typeof event.position === 'number';
  return {
    phase: event.phase,
    seconds: Math.floor(event.seconds),
    playing,
    position: playing ? Math.floor(event.position ?? 0) : 0,
    reason,
    // Until the next tap: the event that follows a failed save says nothing of it.
    error: view.error,
  };
}

/** Where the user's tap leads. */
function moved(view: MemoView, phase: VoiceMemoPhase): MemoView {
  return { ...view, phase, playing: false, position: 0, reason: null, error: null };
}

/** The memo is over; its length stays for the sheet that is leaving. */
function over(view: MemoView, reason: MemoView['reason'], error: MemoError = null): MemoView {
  return { ...moved(view, 'idle'), reason, error };
}

/** Null for what shows nothing: the vault or the entry is no longer open, or the app was left. */
function microphoneError(code: MemloreErrorCode | null): MemoError {
  if (code === 'ERR_MIC_DENIED') return 'denied';
  return code === 'ERR_MEDIA_UNAVAILABLE' || isGone(code) ? null : 'unavailable';
}

/** The entry is not listed any more: native deleted the memo of a save refused like this. */
function isGone(code: MemloreErrorCode | null): boolean {
  return code === 'ERR_LOCKED' || code === 'ERR_NOT_FOUND' || code === 'ERR_SECOND_LOCK_REQUIRED';
}

/** Whole minutes, and the whole seconds over them: what `mobile.voice.time_spoken` takes. */
export function clockParts(seconds: number): { minutes: number; seconds: number } {
  const whole = Math.floor(seconds);
  return { minutes: Math.floor(whole / 60), seconds: whole % 60 };
}

/** Minutes and seconds: "0:02", "1:05", "30:00". */
export function formatClock(seconds: number): string {
  const parts = clockParts(seconds);
  return `${parts.minutes}:${String(parts.seconds).padStart(2, '0')}`;
}

/** How the phone and the desktop name a memo's file; the user never sees it. */
export function isVoiceMemoName(fileName: string): boolean {
  return /^[0-9a-f-]{36}\.wav$/i.test(fileName);
}
