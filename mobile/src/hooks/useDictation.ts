import { type RefObject, useCallback, useEffect, useRef, useState } from 'react';
import { Platform, Settings } from 'react-native';

import type { EntryEditorHandle } from '@/editor/EntryEditorDom';
import MemloreCore, {
  type DictationLanguage,
  type DictationLanguageState,
} from '@/modules/memlore-core';
import { noteActivity } from '@/src/hooks/useLockSession';
import { errorCode, useVault } from '@/src/hooks/useVault';
import { activeLocale } from '@/src/i18n';
import {
  type DictationAction,
  type DictationNotice,
  dictationReducer,
  type DictationView,
  dropsPendingStart,
  isDictating,
  NO_DICTATION,
  otherLanguage,
  pickLanguage,
  textToInsert,
} from '@/src/lib/dictation';

/** This phone's choice, as the skin (`skinStorage.ts`): never in the vault, never synced. */
const LANGUAGE_KEY = 'memlore.dictationLanguage';

const APP_LANGUAGE: DictationLanguage = activeLocale === 'vi' ? 'vi' : 'en';

// TODO(later): Android needs its own synchronous storage (docs/LATER.md, M10).
function savedLanguage(): unknown {
  return Platform.OS === 'ios' ? Settings.get(LANGUAGE_KEY) : undefined;
}

/**
 * Speech to text for the entry in `editor`, one session at a time in the app. Components use this,
 * never the native module.
 *
 * Every tap shows in `view` at once. Each text that is final goes into the editor; what can still
 * change is only in `view.partial`. Neither is ever logged. A screen that goes away ends its
 * dictation. Nothing here rejects.
 */
export function useDictation(editor: RefObject<EntryEditorHandle | null>) {
  const vault = useVault();
  const [view, setView] = useState<DictationView>(NO_DICTATION);
  // The same, set synchronously: a second tap or an event before the next render.
  const current = useRef<DictationView>(NO_DICTATION);
  // Null until the phone answered: no other language is offered.
  const [languages, setLanguages] = useState<Record<
    DictationLanguage,
    DictationLanguageState
  > | null>(null);
  // Bumped by each start: the answers of an older one are nobody's.
  const starts = useRef(0);

  /** False when it changed nothing: the action does not fit the phase. */
  const dispatch = useCallback((action: DictationAction): boolean => {
    const next = dictationReducer(current.current, action);
    if (next === current.current) return false;
    current.current = next;
    setView(next);
    return true;
  }, []);

  /**
   * The native part of a start that shows already. `asked`: the language the user switched to,
   * whatever its state; null to pick one.
   */
  async function open(asked: DictationLanguage | null): Promise<void> {
    const mine = ++starts.current;
    const wanted = () => mine === starts.current && current.current.phase === 'starting';
    try {
      const states = await MemloreCore.dictationLanguages();
      if (!wanted()) return;
      setLanguages(states);
      const language = asked ?? pickLanguage(savedLanguage(), APP_LANGUAGE, states);
      dispatch({
        type: 'chosen',
        language: language ?? APP_LANGUAGE,
        state: language === null ? 'unavailable' : states[language],
      });
      if (language === null || !wanted()) return;
      const session = await MemloreCore.startDictation(language);
      // Else a stop, a cancel, the screen's end or the next start has told native already. Not
      // told again here: that could end the session of the next start.
      if (wanted()) dispatch({ type: 'started', session });
    } catch (e) {
      if (!wanted()) return;
      const code = errorCode(e);
      dispatch({ type: 'start_failed', code });
      if (code === 'ERR_LOCKED') vault.markLocked();
    }
  }
  // The listener below outlives the render it was made in.
  const reopen = useRef(open);
  reopen.current = open;

  useEffect(() => {
    const events = MemloreCore.addListener('onDictation', (event) => {
      const before = current.current;
      const text = textToInsert(before, event);
      if (!dispatch({ type: 'event', event })) return;
      // Nothing is touched while the user speaks: the second lock must not end it.
      if (event.kind !== 'ended') noteActivity();
      if (text !== null) editor.current?.exec?.('insertText', text);
      // A change of language: only now, as the last words had to come first.
      if (before.phase === 'stopping' && current.current.phase === 'starting') {
        void reopen.current(current.current.language);
      }
    });
    return () => {
      events.remove();
      const live = isDictating(current.current.phase);
      current.current = NO_DICTATION;
      // Native has one for the whole app: never end another screen's.
      if (live) MemloreCore.cancelDictation().catch(() => {});
    };
  }, [dispatch, editor]);

  /** Shows a start in `language` and runs it. `asked` as for `open`. */
  function begin(language: DictationLanguage, asked: DictationLanguage | null): void {
    const action: DictationAction = { type: 'start', language };
    // First: native takes the calls in their order, so this never ends the new start.
    if (dropsPendingStart(current.current, action)) MemloreCore.cancelDictation().catch(() => {});
    if (dispatch(action)) void open(asked);
  }

  /** Asks for the permissions when the user was never asked. */
  function start(): void {
    const picked = languages && pickLanguage(savedLanguage(), APP_LANGUAGE, languages);
    begin(picked ?? APP_LANGUAGE, null);
  }

  /** Ends it once the last words are in the entry. Ends a start too, and a change of language. */
  function stop(): void {
    if (dispatch({ type: 'stop', next: null })) MemloreCore.stopDictation().catch(() => {});
  }

  /** Keeps the choice and goes on in it; a session that listens first gets its last words. */
  function switchLanguage(language: DictationLanguage): void {
    if (Platform.OS === 'ios') Settings.set({ [LANGUAGE_KEY]: language });
    if (current.current.phase === 'listening') {
      // Its `ended` starts the next one.
      dispatch({ type: 'stop', next: language });
      MemloreCore.stopDictation().catch(() => {});
    } else begin(language, language);
  }

  /**
   * Ends it at once, before the entry is saved for the last time or something covers it: no text
   * comes after this. `notice` tells why, when the user did not do it. Nothing when none runs.
   */
  const cancel = useCallback(
    (notice: DictationNotice | null = null): void => {
      if (dispatch({ type: 'cancel', notice })) MemloreCore.cancelDictation().catch(() => {});
    },
    [dispatch],
  );

  /**
   * The same before the saves of a lock. Not for a start: the alert that asks for the microphone
   * makes the app inactive, which saves too. A start has no text, and the lock itself ends it.
   */
  const cancelForLock = useCallback((): void => {
    if (current.current.phase !== 'starting') cancel('privacy');
  }, [cancel]);

  /** Gets Apple's speech pack for the language of `view`. It goes on when the bar is closed. */
  async function download(): Promise<void> {
    if (!dispatch({ type: 'download' })) return;
    const { language } = current.current;
    try {
      await MemloreCore.downloadDictationLanguage(language);
      dispatch({ type: 'downloaded', language });
    } catch (e) {
      dispatch({ type: 'download_failed', language, code: errorCode(e) });
    }
  }

  /** Takes a notice or the offer of a download away. */
  function close(): void {
    dispatch({ type: 'close' });
  }

  return {
    view,
    /** The microphone is open, about to open, or has just closed. */
    running: isDictating(view.phase),
    /** There is something to show. */
    shown: view.phase !== 'idle' || view.notice !== null,
    /** The language to switch to; null when the phone has no other. */
    other: languages && otherLanguage(view.language, languages),
    start,
    stop,
    switchLanguage,
    cancel,
    cancelForLock,
    download,
    close,
  };
}

export type Dictation = ReturnType<typeof useDictation>;
