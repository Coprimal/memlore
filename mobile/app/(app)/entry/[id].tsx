import {
  Stack,
  useFocusEffect,
  useLocalSearchParams,
  usePreventRemove,
  useRouter,
} from 'expo-router';
import { useHeaderHeight } from 'expo-router/react-navigation';
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  Alert,
  Keyboard,
  KeyboardAvoidingView,
  Linking,
  Platform,
  TextInput,
  type TextInputInstance,
  useWindowDimensions,
  View,
} from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import EntryEditorDom, {
  type EditorLabels,
  type EntryEditorHandle,
  type FormatState,
} from '@/editor/EntryEditorDom';
import type { InsertMediaItem } from '@/editor/editorCommands';
import { type SetContentPayload, templateBody } from '@/editor/templateBody';
import type {
  DictationLanguage,
  EntryMedia,
  MemloreErrorCode,
  Template,
} from '@/modules/memlore-core';
import { AttachmentStrip, useEditorMedia } from '@/src/components/AttachmentStrip';
import { DictationBar } from '@/src/components/DictationBar';
import { EditorToolbar } from '@/src/components/EditorToolbar';
import { EntryMeta } from '@/src/components/EntryMeta';
import { EntryPlaceholder, placeholderBody } from '@/src/components/EntryPlaceholder';
import { ErrorText } from '@/src/components/ErrorText';
import { PasswordSheet } from '@/src/components/PasswordSheet';
import { FadeAway } from '@/src/components/ui/FadeAway';
import { IconButton } from '@/src/components/ui/IconButton';
import { type Menu, MenuSheet } from '@/src/components/ui/MenuSheet';
import { VoiceMemoSheet } from '@/src/components/VoiceMemoSheet';
import { useDictation } from '@/src/hooks/useDictation';
import {
  type EntryFlags,
  getCachedRow,
  useEntryActions,
  useEntryDetail,
} from '@/src/hooks/useEntries';
import { useEntryDoc } from '@/src/hooks/useEntryDoc';
import { type AddMediaResult, useEntryMedia } from '@/src/hooks/useEntryMedia';
import { useLargeText } from '@/src/hooks/useLargeText';
import { lastActivityAt, noteActivity, useLockSession } from '@/src/hooks/useLockSession';
import { useTemplateLookup } from '@/src/hooks/useTemplates';
import { useTheme } from '@/src/hooks/useTheme';
import { errorCode, useVault } from '@/src/hooks/useVault';
import { type PendingRestore, takePendingRestore } from '@/src/hooks/useVersions';
import { tellLostMemo, useVoiceMemo } from '@/src/hooks/useVoiceMemo';
import { t } from '@/src/i18n';
import { registerFlusher } from '@/src/lib/flushRegistry';
import { tapLight } from '@/src/lib/haptics';
import { OPEN_TIMING, type OpenMarks, startOpenTiming } from '@/src/lib/openTiming';
import { clearPendingRestore } from '@/src/lib/pendingRestore';
import { useEditorTheme } from '@/src/theme/editorTheme';
import { typeCap } from '@/src/theme/unistyles';

/** How long "Entry not found" stays readable before the screen goes back. */
const NOT_FOUND_BACK_MS = 1000;
/** The placeholder goes even if the editor never says it is ready. */
const OVERLAY_FALLBACK_MS = 8000;
/** From `onReady` to the placeholder's end: the WebView paints its first frame a little later. */
const FIRST_PAINT_MS = 50;
/** A title being typed is saved once it has not changed for this long. */
const TITLE_SAVE_DEBOUNCE_MS = 800;
/** Leaving waits at most this long for the title and body saves. */
const FLUSH_CAP_MS = 3000;
/**
 * With less than this above the keyboard (at the default text size), title, meta rows, strip and
 * toolbar leave no line for the text: the meta rows then go while it is typed. The iPhone SE
 * and mini, and larger text on the others. With large text, where a title has several lines, it
 * goes too, and the meta rows also leave their room to a title that is typed. Pulling the text
 * back to its top opens them again, until the text leaves the top or the keyboard goes.
 */
const WRITING_ROOM = 480;
/** How many lines a title takes before it scrolls; with large text, as many as there is room for. */
const TITLE_LINES = 3;
/** The DOM side only reports these; checked again before handing a URL to iOS. */
const EXTERNAL_URL = /^(https?:|mailto:)/i;
/** The engine's refusal to lock an entry in Trash (desktop `trashedEntryError.ts`). */
const TRASHED_ENTRY_MESSAGE = 'entry is in Trash; restore it to edit';

// One object: each new one would cross to the WebView.
const EDITOR_LABELS: EditorLabels = {
  body: t('mobile.entry.body_label'),
  readOnly: t('mobile.entry.read_only'),
  hint: t('editor:placeholder'),
};

/** What a successful reveal retries: both reads, or the lock change or media open refused. */
type RevealFor = 'read' | 'lock' | 'unlock' | 'media';

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** Says the restore failed, unless the lock screen (ERR_LOCKED) already shows. */
function restoreFailed(code: MemloreErrorCode | null = null) {
  if (code === 'ERR_LOCKED') return;
  Alert.alert(t('editor:versionHistory.restore_failed'));
}

/** "In Trash" for the engine's refusal of an entry in Trash, else the generic error. */
function lockFailedMessage(e: unknown): string {
  const message =
    typeof e === 'object' && e !== null && 'message' in e && typeof e.message === 'string'
      ? e.message
      : '';
  if (message.includes(TRASHED_ENTRY_MESSAGE)) return t('editor:panel.trashed_banner');
  return t('mobile.error');
}

/** Why a media item did not open; null for ERR_LOCKED (the lock screen already shows). */
function mediaErrorText(code: MemloreErrorCode): string | null {
  if (code === 'ERR_LOCKED') return null;
  // TODO(later): only a short list of file types opens on the phone (docs/LATER.md
  // "Mobile media: only some file types open on the phone").
  if (code === 'ERR_MEDIA_NOT_PREVIEWABLE') return t('mobile.media.not_previewable');
  if (code === 'ERR_MEDIA_UNAVAILABLE') return t('mobile.media.unavailable');
  return t('mobile.media.open_failed');
}

/** Why nothing was attached; null for ERR_LOCKED (the lock screen already shows). */
function addMediaErrorText(code: MemloreErrorCode, limitMb: number | null): string | null {
  if (code === 'ERR_LOCKED') return null;
  if (code === 'ERR_MEDIA_TOO_LARGE' && limitMb !== null) {
    return t('mobile.media.too_large', { limitMb });
  }
  return t('mobile.media.add_failed');
}

/** The `insertMedia` items of new media, by the strip's rule (an SVG is a plain file: no node). */
function insertItems(added: EntryMedia[]): InsertMediaItem[] {
  return added.flatMap(({ id, fileType }) => {
    const type = fileType.toLowerCase();
    if (type.startsWith('image/svg')) return [];
    const kind = (['image', 'video', 'audio'] as const).find((k) => type.startsWith(`${k}/`));
    return kind ? [{ mediaId: id, kind }] : [];
  });
}

