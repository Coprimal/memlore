import { useEffect, useRef, useState } from 'react';
import { Alert, AppState } from 'react-native';
import { useSharedValue } from 'react-native-reanimated';

import MemloreCore, { type MemloreErrorCode, type VoiceMemoEvent } from '@/modules/memlore-core';
import { noteActivity } from '@/src/hooks/useLockSession';
import { errorCode, useVault } from '@/src/hooks/useVault';
import { t } from '@/src/i18n';
import { type MemoAction, memoReducer, type MemoView, NO_MEMO } from '@/src/lib/voiceMemo';

/** While recording, this often counts as activity: nobody touches the phone meanwhile. */
const ACTIVITY_MS = 1000;

// The starts of every screen: the answer of one that is not the last is nobody's any more.
let starts = 0;

/**
 * An entry's voice memo: recorded, played and attached natively, one at a time in the app.
 * Components use this, never the native module.
 *
 * Every tap shows in `view` at once; then the recorder's status is read, and until that answered
 * its events, sent before the tap, are left out. A memo that was attached, by `save`, a lock or the
 * background, shows in `view` only: `idle`, with the reason `saved`. `level` (0 to 1) is a shared
 * value, as it changes ten times a second.
 *
 * A screen that goes away never drops its memo: it is saved into its entry. Nothing here rejects.
 */
