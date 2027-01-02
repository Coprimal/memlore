import type {
  DictationEvent,
  DictationLanguage,
  DictationLanguageState,
  MemloreErrorCode,
} from '@/modules/memlore-core';

/**
 * `starting` from the tap on, in the same frame. `stopping`: the microphone is closed, the last
 * words still come. `download`: the language needs a speech pack, which the user has to ask for;
 * `downloaded`: it is there, and the next tap starts.
 */
export type DictationPhase =
  | 'idle'
  | 'starting'
  | 'listening'
  | 'stopping'
  | 'download'
  | 'downloading'
  | 'downloaded';

/** Why it ended, did not start, or what failed. */
export type DictationNotice =
  | Exclude<DictationEvent['reason'], 'stopped' | null>
  /** The entry cannot be edited any more. */
  | 'read_only'
  | 'mic_denied'
  | 'mic_unavailable'
  | 'speech_denied'
  | 'speech_unavailable'
  | 'download_failed';

/** One screen's dictation, as its bar shows it. */
export interface DictationView {
  phase: DictationPhase;
  language: DictationLanguage;
  /** Native's number of the session, while `listening` and `stopping`. */
  session: number | null;
  /** What was heard and can still change. Nowhere else, and never longer than its session. */
  partial: string;
  /** While `stopping`: the language that starts once this session has ended. */
  next: DictationLanguage | null;
  notice: DictationNotice | null;
}

export type DictationAction =
  | { type: 'start'; language: DictationLanguage }
  /** The language that was picked for the start, and whether the phone has it. */
  | { type: 'chosen'; language: DictationLanguage; state: DictationLanguageState }
  | { type: 'started'; session: number }
  | { type: 'start_failed'; code: MemloreErrorCode | null }
  /** `next`: to go on in that language. Null takes back a change that still waits. */
  | { type: 'stop'; next: DictationLanguage | null }
  /** Ends it at once; `notice` says why when it was not for what the user did. */
  | { type: 'cancel'; notice: DictationNotice | null }
  /** Takes away what is shown while nothing is heard. */
  | { type: 'close' }
  | { type: 'download' }
  | { type: 'downloaded'; language: DictationLanguage }
  | { type: 'download_failed'; language: DictationLanguage; code: MemloreErrorCode | null }
  | { type: 'event'; event: DictationEvent };

export const NO_DICTATION: DictationView = {
  phase: 'idle',
  language: 'en',
  session: null,
  partial: '',
  next: null,
  notice: null,
};

const LANGUAGES: DictationLanguage[] = ['en', 'vi'];

/** The microphone is open, about to open, or has just closed. */
export function isDictating(phase: DictationPhase): boolean {
  return phase === 'starting' || phase === 'listening' || phase === 'stopping';
}

/**
 * The next view, or the SAME object when the action does not fit the phase.
 *
 * Only its own `ended` ends a session that listened, never the answer of the stop: that can
 * arrive before the last words. Events count only for the session the start answered with;
 * those of an older one can arrive while the next one starts.
 */
export function dictationReducer(view: DictationView, action: DictationAction): DictationView {
  const { phase } = view;
  switch (action.type) {
    case 'start':
      return phase === 'listening' || phase === 'stopping' || phase === 'downloading'
        ? view
        : starting(action.language);
    case 'chosen': {
      if (phase !== 'starting') return view;
      const chosen = { ...view, language: action.language };
      if (action.state === 'unavailable') return over(chosen, 'speech_unavailable');
      return action.state === 'download' ? { ...chosen, phase: 'download' } : chosen;
    }
    case 'started':
      return phase === 'starting' ? { ...view, phase: 'listening', session: action.session } : view;
    case 'start_failed':
      return phase === 'starting' ? over(view, startNotice(action.code)) : view;
    case 'stop':
      if (phase === 'starting') return over(view, null);
      if (phase === 'stopping' && action.next === null && view.next !== null) {
        return { ...view, next: null };
      }
      return phase === 'listening' ? { ...view, phase: 'stopping', next: action.next } : view;
    case 'cancel':
      return isDictating(phase) ? over(view, action.notice) : view;
    case 'close':
      return isDictating(phase) ? view : over(view, null);
    case 'download':
      return phase === 'download' ? { ...view, phase: 'downloading', notice: null } : view;
    case 'downloaded':
      if (phase !== 'downloading' || action.language !== view.language) return view;
      return { ...view, phase: 'downloaded' };
    case 'download_failed':
      if (phase !== 'downloading' || action.language !== view.language) return view;
      return action.code === 'ERR_SPEECH_UNAVAILABLE'
        ? over(view, 'speech_unavailable')
        : { ...view, phase: 'download', notice: 'download_failed' };
    case 'event':
      return heard(view, action.event);
  }
}