/**
 * One entry: its title field and meta row above the DOM editor. All three
 * paint in the push's frame from the list's row cache (then from `getEntry`):
 * the title and the meta row take no input until `getEntry` answered, and the
 * placeholder lies over the editor until it says it is ready. Leaving (Back,
 * swipe back) first saves the title and flushes the editor; Move to Trash
 * (header menu) leaves without it. A `template` param (a new entry from the
 * template picker) fills the body once the editor is ready, only while it is
 * still empty; the title is left alone. Version history (header menu) opens at
 * once while it saves; a restore confirmed there runs here on return, after a
 * snapshot of the current content (desktop EditorPanel).
 *
 * Media: the editor draws the inline items and the strip under it lists them
 * all; a tap on either opens the item in the native viewer (`openItem`), and
 * a failure shows above the strip. The toolbar attaches photos and videos
 * (`attachMedia`): their nodes are saved at once, and what the saved entry does
 * not show in the end is deleted when the screen leaves. It also records a voice
 * memo (`startMemo`), which native attaches by itself: it is only in the strip,
 * never in the text, and a long press there offers to delete it (`openMemoMenu`).
 * Dictation (`toggleDictation`) writes into the text. It goes on
 * without the keyboard. The date, mood, journal and tags sheets and the alert that opens a
 * link stop it, and its last words still come. The menus (attach too), the password sheets,
 * the link prompt, the media viewer, a voice memo, version history and its restore, Move to
 * Trash, leaving and a lock cancel it, without them. None starts while an item is opening
 * or attached.
 *
 * Second lock: Lock entry / Unlock entry (header menu, only while a second-lock
 * password is set). A read refused with ERR_SECOND_LOCK_REQUIRED (a covered
 * entry) shows the reveal sheet and reads once more after a reveal; a cancel,
 * or a second refusal, leaves. A locked entry while not revealed (a re-lock,
 * or a lock while not revealed) shows nothing and leaves without saving.
 *
 * Invisible vault: Add to invisible vault / Remove from invisible (header
 * menu). Adding with no vault open asks for a vault password first (open or
 * silently create) and continues after; on a locked entry a confirmation says
 * its second lock is removed (engine rule). The entry stays shown while its
 * vault is open; once the vault closes it shows nothing and leaves without
 * saving, like a hidden locked entry. Any refusal is the generic "Unable to
 * update".
 */