export function useVoiceMemo(entryId: string) {
  const vault = useVault();
  const level = useSharedValue(0);
  const [view, setView] = useState<MemoView>(NO_MEMO);
  // The same, set synchronously: a second tap or an event before the next render.
  const current = useRef<MemoView>(NO_MEMO);
  const mounted = useRef(true);
  // Calls under way; each reads the status once it has settled.
  const calls = useRef(0);
  // Bumped by each call and each read: only the newest read counts.
  const turn = useRef(0);
  // From a tap until the status was read: events are left out.
  const quiet = useRef(false);

  /** False when it changed nothing: the action does not fit the phase. */
  function dispatch(action: MemoAction): boolean {
    const next = memoReducer(current.current, action);
    if (next.phase !== 'recording') level.set(0);
    if (next === current.current) return false;
    current.current = next;
    setView(next);
    return true;
  }

  /**
   * Runs the native call of a tap that shows already; `failed` gets why it was refused. Resolves
   * with the status read after it, null when there is none or a later call reads it.
   */
  async function run(
    call: () => Promise<void>,
    failed?: (code: MemloreErrorCode | null) => void,
  ): Promise<VoiceMemoEvent | null> {
    const mine = ++turn.current;
    quiet.current = true;
    calls.current += 1;
    try {
      await call();
    } catch (e) {
      // Not once the screen is gone: the lock that refused this may be over.
      if (mounted.current) {
        const code = errorCode(e);
        if (code === 'ERR_LOCKED') vault.markLocked();
        failed?.(code);
      }
    }
    calls.current -= 1;
    // Else a later call or read does it.
    return mine === turn.current ? readStatus() : null;
  }

  /** Takes over what the recorder says now: an event can get lost while the app is suspended. */
  async function readStatus(): Promise<VoiceMemoEvent | null> {
    const mine = ++turn.current;
    quiet.current = true;
    try {
      // The status last, so that no event is newer than it.
      const owner = await MemloreCore.voiceMemoEntry();
      const status = await MemloreCore.voiceMemoStatus();
      if (mine !== turn.current || !mounted.current) return null;
      const ours = owner === entryId || status.phase === 'idle';
      // Another screen's memo: this one is over.
      dispatch({ type: 'event', event: ours ? status : { ...status, phase: 'idle', reason: null } });
      return status;
    } catch {
      // The events tell.
      return null;
    } finally {
      if (mine === turn.current) quiet.current = false;
    }
  }

  useEffect(() => {
    mounted.current = true;
    const events = MemloreCore.addListener('onVoiceMemo', (event) => {
      if (quiet.current) return;
      dispatch({ type: 'event', event });
      const recording = current.current.phase === 'recording' && event.phase === 'recording';
      if (recording) level.set(event.level);
    });
    const appState = AppState.addEventListener('change', (next) => {
      if (next !== 'active' || current.current.phase === 'idle') return;
      // A call under way reads the status itself.
      if (calls.current === 0) void readStatus();
    });
    return () => {
      mounted.current = false;
      events.remove();
      appState.remove();
      const { phase } = current.current;
      // A save could run before the start it is meant for, and a discard could end the memo that
      // another screen left: only a stop ends a start that has not settled.
      if (phase === 'starting') MemloreCore.stopVoiceMemo().catch(() => {});
      else if (phase === 'recording' || phase === 'paused' || phase === 'preview') {
        // Native stops it first. A failure leaves it to the next lock.
        MemloreCore.saveVoiceMemo()
          .catch(() => {})
          // How it ended, also when a lock was faster: an alert about it can still be up.
          .then(() => MemloreCore.voiceMemoStatus())
          .then((event) => {
            current.current = memoReducer(current.current, { type: 'event', event });
          })
          .catch(() => {});
      }
    };
  }, []);

  // Nothing is touched while the user speaks: the second lock must not end the memo.
  const recording = view.phase === 'recording';
  useEffect(() => {
    if (!recording) return;
    const timer = setInterval(noteActivity, ACTIVITY_MS);
    return () => clearInterval(timer);
  }, [recording]);

  /** Asks for the microphone when the user was never asked. */
  function start(): void {
    if (!dispatch({ type: 'start' })) return;
    const mine = ++starts;
    void run(
      async () => {
        await MemloreCore.startVoiceMemo(entryId);
        if (mine !== starts || !mounted.current) return;
        // Dropped while it started, and the stop came too late: it is this memo that goes.
        if (!dispatch({ type: 'started' })) await MemloreCore.discardVoiceMemo();
      },
      (code) => {
        if (mine === starts) dispatch({ type: 'start_failed', code });
      },
    );
  }

  function pause(): void {
    if (dispatch({ type: 'pause' })) void run(() => MemloreCore.pauseVoiceMemo());
  }

  function resume(): void {
    if (!dispatch({ type: 'resume' })) return;
    void run(
      () => MemloreCore.resumeVoiceMemo(),
      (code) => dispatch({ type: 'resume_failed', code }),
    );
  }

  /** Ends the recording: the memo can be played, saved or discarded. Ends a start too. */
  function stop(): void {
    // Only a stop ends a start that has not settled, never a discard: see the unmount above.
    const action: MemoAction = { type: current.current.phase === 'starting' ? 'discard' : 'stop' };
    if (dispatch(action)) void run(() => MemloreCore.stopVoiceMemo());
  }

  /** From the beginning, or from where `pausePlayback` stopped it. */
  function play(): void {
    if (dispatch({ type: 'play' })) void run(() => MemloreCore.playVoiceMemo());
  }

  function pausePlayback(): void {
    if (dispatch({ type: 'pause_playback' })) void run(() => MemloreCore.pauseVoicePlayback());
  }

  /** Attaches the memo to its entry; from `recording` and `paused` too. */
  function save(): void {
    if (!dispatch({ type: 'save' })) return;
    void run(
      async () => {
        await MemloreCore.saveVoiceMemo();
        if (mounted.current) dispatch({ type: 'saved' });
      },
      (code) => dispatch({ type: 'save_failed', code }),
    );
  }

  /**
   * Deletes the memo. False, and native is not asked, when this screen has none to delete: it is
   * over or being saved, it has not started, or the screen is gone. `endReason` may then say why.
   */
  function discard(): boolean {
    const { phase } = current.current;
    const live = phase === 'recording' || phase === 'paused' || phase === 'preview';
    if (!mounted.current || !live) return false;
    dispatch({ type: 'discard' });
    void run(() => MemloreCore.discardVoiceMemo()).then((status) => {
      // A discarded memo ends without a reason: native had saved this one while the app was away.
      if (status?.phase !== 'idle' || status.reason !== 'saved') return;
      if (dispatch({ type: 'already_saved' })) tellAlreadySaved();
    });
    return true;
  }

  /** How the last memo ended, as of now and not of the last render; null when it is not known. */
  function endReason(): MemoView['reason'] {
    return current.current.phase === 'idle' ? current.current.reason : null;
  }

  return { view, level, start, pause, resume, stop, play, pausePlayback, save, discard, endReason };
}

export type VoiceMemo = ReturnType<typeof useVoiceMemo>;

/** The user agreed to discard a memo that was saved before they did; never which entry it is in. */
export function tellAlreadySaved(): void {
  Alert.alert(t('mobile.voice.already_saved_title'), t('mobile.voice.already_saved_body'));
}

/** True once after a memo was lost before it could be saved; false while the vault is locked. */
export function takeLostMemo(): Promise<boolean> {
  // Only a notice: never an error of its own.
  return MemloreCore.takeLostVoiceMemo().catch(() => false);
}

/** Tells of a lost memo, once however often it is called; never which entry it was for. */
export async function tellLostMemo(): Promise<void> {
  if (await takeLostMemo()) Alert.alert(t('mobile.voice.lost_title'), t('mobile.voice.lost_body'));
}