/**
 * True when the action gives up a start that native may still be at work on. Native has to be told:
 * the next start may never reach it (a speech pack is missing), and the first would go on to listen
 * with nobody to hear it.
 */
export function dropsPendingStart({ phase }: DictationView, action: DictationAction): boolean {
  return phase === 'starting' && action.type === 'start';
}

function heard(view: DictationView, event: DictationEvent): DictationView {
  if (!isOwn(view, event)) return view;
  switch (event.kind) {
    case 'listening':
      return view;
    case 'partial':
      return { ...view, partial: event.text };
    case 'final':
      return { ...view, partial: '' };
    case 'ended': {
      // A nil may arrive as undefined.
      const reason = event.reason ?? null;
      if (reason !== null && reason !== 'stopped') return over(view, reason);
      return view.next === null ? over(view, null) : starting(view.next);
    }
  }
}

function isOwn(view: DictationView, event: DictationEvent): boolean {
  return view.session !== null && view.session === event.session;
}

/** What goes into the entry for an event that reaches this `view`; null for none. */
export function textToInsert(view: DictationView, event: DictationEvent): string | null {
  return event.kind === 'final' && isOwn(view, event) ? event.text : null;
}

function starting(language: DictationLanguage): DictationView {
  return { ...NO_DICTATION, phase: 'starting', language };
}

function over(view: DictationView, notice: DictationNotice | null): DictationView {
  return { ...NO_DICTATION, language: view.language, notice };
}

/** Null for what shows nothing: it was ended before it listened, or the app was left. */
function startNotice(code: MemloreErrorCode | null): DictationNotice | null {
  switch (code) {
    case 'ERR_MEDIA_UNAVAILABLE':
      return null;
    case 'ERR_LOCKED':
      return 'privacy';
    case 'ERR_MIC_DENIED':
      return 'mic_denied';
    case 'ERR_SPEECH_DENIED':
      return 'speech_denied';
    case 'ERR_SPEECH_UNAVAILABLE':
      return 'speech_unavailable';
    default:
      return 'mic_unavailable';
  }
}

/**
 * The one a start takes: the user's choice, else the app's, else the other one if it is ready; null
 * when there is none. The other one's speech pack is offered only when the user switches to it.
 */
export function pickLanguage(
  saved: unknown,
  appLocale: string,
  states: Record<DictationLanguage, DictationLanguageState>,
): DictationLanguage | null {
  const find = (wanted: unknown) =>
    LANGUAGES.find((language) => language === wanted && states[language] !== 'unavailable');
  const ready = LANGUAGES.find((language) => states[language] === 'ready');
  return find(saved) ?? find(appLocale) ?? ready ?? null;
}

/**
 * The one the user can switch to, null when the phone does not have it. When it does not have
 * `language` either, the user can still go from one to the other.
 */
export function otherLanguage(
  language: DictationLanguage,
  states: Record<DictationLanguage, DictationLanguageState>,
): DictationLanguage | null {
  const other = language === 'en' ? 'vi' : 'en';
  return states[other] === 'unavailable' && states[language] !== 'unavailable' ? null : other;
}