export default function EntryScreen() {
  const params = useLocalSearchParams<{ id: string; template?: string | string[] }>();
  const id = params.id;
  // A repeated param arrives as an array: only a single id names a template.
  const templateId = typeof params.template === 'string' ? params.template : undefined;
  // It opened with one: no hint to write before the template's body comes.
  const [fromTemplate] = useState(templateId !== undefined);
  // Timing build only (openTiming.ts), and only the first read: not again after a reveal.
  const [timing] = useState(() => {
    if (!OPEN_TIMING) return null;
    const open = startOpenTiming('render');
    // The finger on the row: the root view notes every touch.
    open.add({ touch: lastActivityAt() });
    return open;
  });
  const [timingTable, setTimingTable] = useState('pending');
  const router = useRouter();
  const vault = useVault();
  const { theme } = useTheme();
  const { fontScale } = useWindowDimensions();
  const large = useLargeText();
  // The keyboard's frame is in window coordinates; this screen starts below the header.
  const headerHeight = useHeaderHeight();
  const session = useLockSession();
  const row = getCachedRow(id);
  // Bumped after a reveal: both reads run once more.
  const [attempt, setAttempt] = useState(0);
  // Both reads start in the same frame and run in parallel.
  const entry = useEntryDetail(id, attempt);
  const doc = useEntryDoc(id, attempt);
  const actions = useEntryActions(id, entry.detail);
  const media = useEntryMedia(id);
  const editorMedia = useEditorMedia(media);
  const inlineMedia = entry.detail?.inlineMedia;
  const mediaSizes = useMemo(
    () => Object.fromEntries((inlineMedia ?? []).map((item) => [item.mediaId, item])),
    [inlineMedia],
  );
  const editorTheme = useEditorTheme();
  // The current one: a list read for an older lock state is dropped, and an
  // open can outlast a reveal or re-lock.
  const reloadMedia = useRef(media.reload);
  reloadMedia.current = media.reload;
  const notFound = entry.notFound || doc.status === 'notFound' || actions.notFound;
  const lockRequired = !notFound && (entry.lockRequired || doc.status === 'lockRequired');
  const failed = !notFound && !lockRequired && (entry.failed || doc.status === 'failed');
  // From a lock change here (the stored state, its journal's lock included).
  const [lockedNow, setLockedNow] = useState<boolean | null>(null);
  const locked = lockedNow ?? entry.detail?.isLocked ?? false;
  // The same for a vault move here (its journal's invisibility included).
  const [invisibleNow, setInvisibleNow] = useState<boolean | null>(null);
  const invisible = invisibleNow ?? entry.detail?.isInvisible ?? false;
  // Hidden again (a re-lock, or its vault closed): nothing of it may show, and the screen leaves.
  const hidden = (locked && !session.revealed) || (invisible && !session.vaultOpen);
  // The reveal sheet is open, and for what; `revealed` says the reveal succeeded.
  const [revealFor, setRevealFor] = useState<RevealFor | null>(null);
  const revealed = useRef(false);
  // The vault password sheet is open; `vaultOpened` says a vault opened.
  const [vaultSheet, setVaultSheet] = useState(false);
  const vaultOpened = useRef(false);
  // The change to run once a sheet has slid away after a reveal or a vault open.
  const afterReveal = useRef<(() => void) | null>(null);
  // The media item whose open was refused for want of the reveal.
  const refusedMedia = useRef<string | null>(null);
  // An item is opening: another tap is ignored.
  const openingItem = useRef(false);
  // The same for an attach, from its call to its answer: `media.adding` comes a render later.
  // Says where from: what the camera took is in no library, so a leave asks before it is lost.
  const attaching = useRef<'library' | 'camera' | null>(null);
  // The voice memo being deleted: a tap does not open it any more.
  const deletingMemo = useRef<string | null>(null);
  // The voice memo being recorded, and its sheet.
  const memo = useVoiceMemo(id);
  const { phase: memoPhase, reason: memoReason, error: memoError } = memo.view;
  const [memoSheet, setMemoSheet] = useState(false);
  // Why the last tapped media item did not open.
  const [mediaError, setMediaError] = useState<string | null>(null);
  // The reads already ran once more after a reveal.
  const readRetried = useRef(false);

  const editorRef = useRef<EntryEditorHandle>(null);
  const dictation = useDictation(editorRef);
  const { cancel: cancelDictation, cancelForLock: cancelDictationForLock } = dictation;
  const stopDictation = useRef(dictation.stop);
  stopDictation.current = dictation.stop;
  // For what neither saves nor moves the selection: the last words still go into the text.
  const finishDictation = useCallback(() => stopDictation.current(), []);
  const [overlay, setOverlay] = useState(true);
  const overlayTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  // From `onReady`: null until the editor is ready, false when it opened read-only.
  const [editable, setEditable] = useState<boolean | null>(null);
  // The same, for callbacks that must not wait for a render.
  const editableRef = useRef<boolean | null>(null);
  // A restore taken on focus before the editor was ready: run by `onReady`.
  const parkedRestore = useRef<PendingRestore | null>(null);
  // From `onFormatState`: the toolbar shows while `focused`.
  const [format, setFormat] = useState<FormatState | null>(null);
  // Its top edge in the window; null while it is down.
  const [keyboardTop, setKeyboardTop] = useState<number | null>(null);
  const keyboardUp = keyboardTop !== null;
  const [menu, setMenu] = useState<Menu | null>(null);
  // A tap on the placeholder: focus the editor once it is ready.
  const pendingFocus = useRef(false);
  const lookupTemplate = useTemplateLookup();
  // The `template` param's row: undefined while it is read, null when gone.
  const [template, setTemplate] = useState<Template | null | undefined>(undefined);
  const templateApplied = useRef(false);

  // The title as typed; null until `getEntry` answered (the field is read-only till then).
  const [title, setTitle] = useState<string | null>(null);
  const [titleFocused, setTitleFocused] = useState(false);
  // The keyboard that is up was raised by the title or the text, not by a sheet's field: the
  // fold hides the view that holds the sheets, and iOS would take them away with it.
  const [writing, setWriting] = useState(false);
  // The text was pulled back to its top: what folded for it is open (see `WRITING_ROOM`).
  const [topOpen, setTopOpen] = useState(false);
  const titleRef = useRef<string | null>(null);
  const titleInput = useRef<TextInputInstance>(null);
  // The title last saved (or read); null when unknown, so the next flush saves.
  const savedTitle = useRef<string | null>(null);
  const titleTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  // Title saves run one after the other; this never rejects.
  const titleSaving = useRef<Promise<void>>(Promise.resolve());
  // Callers waiting for the editor's next `onFlushed`.
  const flushWaiters = useRef(new Set<() => void>());
  const [leaving, setLeaving] = useState(false);
  const flushing = useRef(false);
  // Moved to Trash: the leave must not save (the entry is gone).
  const trashed = useRef(false);
  // Hidden by the second lock: the leave must not save (the gate refuses it).
  const gone = useRef(false);
  const mounted = useRef(true);
  // Media attached on this screen: on leaving, those the entry does not show go.
  const attachedIds = useRef<string[]>([]);
  // The save right after an attach; never rejects.
  const attachFlush = useRef<Promise<boolean>>(Promise.resolve(true));

  // In effects, as the compiler may keep what a render worked out.
  useLayoutEffect(() => {
    if (entry.detail) timing?.mark('entryRead');
  }, [timing, entry.detail]);
  // The document was read right before: its render mounts the editor.
  useLayoutEffect(() => {
    if (doc.status === 'ready') timing?.mark('editorMounted');
  }, [timing, doc.status]);
  // Again for an `onReady` that comes after the fallback.
  useLayoutEffect(() => {
    if (!timing || overlay) return;
    timing.mark('placeholderHidden');
    setTimingTable(timing.table());
  }, [timing, overlay, editable]);

  useEffect(() => {
    if (!notFound) return;
    const timer = setTimeout(() => {
      if (router.canGoBack()) router.back();
      else router.replace('/');
    }, NOT_FOUND_BACK_MS);
    return () => clearTimeout(timer);
  }, [notFound, router]);

  // Again for each read after a reveal.
  useEffect(() => {
    setOverlay(true);
    overlayTimer.current = setTimeout(() => setOverlay(false), OVERLAY_FALLBACK_MS);
    return () => {
      if (overlayTimer.current) clearTimeout(overlayTimer.current);
    };
  }, [attempt]);

  // The strip shrinks to its compact tiles while the keyboard is up, whichever
  // field raised it (it stays: entry-attach-photo.yaml reads `attachment-0` there).
  useEffect(() => {
    const show = Keyboard.addListener('keyboardWillShow', (event) =>
      setKeyboardTop(event.endCoordinates.screenY),
    );
    const hide = Keyboard.addListener('keyboardWillHide', () => {
      setKeyboardTop(null);
      setWriting(false);
      setTopOpen(false);
    });
    return () => {
      show.remove();
      hide.remove();
    };
  }, []);

  // The memo is over, by a tap, a lock or a trip to the background, or its start was given up:
  // nothing is left to show. Only an error keeps its sheet.
  useEffect(() => {
    if (memoPhase !== 'idle' || memoError !== null) return;
    setMemoSheet(false);
    // By the Save button, a lock or the background.
    if (memoReason === 'saved') void reloadMedia.current();
    // The layout asks only at an unlock and on a return to the app.
    else if (memoReason === 'lost') void tellLostMemo();
  }, [memoPhase, memoReason, memoError]);

  // Also where the screen shows no bar: never an open microphone without one.
  const canDictate = editable === true && !hidden && !lockRequired && !notFound && !failed;
  useEffect(() => {
    if (!canDictate) cancelDictation('read_only');
  }, [canDictate, cancelDictation]);

  /** Leaves at once, without saving: the entry is hidden by the second lock. */
  const leaveHidden = useCallback(() => {
    // Once: a second back would pop the screen below.
    if (gone.current) return;
    gone.current = true;
    // A restore confirmed for it must not run on a later open.
    clearPendingRestore(id);
    setLeaving(true);
    if (router.canGoBack()) router.back();
    else router.replace('/');
  }, [id, router]);

  // Only while focused: with version history on top, a back would pop that
  // screen instead; this one then leaves when it gets the focus back.
  useFocusEffect(
    useCallback(() => {
      if (hidden) leaveHidden();
    }, [hidden, leaveHidden]),
  );

  // A covered entry: ask for the reveal, then read once more. A second
  // refusal after a reveal leaves (one retry). Not keyed on `attempt`: the
  // retry's first render still carries the old refusal.
  useEffect(() => {
    if (!lockRequired) return;
    if (readRetried.current) {
      leaveHidden();
      return;
    }
    revealed.current = false;
    setRevealFor('read');
  }, [lockRequired, leaveHidden]);

  // A body read before the detail read was refused (a re-lock in between)
  // must not stay held: the retry after a reveal reads it again.
  useEffect(() => {
    if (entry.lockRequired) doc.discard();
  }, [entry.lockRequired, doc.discard]);

  useEffect(() => {
    if (!entry.detail) return;
    const stored = entry.detail.title ?? '';
    savedTitle.current = stored;
    titleRef.current = stored;
    setTitle(stored);
  }, [entry.detail]);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      if (titleTimer.current) clearTimeout(titleTimer.current);
    };
  }, []);

  // Read in parallel with the entry, so applying waits only for the editor.
  useEffect(() => {
    if (!templateId) return;
    let live = true;
    void lookupTemplate(templateId).then((row) => {
      if (live) setTemplate(row);
    });
    return () => {
      live = false;
    };
  }, [templateId, lookupTemplate]);

  // Once per screen, when both the editor and the row are ready. The DOM side
  // applies it only to an empty body, so a reopen never applies it twice.
  useEffect(() => {
    if (templateApplied.current || !templateId || editable === null) return;
    if (editable && template === undefined) return;
    templateApplied.current = true;
    const body = editable && template ? templateBody(template, t) : null;
    if (body) {
      const payload: SetContentPayload = { ...body, onlyIfEmpty: true };
      editorRef.current?.exec?.('setContent', JSON.stringify(payload));
    }
    router.setParams({ template: undefined });
  }, [templateId, editable, template, router]);

  // A long title stays scrolled to where it was typed: once left, it shows its start again. Not
  // from `onBlur`, where iOS drops the call if the last change of the text is not rendered yet.
  useEffect(() => {
    if (!titleFocused) titleInput.current?.setSelection(0, 0);
  }, [titleFocused]);

  /** Saves the typed title now if it changed; resolves once every title save ended. */
  const flushTitle = useCallback((): Promise<void> => {
    if (titleTimer.current) clearTimeout(titleTimer.current);
    titleTimer.current = null;
    const value = titleRef.current;
    if (value !== null && value !== savedTitle.current) {
      savedTitle.current = value;
      titleSaving.current = titleSaving.current
        .then(() => doc.saveTitle(id, value))
        .catch(() => {
          // Saved again on the next flush (useEntryDoc already handled the error).
          if (savedTitle.current === value) savedTitle.current = null;
        });
    }
    return titleSaving.current;
  }, [id, doc.saveTitle]);

  /**
   * Asks the editor to save what its debounce holds and resolves true on its
   * `onFlushed` (the save ended, maybe failed: see `doc.lastSaveError`), false
   * after `FLUSH_CAP_MS`; true at once when the editor has not registered its
   * handle yet (nothing typed). Any `onFlushed` answers every flush waiting:
   * two flushes overlap only within one leave, lock, or history round trip.
   */
  // TODO(later): expo/dom can log an unhandled DomWebView rejection after Back
  // (docs/LATER.md "Mobile M3a notes").
  const flushEditor = useCallback((): Promise<boolean> => {
    const flush = editorRef.current?.flush;
    if (!flush) return Promise.resolve(true);
    return new Promise<boolean>((resolve) => {
      const finish = (flushed: boolean) => {
        clearTimeout(timer);
        flushWaiters.current.delete(answered);
        resolve(flushed);
      };
      const answered = () => finish(true);
      const timer = setTimeout(() => finish(false), FLUSH_CAP_MS);
      flushWaiters.current.add(answered);
      flush();
    });
  }, []);

  /**
   * Title and body saved (or the cap passed): true once the editor answered
   * its flush in time. After an attach's own flush, whose answer would count
   * for this one too.
   */
  const flushEntry = useCallback(async (): Promise<boolean> => {
    // A trashed or hidden entry is never saved again (the engine refuses it anyway).
    if (trashed.current || gone.current) return false;
    const saves = Promise.all([flushTitle(), attachFlush.current.then(flushEditor)]);
    return Promise.race([
      saves.then(([, flushed]) => flushed),
      delay(FLUSH_CAP_MS).then(() => false),
    ]);
  }, [flushTitle, flushEditor]);

  // Save before lock: every lock flushes this entry first while it is open.
  useEffect(
    () =>
      registerFlusher(async () => {
        cancelDictationForLock();
        await flushEntry();
      }),
    [flushEntry, cancelDictationForLock],
  );

  // Back and swipe back wait for the saves. Never while locked: the lock's
  // removal of this screen must go through at once.
  usePreventRemove(vault.status === 'unlocked' && !leaving && !notFound, ({ repeat }) => {
    // `leaving` from a trash or a hide may not have rendered yet: let the pop through.
    if (trashed.current || gone.current) {
      repeat();
      return;
    }
    if (flushing.current) return;
    unlessTaking(() => leave(repeat));
  });

  /**
   * Runs `go`, which closes the entry, at once; while a take of the camera is converted and added,
   * only after the user agreed to lose it: its answer would come to a closed entry, which deletes
   * it. A lock, a re-lock and a vault close never get here (see above).
   */
  function unlessTaking(go: () => void) {
    if (attaching.current !== 'camera') {
      go();
      return;
    }
    Alert.alert(t('mobile.media.leave_title'), t('mobile.media.leave_body'), [
      { text: t('mobile.media.leave_stay'), style: 'cancel' },
      {
        text: t('editor:voice_memo.discard_confirm'),
        style: 'destructive',
        onPress: () => {
          // A lock or a re-lock can have taken the screen away under the alert.
          if (mounted.current && !gone.current && !flushing.current) go();
        },
      },
    ]);
  }

  /** Saves, then goes: `repeat` is the navigation that was held back. */
  function leave(repeat: () => void) {
    flushing.current = true;
    cancelDictation();
    void flushEntry().then((flushed) => {
      // A lock during the flush already removed the screen.
      if (!mounted.current) return;
      // Only after a save that ended well: one that lands later could still show
      // them. The next lock deletes what is left here.
      if (flushed && doc.lastSaveError() === null) {
        void media.removeUnreferenced(attachedIds.current);
        attachedIds.current = [];
      }
      setLeaving(true);
      repeat();
    });
  }

  const onFlushed = useCallback(async () => {
    for (const done of [...flushWaiters.current]) done();
  }, []);

  /**
   * Desktop's restore: the body is saved, then the stored content is kept as
   * a version (none when blank, as desktop), then the version replaces the
   * body as an edit. A save that failed or did not end within the cap, a
   * failed snapshot or a failed read aborts with nothing changed: the
   * snapshot reads the STORED doc, so restoring over unsaved edits would lose
   * them from every version. The editor answers the restore with `onRestored`.
   */
  const runRestore = useCallback(
    async (restore: PendingRestore) => {
      cancelDictation();
      const flushed = await flushEditor();
      if (!mounted.current) return;
      const saveError = doc.lastSaveError();
      if (!flushed || saveError !== null) {
        // ERR_NOT_FOUND: "Entry not found" already says so.
        if (saveError !== 'ERR_NOT_FOUND') restoreFailed(saveError);
        return;
      }
      let kept: string | null;
      try {
        kept = await doc.snapshot();
      } catch (e) {
        // Locked or gone: the lock screen or "Entry not found" already says so.
        const code = errorCode(e);
        if (mounted.current && code !== 'ERR_LOCKED' && code !== 'ERR_NOT_FOUND') {
          restoreFailed();
        }
        return;
      }
      // Its first save must not keep the same content again.
      if (kept !== null) doc.markSnapshotTaken();
      const read = await doc.versionContent(restore.versionId);
      if (!mounted.current) return;
      if ('error' in read) {
        restoreFailed(read.error);
        return;
      }
      const exec = editorRef.current?.exec;
      if (!exec) {
        restoreFailed();
        return;
      }
      exec('restoreVersion', read.b64);
    },
    [
      cancelDictation,
      flushEditor,
      doc.lastSaveError,
      doc.snapshot,
      doc.markSnapshotTaken,
      doc.versionContent,
    ],
  );

  // Back from version history: `take` empties the mailbox, so a restore runs
  // once (one left for another entry is dropped). Only an editable editor
  // restores; until the editor is ready the restore waits for `onReady`.
  useFocusEffect(
    useCallback(() => {
      const restore = takePendingRestore(id);
      if (!restore) return;
      if (editableRef.current === null) parkedRestore.current = restore;
      else if (editableRef.current) void runRestore(restore);
      else restoreFailed();
    }, [id, runRestore]),
  );

  const onReady = useCallback(
    async (canEdit: boolean, marks?: OpenMarks) => {
      if (timing) {
        timing.mark('readyReceived');
        timing.add(marks);
      }
      editableRef.current = canEdit;
      setEditable(canEdit);
      if (overlayTimer.current) clearTimeout(overlayTimer.current);
      overlayTimer.current = setTimeout(() => setOverlay(false), FIRST_PAINT_MS);
      const restore = parkedRestore.current;
      parkedRestore.current = null;
      if (restore) {
        if (canEdit) void runRestore(restore);
        else restoreFailed();
      }
      if (!pendingFocus.current || !canEdit) return;
      pendingFocus.current = false;
      editorRef.current?.exec?.('focusEnd');
    },
    [runRestore, timing],
  );

  const onRestored = useCallback(async (ok: boolean) => {
    if (!ok) restoreFailed();
  }, []);

  const onFormatState = useCallback(async (state: FormatState) => {
    setFormat(state);
    if (state.focused) setWriting(true);
  }, []);

  const onTop = useCallback(async (atTop: boolean) => setTopOpen(atTop), []);

  // Typing is activity for the second lock's idle re-lock (throttled by the editor).
  const onEditorActivity = useCallback(async () => noteActivity(), []);

  const exec = useCallback<EntryEditorHandle['exec']>((cmd, arg) => {
    editorRef.current?.exec?.(cmd, arg);
  }, []);

  const onLinkPress = useCallback(async (url: string) => {
    if (!EXTERNAL_URL.test(url)) return;
    finishDictation();
    Alert.alert(t('mobile.link.open_title'), url, [
      { text: t('common:confirm_dialog.cancel'), style: 'cancel' },
      {
        text: t('mobile.link.open'),
        onPress: () => void Linking.openURL(url).catch(() => {}),
      },
    ]);
  }, [finishDictation]);

  /**
   * Opens a media item tapped in the strip or the editor; true once its viewer
   * is up. A failure shows its reason above the strip; a refusal for want of
   * the reveal shows the sheet and tries once more after a reveal.
   */
  const openItem = useCallback(
    async (mediaId: string, retried = false): Promise<boolean> => {
      if (openingItem.current || deletingMemo.current === mediaId) return false;
      openingItem.current = true;
      // The viewer covers the bar, and plays no sound while the microphone is open.
      cancelDictation();
      setMediaError(null);
      const code = await media.open(mediaId);
      openingItem.current = false;
      if (code === null) {
        // Its file is on the phone now: a tile without a picture asks again.
        void reloadMedia.current();
        return true;
      }
      if (!mounted.current) return false;
      if (code === 'ERR_SECOND_LOCK_REQUIRED' && !retried) {
        refusedMedia.current = mediaId;
        revealed.current = false;
        setRevealFor('media');
        return false;
      }
      setMediaError(mediaErrorText(code));
      return false;
    },
    [media.open, cancelDictation],
  );

  // The editor's tap: it must reject when nothing opened, or the node loads again.
  const openMedia = useCallback(
    async (mediaId: string) => {
      if (!(await openItem(mediaId))) throw new Error('not opened');
    },
    [openItem],
  );

  /**
   * Attaches what `add` brings: the nodes go in and are saved at once (a lock
   * deletes media the stored entry does not show), then the strip reads again.
   * When the entry is no longer open for editing (the user left, or is
   * leaving, which a take `from` the camera asks about first), the new media is deleted instead; after a lock that call is
   * refused, and the lock already deleted it.
   */
  const attachMedia = useCallback(
    async (from: 'library' | 'camera', add: () => Promise<AddMediaResult>) => {
      const closed = () => !mounted.current || flushing.current || trashed.current || gone.current;
      if (closed() || attaching.current) return;
      attaching.current = from;
      cancelDictation();
      setMediaError(null);
      const result = await add();
      attaching.current = null;
      if ('error' in result) {
        if (mounted.current) setMediaError(addMediaErrorText(result.error, result.limitMb));
        return;
      }
      const { added } = result;
      if (added.length === 0) return;
      const ids = added.map((item) => item.id);
      const editorExec = editorRef.current?.exec;
      if (closed() || !editorExec || !editableRef.current) {
        void media.removeUnreferenced(ids);
        return;
      }
      attachedIds.current.push(...ids);
      editorExec('insertMedia', JSON.stringify(insertItems(added)));
      attachFlush.current = flushEditor();
      await attachFlush.current;
      if (mounted.current) void reloadMedia.current();
    },
    [media.removeUnreferenced, flushEditor, cancelDictation],
  );

  /** Opens the recorder's sheet, already starting. */
  function startMemo() {
    // First: native would end it too, and the bar would say that the microphone was taken.
    cancelDictation();
    setMediaError(null);
    setMemoSheet(true);
    memo.start();
  }

  function toggleDictation() {
    if (dictation.running) {
      tapLight();
      dictation.stop();
      return;
    }
    // Until the viewer is up: it would hide the open microphone. So would a picker, and an
    // attach inserts at the caret. The key is disabled then, but only from the next render on.
    if (openingItem.current || attaching.current) return;
    tapLight();
    dictation.start();
  }

  /** The bar's language chip, which starts too: it can still be there with a notice. */
  function switchDictation(language: DictationLanguage) {
    if (openingItem.current || attaching.current) return;
    dictation.switchLanguage(language);
  }

  /** The toolbar's attach button: where the photo or video comes from, or a recording. */
  function openAttach() {
    cancelDictation();
    setMenu({
      title: t('mobile.media.attach'),
      items: [
        {
          symbol: 'photo.on.rectangle',
          label: t('mobile.media.photo_library'),
          // The menu has gone by now; one frame more to be sure, then the picker.
          onPress: () => void requestAnimationFrame(() => void attachMedia('library', media.pick)),
        },
        ...(media.cameraAvailable
          ? [
              {
                symbol: 'camera' as const,
                label: t('mobile.media.camera'),
                onPress: () =>
                  void requestAnimationFrame(() => void attachMedia('camera', media.capture)),
              },
            ]
          : []),
        // After the menu has gone, as above; the sheet is the app's own.
        { symbol: 'mic', label: t('mobile.voice.record'), onPress: startMemo },
      ],
    });
  }

  /** A voice memo's menu in the strip. `name` is its tile's. */
  function openMemoMenu(mediaId: string, name: string) {
    // The viewer would come up over the menu, and play what is being deleted.
    if (openingItem.current || deletingMemo.current !== null) return;
    tapLight();
    cancelDictation();
    setMenu({
      title: name,
      items: [
        {
          symbol: 'trash',
          hue: 'danger',
          label: t('mobile.voice.delete'),
          onPress: () => confirmDeleteMemo(mediaId),
        },
      ],
    });
  }

  function confirmDeleteMemo(mediaId: string) {
    Alert.alert(t('mobile.voice.delete_title'), t('mobile.voice.delete_body'), [
      { text: t('common:confirm_dialog.cancel'), style: 'cancel' },
      {
        text: t('nav:tag_editor.delete'),
        style: 'destructive',
        onPress: () => void deleteMemo(mediaId),
      },
    ]);
  }

  /** Its tile goes once it is deleted; a failure shows above the strip. */
  async function deleteMemo(mediaId: string) {
    // The alert can outlast the screen, or a re-lock that hides the entry.
    if (!mounted.current || gone.current || deletingMemo.current !== null) return;
    deletingMemo.current = mediaId;
    setMediaError(null);
    const code = await media.deleteMemo(mediaId);
    deletingMemo.current = null;
    if (!mounted.current) return;
    if (code === null) void reloadMedia.current();
    // The lock screen already says so.
    else if (code !== 'ERR_LOCKED') setMediaError(t('mobile.error'));
  }

  /** `actions.trash()` saves the open edits first; on success the screen goes back. */
  const moveToTrash = useCallback(async () => {
    cancelDictation();
    if (!(await actions.trash())) return;
    // A lock during the trash's flush already removed the screen.
    if (!mounted.current) return;
    trashed.current = true;
    setLeaving(true);
    if (router.canGoBack()) router.back();
    else router.replace('/');
  }, [actions.trash, router, cancelDictation]);

  /**
   * Opens the list at once and saves the title and body meanwhile; the list
   * reads again once the save's session snapshot has likely landed.
   */
  const openHistory = useCallback(() => {
    cancelDictation();
    void flushEntry();
    // Restore is offered only for an entry that opened editable.
    // Hidden only for an entry known to be read-only; before onReady the restore is
    // parked and refused there if the editor opens read-only.
    const canRestore = editableRef.current === false ? '0' : '1';
    // Lets history leave at once on a re-lock or a vault close; left out while not read yet.
    const known = lockedNow ?? entry.detail?.isLocked;
    const lockedParam = known === undefined ? {} : { locked: known ? '1' : '0' };
    const knownInvisible = invisibleNow ?? entry.detail?.isInvisible;
    const invisibleParam =
      knownInvisible === undefined ? {} : { invisible: knownInvisible ? '1' : '0' };
    router.push({
      pathname: '/history/[id]',
      params: { id, editable: canRestore, ...lockedParam, ...invisibleParam },
    });
  }, [flushEntry, id, router, lockedNow, invisibleNow, entry.detail, cancelDictation]);

  /**
   * Locks or unlocks the entry. A refusal for want of the reveal shows the
   * sheet and tries once more after a reveal; locking while not revealed
   * hides the entry, so the screen leaves.
   */
  const changeLock = useCallback(
    async (lock: boolean, retried = false) => {
      try {
        const nowLocked = await actions.setLocked(lock);
        if (mounted.current) setLockedNow(nowLocked);
      } catch (e) {
        if (!mounted.current) return;
        const code = errorCode(e);
        // The lock screen or "Entry not found" already says so.
        if (code === 'ERR_LOCKED' || code === 'ERR_NOT_FOUND') return;
        if (code === 'ERR_SECOND_LOCK_REQUIRED' && !retried) {
          revealed.current = false;
          cancelDictation();
          setRevealFor(lock ? 'lock' : 'unlock');
          return;
        }
        Alert.alert(t('mobile.entry_lock.failed'), lockFailedMessage(e));
      }
    },
    [actions.setLocked, cancelDictation],
  );

  /**
   * The flags read back after a change: what the screen hides on. A read that
   * failed counts as locked and invisible (fail closed), after the open edits
   * are saved: a hide never saves.
   */
  const applyFlags = useCallback(
    async (flags: EntryFlags | null) => {
      if (flags === null) {
        cancelDictation();
        await flushEntry();
      }
      if (!mounted.current) return;
      setLockedNow(flags?.locked ?? true);
      setInvisibleNow(flags?.invisible ?? true);
    },
    [flushEntry, cancelDictation],
  );

  /**
   * `actions.move`, then the stored flags read back: a move into a locked
   * journal locks the entry with it (the screen then leaves on the next
   * re-lock), a move out of one unlocks it; the same for a vault journal and
   * the vault's close.
   */
  const move = useCallback(
    async (journalId: string) => {
      const moved = await actions.move(journalId);
      if (!moved) return false;
      await applyFlags(await actions.readFlags());
      return true;
    },
    [actions.move, actions.readFlags, applyFlags],
  );

  /** Moves the entry into the open vault or out of it; a refusal shows the generic text. */
  const changeInvisible = useCallback(
    async (invisible: boolean) => {
      let flags: EntryFlags | null;
      try {
        flags = await actions.setInvisible(invisible);
      } catch (e) {
        if (!mounted.current) return;
        const code = errorCode(e);
        // The lock screen or "Entry not found" already says so.
        if (code === 'ERR_LOCKED' || code === 'ERR_NOT_FOUND') return;
        Alert.alert(t('editor:entry_context.invisible_mark_error'));
        return;
      }
      await applyFlags(flags);
    },
    [actions.setInvisible, applyFlags],
  );

  /** Moving in: on a locked entry, a confirmation that its second lock goes first. */
  const confirmInvisible = useCallback(
    (invisible: boolean, wasLocked: boolean) => {
      if (!invisible || !wasLocked) {
        void changeInvisible(invisible);
        return;
      }
      Alert.alert(
        t('editor:entry_context.add_to_invisible_vault'),
        t('mobile.invisible.entry_lock_removed'),
        [
          { text: t('common:confirm_dialog.cancel'), style: 'cancel' },
          {
            text: t('editor:entry_context.add_to_invisible_vault'),
            onPress: () => void changeInvisible(true),
          },
        ],
      );
    },
    [changeInvisible],
  );

  /**
   * The menu's vault item. Moving in needs an open vault: without one, the
   * vault password sheet shows at once and the move continues once it has
   * slid away after a vault opened (an Alert shown while it is still
   * dismissing may never appear).
   */
  const startInvisible = useCallback(
    (invisible: boolean, wasLocked: boolean) => {
      if (invisible && !session.vaultOpen) {
        afterReveal.current = () => confirmInvisible(true, wasLocked);
        vaultOpened.current = false;
        cancelDictation();
        setVaultSheet(true);
        return;
      }
      confirmInvisible(invisible, wasLocked);
    },
    [session.vaultOpen, confirmInvisible, cancelDictation],
  );

  function runAfterReveal() {
    const then = afterReveal.current;
    afterReveal.current = null;
    if (then) then();
  }

  /**
   * The reveal sheet closed: retry what it was for after a reveal, else leave
   * a covered entry. A lock change or a media open runs once the sheet has slid
   * away (iOS): an Alert or a viewer shown while the sheet is still dismissing
   * may never appear.
   */
  const closeReveal = useCallback(() => {
    const why = revealFor;
    const ok = revealed.current;
    revealed.current = false;
    afterReveal.current = null;
    setRevealFor(null);
    if (why === 'read') {
      if (!ok) {
        leaveHidden();
        return;
      }
      readRetried.current = true;
      setAttempt((n) => n + 1);
    } else if (why !== null && ok) {
      const mediaId = refusedMedia.current;
      afterReveal.current = () => {
        if (why !== 'media') void changeLock(why === 'lock', true);
        else if (mediaId !== null) void openItem(mediaId, true);
      };
      if (Platform.OS !== 'ios') runAfterReveal();
    }
  }, [revealFor, leaveHidden, changeLock, openItem]);

  /** The vault sheet closed: the move continues only after a vault opened. */
  function closeVaultSheet() {
    if (!vaultOpened.current) afterReveal.current = null;
    vaultOpened.current = false;
    setVaultSheet(false);
    if (Platform.OS !== 'ios') runAfterReveal();
  }

  // Shown once the entry is read and only while a second-lock password is set.
  const canLock = session.enabled && entry.detail !== null;
  // Shown once the entry is read.
  const canMoveInvisible = entry.detail !== null;

  function confirmTrash() {
    Alert.alert(t('editor:entry_card.delete_title'), t('mobile.trash_confirm_body'), [
      { text: t('editor:entry_card.delete_cancel'), style: 'cancel' },
      {
        text: t('editor:entry_card.delete_confirm'),
        style: 'destructive',
        onPress: () => void moveToTrash(),
      },
    ]);
  }

  /**
   * The header menu: Version history; Lock entry / Unlock entry when
   * `canLock`; Add to invisible vault / Remove from invisible once the entry
   * is read; Move to Trash, then its confirmation (decision 7), after the one
   * for a take that is still being added.
   */
  function openMenu() {
    cancelDictation();
    // Decided now, as the menu shows it: a refresh before the tap never flips it.
    const wantInvisible = !invisible;
    const wantLock = !locked;
    setMenu({
      title: t('editor:entry_context.menu_aria'),
      items: [
        {
          symbol: 'clock.arrow.circlepath',
          label: t('editor:entry_context.version_history'),
          onPress: openHistory,
        },
        ...(canLock
          ? [
              {
                symbol: wantLock ? ('lock.shield' as const) : ('lock.open' as const),
                label: wantLock ? t('mobile.entry_lock.lock') : t('mobile.entry_lock.unlock'),
                onPress: () => void changeLock(wantLock),
              },
            ]
          : []),
        ...(canMoveInvisible
          ? [
              {
                symbol: wantInvisible ? ('eye.slash' as const) : ('eye' as const),
                label: wantInvisible
                  ? t('editor:entry_context.add_to_invisible_vault')
                  : t('editor:entry_context.remove_invisible'),
                onPress: () => startInvisible(wantInvisible, locked),
              },
            ]
          : []),
        {
          symbol: 'trash',
          label: t('editor:entry_card.delete_title'),
          onPress: () => unlessTaking(confirmTrash),
        },
      ],
    });
  }

  const onChangeTitle = (typed: string) => {
    // Keys are not touches: typing the title keeps the second lock's reveal.
    noteActivity();
    // The field of several lines keeps the line breaks of a pasted text; a title has none.
    const value = typed.replace(/\r\n|[\n\r\u2028\u2029]/g, ' ');
    titleRef.current = value;
    setTitle(value);
    if (titleTimer.current) clearTimeout(titleTimer.current);
    titleTimer.current = setTimeout(() => void flushTitle(), TITLE_SAVE_DEBOUNCE_MS);
  };

  if (hidden) {
    // Nothing of a hidden entry shows while the screen leaves.
    return (
      <View style={styles.screen}>
        <Stack.Screen options={{ unstable_headerRightItems: () => [] }} />
      </View>
    );
  }

  if (notFound || failed) {
    return (
      <View style={styles.screen}>
        <Stack.Screen options={{ unstable_headerRightItems: () => [] }} />
        <View style={styles.message}>
          <ErrorText message={notFound ? t('editor:panel.not_found') : t('mobile.error')} />
        </View>
      </View>
    );
  }

  // The reveal sheet is all that shows of a refused read, even if the other
  // read succeeded first (a re-lock between them): no title, meta or body.
  const revealSheet = (
    <PasswordSheet
      visible={revealFor !== null}
      title={t('nav:sidebar.unlock_second_lock')}
      description={t('nav:sidebar.unlock_second_lock_description')}
      placeholder={t('editor:second_lock_prompt.password_placeholder')}
      submitLabel={t('editor:second_lock_prompt.unlock')}
      onSubmit={async (password) => {
        if (!(await session.reveal(password))) return false;
        revealed.current = true;
        return true;
      }}
      onClose={closeReveal}
      onDismissed={runAfterReveal}
    />
  );

  // Opens the vault the password opens, or silently an empty new one.
  const vaultPasswordSheet = (
    <PasswordSheet
      visible={vaultSheet}
      title={t('settings:security.invisible_lock.open_title')}
      description={t('settings:security.invisible_lock.open_description')}
      placeholder={t('settings:security.invisible_lock.open_placeholder')}
      submitLabel={t('settings:security.invisible_lock.open_button')}
      failedMessage={t('editor:entry_context.invisible_mark_error')}
      onSubmit={async (password) => {
        await session.openVault(password);
        vaultOpened.current = true;
      }}
      onClose={closeVaultSheet}
      onDismissed={runAfterReveal}
    />
  );

  // Until then the title and the meta show cached values: an edit made on them
  // would be lost or shown stale when the entry's own arrive.
  const loaded = entry.detail !== null;
  const shownTitle = title ?? (entry.detail ?? row)?.title ?? '';
  // Once the entry is read, its own text (even empty) replaces the preview.
  const text = entry.detail ? (entry.detail.contentText ?? '') : null;
  const body = text === null ? (row?.previewText ?? null) : placeholderBody(text);
  // Its media have no text. Not before it is read: the hint would flash in a full entry.
  const empty = text === '' && inlineMedia?.length === 0 && editable !== false && !fromTemplate;

  // Also during an attach: the picker can take the editor's focus. And with the dictation's bar,
  // which needs no focus and whose texts can ask for the microphone key.
  const toolbar =
    editable === true && format !== null && (format.focused || media.adding || dictation.shown);
  // With large text `writing` says so: between the title's blur and the editor's focus
  // neither has it, and the rows would come back for a moment.
  const typing = format?.focused === true || (large && writing);
  const noRoom = keyboardTop !== null && typing && keyboardTop / fontScale < WRITING_ROOM;
  const cramped = noRoom && !topOpen;
  const titleCap = typeCap(theme.type.entryTitle.fontSize);
  const titleLine = theme.type.entryTitle.lineHeight * Math.min(fontScale, titleCap);

  // One sheet for both: the read after a reveal swaps the content above it,
  // never the sliding sheet itself.
  return (
    <View style={styles.screen}>
      {lockRequired ? (
        <Stack.Screen options={{ unstable_headerRightItems: () => [] }} />
      ) : (
        <>
          <Stack.Screen
            options={{
              unstable_headerRightItems: () => [
                {
                  type: 'custom',
                  // iOS 26 would draw its glass disc behind the button.
                  hidesSharedBackground: true,
                  element: (
                    <IconButton
                      testID="entry-menu"
                      symbol="ellipsis"
                      accessibilityLabel={t('editor:pills.more_aria')}
                      onPress={openMenu}
                    />
                  ),
                },
              ],
            }}
          />
          {/* The WebView frame ends at the toolbar, which sits right above the keyboard. */}
          <KeyboardAvoidingView
            style={styles.screen}
            behavior="padding"
            keyboardVerticalOffset={headerHeight}
          >
            <TextInput
              ref={titleInput}
              testID="entry-title-input"
              accessibilityLabel={t('mobile.entry.title_label')}
              style={[
                styles.title,
                // A very long title scrolls in what the others leave, and never under one line. At
                // the usual sizes it scrolls after three lines. 4 is its padding, 3 and 1.
                large
                  ? { flexShrink: 1, minHeight: titleLine + theme.space(4) }
                  : { maxHeight: TITLE_LINES * titleLine + theme.space(4) },
                large && cramped && !titleFocused && styles.folded,
              ]}
              maxFontSizeMultiplier={titleCap}
              // A long title wraps; Return still leaves the field and adds no line.
              multiline
              submitBehavior="blurAndSubmit"
              value={shownTitle}
              onChangeText={onChangeTitle}
              onFocus={() => {
                // An earlier tap on the placeholder must not take the focus from here.
                pendingFocus.current = false;
                setTitleFocused(true);
                setWriting(true);
                setTopOpen(false);
              }}
              onBlur={() => {
                setTitleFocused(false);
                void flushTitle();
              }}
              onSubmitEditing={() => void flushTitle()}
              editable={loaded && title !== null && editable !== false}
              placeholder={t('nav:media_gallery.untitled')}
              placeholderTextColor={theme.colors.fgMuted}
              // The caret's colour, as in the body.
              selectionColor={theme.colors.accent}
              returnKeyType="done"
            />
            {/* Not `disabled`, which dims: this usually lasts a few frames. */}
            <View
              pointerEvents={loaded ? 'auto' : 'none'}
              accessibilityElementsHidden={!loaded}
              style={cramped ? styles.folded : large && noRoom && styles.cutRows}
            >
              <EntryMeta
                meta={actions.meta}
                actions={{ ...actions, move }}
                onOpenSheet={finishDictation}
              />
            </View>
            <View style={[styles.editor, large && !cramped && styles.editorRoom]}>
              {doc.status === 'ready' && doc.stateB64 !== null ? (
                <EntryEditorDom
                  key={id}
                  ref={editorRef}
                  initialStateB64={doc.stateB64}
                  onUpdate={doc.save}
                  onFlushed={onFlushed}
                  onReady={onReady}
                  onFormatState={onFormatState}
                  onLinkPress={onLinkPress}
                  onRestored={onRestored}
                  onActivity={onEditorActivity}
                  onTop={onTop}
                  {...editorMedia}
                  mediaSizes={mediaSizes}
                  labels={EDITOR_LABELS}
                  editorTheme={editorTheme}
                  openMedia={openMedia}
                  readOnly={false}
                  dom={{
                    // The colour makes WebKit draw a light scroll bar on a dark page.
                    style: { flex: 1, backgroundColor: editorTheme.page },
                    hideKeyboardAccessoryView: true,
                  }}
                />
              ) : null}
              <FadeAway visible={overlay}>
                <EntryPlaceholder
                  body={body}
                  media={inlineMedia}
                  cut={text !== null && body !== text}
                  empty={empty}
                  style={StyleSheet.absoluteFill}
                  onPress={() => {
                    // Ready already, and only waiting to paint: `onReady` will not come again.
                    if (editableRef.current) editorRef.current?.exec?.('focusEnd');
                    else pendingFocus.current = true;
                  }}
                />
              </FadeAway>
              <View pointerEvents="none" style={styles.fade} />
            </View>
            <AttachmentStrip
              media={media.media}
              openingId={media.openingId}
              error={
                mediaError ??
                (media.error && media.media.length === 0
                  ? t('nav:media_gallery.entry_load_failed')
                  : null)
              }
              loadPreview={media.loadPreview}
              onOpen={(mediaId) => void openItem(mediaId)}
              onMemoMenu={openMemoMenu}
              atBottom={!toolbar && !dictation.shown && !keyboardUp}
              compact={keyboardUp}
            />
            {dictation.shown ? (
              <DictationBar
                dictation={{ ...dictation, switchLanguage: switchDictation }}
                atBottom={!toolbar && !keyboardUp}
              />
            ) : null}
            {toolbar ? (
              <EditorToolbar
                state={format}
                exec={exec}
                adding={media.adding}
                onAttach={openAttach}
                dictating={dictation.running}
                dictateDisabled={!dictation.running && (media.openingId !== null || media.adding)}
                onDictate={toggleDictation}
                onEditLink={cancelDictation}
                keyboardUp={keyboardUp}
              />
            ) : null}
          </KeyboardAvoidingView>
          <MenuSheet testID="entry-menu-sheet" menu={menu} onClose={() => setMenu(null)} />
        </>
      )}
      {/* No ScrollView above them here, so their first tap is never taken. */}
      {revealSheet}
      {vaultPasswordSheet}
      <VoiceMemoSheet visible={memoSheet} memo={memo} onClose={() => setMemoSheet(false)} />
      {timing ? (
        <View
          testID="open-timing"
          accessible
          accessibilityLabel={timingTable}
          collapsable={false}
          pointerEvents="none"
          style={styles.timing}
        />
      ) : null}
    </View>
  );
}

const styles = StyleSheet.create((theme) => ({
  screen: {
    flex: 1,
  },
  message: {
    padding: theme.space(4),
  },
  title: {
    ...theme.type.entryTitle,
    paddingTop: theme.space(3),
    paddingBottom: theme.space(1),
    paddingHorizontal: theme.layout.gutter,
    color: theme.colors.fg,
  },
  // Not unmounted: its sheets and their choices are in it.
  folded: {
    display: 'none',
  },
  // Large rows opened over the keyboard: cut, rather than pushing the toolbar under it.
  cutRows: {
    flexShrink: 1,
    overflow: 'hidden',
  },
  editor: {
    flex: 1,
  },
  // Under a very long title there is still a place to tap.
  editorRoom: {
    minHeight: theme.space(24),
  },
  // Text scrolls out softly under the meta rows. As high as the editor's own top padding, so
  // it lies over nothing at rest.
  fade: {
    position: 'absolute',
    top: 0,
    left: 0,
    right: 0,
    height: theme.space(3),
    experimental_backgroundImage: `linear-gradient(180deg, ${theme.colors.paper} 0%, ${theme.colors.paper}00 100%)`,
  },
  // Empty, not transparent: iOS leaves a view with no opacity out of the accessibility tree.
  timing: {
    position: 'absolute',
    top: 0,
    left: 0,
    width: 1,
    height: 1,
  },
}));
