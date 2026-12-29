import { Stack, useLocalSearchParams, useRouter } from 'expo-router';
import { useCallback, useEffect, useRef, useState } from 'react';
import { Alert, FlatList, Modal, Pressable, Text, View } from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

import EntryEditorDom from '@/editor/EntryEditorDom';
import type { Version } from '@/modules/memlore-core';
import { ActionButton } from '@/src/components/ActionButton';
import { useEditorMedia } from '@/src/components/AttachmentStrip';
import { ErrorText } from '@/src/components/ErrorText';
import { Card } from '@/src/components/ui/Card';
import { CardSlice } from '@/src/components/ui/CardSlice';
import { EmptyState } from '@/src/components/ui/EmptyState';
import { FadeIn } from '@/src/components/ui/FadeIn';
import { SheetHeader } from '@/src/components/ui/SheetHeader';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useEntryMedia } from '@/src/hooks/useEntryMedia';
import { useLockSession } from '@/src/hooks/useLockSession';
import { setPendingRestore, useVersions } from '@/src/hooks/useVersions';
import { activeLocale, t } from '@/src/i18n';
import { useEditorTheme } from '@/src/theme/editorTheme';

/** How long "Entry not found" shows before the screen goes back. */
const NOT_FOUND_BACK_MS = 1000;
/** The entry screen saves while this one opens: the list reads again after this. */
const AFTER_SAVE_REFRESH_MS = 1000;
const DAY_MS = 24 * 60 * 60 * 1000;

// Desktop `formatEntryDate` and `formatTime` (src/lib/dates.ts).
const dateFormat = new Intl.DateTimeFormat(activeLocale, {
  weekday: 'long',
  month: 'long',
  day: 'numeric',
});
const timeFormat = new Intl.DateTimeFormat(activeLocale, { hour: 'numeric', minute: '2-digit' });

/**
 * Desktop `formatRelativeDate`: "Today", "Yesterday", "N days ago" up to 6
 * days, else the date. Hermes may ship without `Intl.RelativeTimeFormat`:
 * then every day shows its date.
 */
function dayLabel(createdAt: number, now: Date): string {
  const date = new Date(createdAt * 1000);
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  const day = new Date(date.getFullYear(), date.getMonth(), date.getDate());
  const diffDays = Math.round((today.getTime() - day.getTime()) / DAY_MS);
  if (diffDays >= 0 && diffDays <= 6 && typeof Intl.RelativeTimeFormat === 'function') {
    // 'auto' for today and yesterday only ("Hôm kia" would replace "2 ngày trước").
    const numeric = diffDays <= 1 ? 'auto' : 'always';
    const raw = new Intl.RelativeTimeFormat(activeLocale, { numeric }).format(-diffDays, 'day');
    return raw.charAt(0).toUpperCase() + raw.slice(1);
  }
  return dateFormat.format(date);
}

function versionLabel(version: Version, now: Date): string {
  return `${dayLabel(version.createdAt, now)} · ${timeFormat.format(version.createdAt * 1000)}`;
}

/**
 * An entry's saved versions, newest first. A tap previews one read-only in a
 * sheet; Restore (hidden when the entry opened read-only, `editable=0`) asks
 * first, then leaves the restore for the entry screen and goes back to it.
 *
 * Second lock: a locked entry (`locked=1` from the entry screen, its journal's
 * lock included) while not revealed shows nothing and goes back at once; the
 * entry screen below then leaves too, without saving. Absent `locked` (the
 * entry was not read yet), the hook's read after a re-lock says so. Any reveal
 * or re-lock closes the preview and drops its document. The same for an
 * invisible entry (`invisible=1`) once its vault closes.
 */
export default function VersionHistoryScreen() {
  const params = useLocalSearchParams<{
    id: string;
    editable?: string | string[];
    locked?: string | string[];
    invisible?: string | string[];
  }>();
  const id = params.id;
  const canRestore = params.editable !== '0';
  const router = useRouter();
  const session = useLockSession();
  const history = useVersions(id);
  const editorMedia = useEditorMedia(useEntryMedia(id));
  const hidden =
    (params.locked === '1' && !session.revealed) ||
    (params.invisible === '1' && !session.vaultOpen) ||
    history.lockRequired;
  // The same, for a confirmation answered after a re-lock.
  const hiddenRef = useRef(hidden);
  hiddenRef.current = hidden;
  // Once: a second back would pop the screen below.
  const left = useRef(false);
  // The version previewed in the sheet, set on the tap's frame, with the lock
  // generation it was picked in (a reveal or re-lock closes it).
  const [selected, setSelected] = useState<{ version: Version; generation: number } | null>(
    null,
  );
  const previewed = selected?.generation === session.generation ? selected.version : null;
  const showSpinner = useDelayed(history.loading && history.versions.length === 0);
  const now = new Date();

  // The save's session snapshot may land after the first read.
  useEffect(() => {
    const timer = setTimeout(() => void history.refresh(), AFTER_SAVE_REFRESH_MS);
    return () => clearTimeout(timer);
  }, [history.refresh]);

  useEffect(() => {
    if (!hidden || left.current) return;
    left.current = true;
    setSelected(null);
    if (router.canGoBack()) router.back();
    else router.replace('/');
  }, [hidden, router]);

  useEffect(() => {
    if (!history.notFound) return;
    const timer = setTimeout(() => {
      if (router.canGoBack()) router.back();
      else router.replace('/');
    }, NOT_FOUND_BACK_MS);
    return () => clearTimeout(timer);
  }, [history.notFound, router]);

  function confirmRestore(version: Version) {
    Alert.alert(
      t('editor:versionHistory.confirm_title'),
      t('editor:versionHistory.confirm_description'),
      [
        { text: t('common:confirm_dialog.cancel'), style: 'cancel' },
        {
          text: t('editor:versionHistory.restore'),
          style: 'destructive',
          onPress: () => {
            // Hidden meanwhile (locked and not revealed): no restore; this
            // screen goes back, or already did.
            if (left.current || hiddenRef.current) return;
            setPendingRestore({ entryId: id, versionId: version.id });
            setSelected(null);
            router.back();
          },
        },
      ],
    );
  }

  if (hidden) {
    // Nothing of a hidden entry shows while the screen leaves.
    return (
      <View style={styles.screen}>
        <Stack.Screen options={{ title: '' }} />
      </View>
    );
  }

  if (history.notFound) {
    return (
      <View style={styles.screen}>
        <Stack.Screen options={{ title: '' }} />
        <View style={styles.error}>
          <ErrorText message={t('editor:panel.not_found')} />
        </View>
      </View>
    );
  }

  return (
    <View style={styles.screen}>
      <Stack.Screen options={{ title: t('editor:entry_context.version_history') }} />
      {history.error ? (
        <View style={styles.error}>
          <ErrorText message={t('mobile.error')} />
        </View>
      ) : null}
      <FlatList
        data={history.versions}
        keyExtractor={(version) => version.id}
        contentContainerStyle={[styles.list, history.versions.length === 0 && styles.listEmpty]}
        renderItem={({ item, index }) => (
          <CardSlice first={index === 0} last={index === history.versions.length - 1}>
            <Pressable
              testID={`version-row-${index}`}
              accessibilityRole="button"
              onPress={() => setSelected({ version: item, generation: session.generation })}
              style={({ pressed }) => [styles.row, pressed && styles.rowPressed]}
            >
              <View style={[styles.rowBody, index > 0 && styles.divider]}>
                <Text style={styles.rowLabel}>{versionLabel(item, now)}</Text>
                {item.previewText ? (
                  <Text style={styles.rowPreview} numberOfLines={2}>
                    {item.previewText}
                  </Text>
                ) : null}
              </View>
            </Pressable>
          </CardSlice>
        )}
        ListEmptyComponent={
          history.loading ? (
            <FadeIn visible={showSpinner} />
          ) : history.error ? undefined : (
            <EmptyState
              testID="version-empty"
              symbol="clock.arrow.circlepath"
              title={t('editor:versionHistory.empty')}
            />
          )
        }
      />
      {/* A new instance per lock generation: no document read before it stays. */}
      <VersionPreview
        key={session.generation}
        version={previewed}
        label={previewed ? versionLabel(previewed, now) : ''}
        canRestore={canRestore}
        content={history.content}
        editorMedia={editorMedia}
        onRestore={confirmRestore}
        onClose={() => setSelected(null)}
      />
    </View>
  );
}

/** The version's document, or `failed` when it could not be read. */
type Loaded = { versionId: string; b64: string | null };

const noop = async () => {};

/**
 * A page sheet with one version read-only. It opens at once; the document
 * loads after (its preview text stands in until the editor is ready, and a
 * spinner shows only when the read takes over 150 ms).
 */
function VersionPreview(props: {
  version: Version | null;
  label: string;
  canRestore: boolean;
  content: (versionId: string) => Promise<string | null>;
  /** Pictures only: a tap on one opens nothing here. */
  editorMedia: ReturnType<typeof useEditorMedia>;
  onRestore: (version: Version) => void;
  onClose: () => void;
}) {
  const { version, content } = props;
  const { theme } = useUnistyles();
  // On the card, not on the page.
  const editorTheme = { ...useEditorTheme(), page: theme.colors.elevated };
  const [loaded, setLoaded] = useState<Loaded | null>(null);
  const [readyId, setReadyId] = useState<string | null>(null);
  const versionId = version?.id ?? null;
  const current = loaded && loaded.versionId === versionId ? loaded : null;
  const showSpinner = useDelayed(versionId !== null && current === null);

  useEffect(() => {
    if (versionId === null) return;
    // The sheet's editor mounts again: the stand-in covers it until it is ready.
    setReadyId(null);
    let active = true;
    void content(versionId).then((b64) => {
      if (active) setLoaded({ versionId, b64 });
    });
    return () => {
      active = false;
    };
  }, [versionId, content]);

  const onReady = useCallback(async () => setReadyId(versionId), [versionId]);

  const ready = versionId !== null && readyId === versionId;
  const failed = current !== null && current.b64 === null;

  return (
    <Modal
      visible={version !== null}
      animationType="slide"
      presentationStyle="pageSheet"
      onRequestClose={props.onClose}
    >
      <View testID="version-preview" style={styles.sheet}>
        <SheetHeader
          title={props.label}
          left={{ label: t('editor:versionHistory.close'), onPress: props.onClose }}
        />
        {failed ? (
          <View style={styles.error}>
            <ErrorText message={t('mobile.error')} />
          </View>
        ) : null}
        <Card style={styles.preview}>
          {current?.b64 != null ? (
            <EntryEditorDom
              key={current.versionId}
              initialStateB64={current.b64}
              onUpdate={noop}
              onFlushed={noop}
              onReady={onReady}
              onFormatState={noop}
              onLinkPress={noop}
              onRestored={noop}
              {...props.editorMedia}
              editorTheme={editorTheme}
              readOnly
              dom={{ style: { flex: 1 } }}
            />
          ) : null}
          {!ready && !failed && version ? (
            <View style={[StyleSheet.absoluteFill, styles.standIn]}>
              {version.previewText ? (
                <Text style={styles.standInText}>{version.previewText}</Text>
              ) : null}
              <FadeIn visible={showSpinner} />
            </View>
          ) : null}
        </Card>
        {props.canRestore && version ? (
          <View style={styles.footer}>
            <ActionButton
              testID="version-restore-button"
              label={t('editor:versionHistory.restore')}
              onPress={() => props.onRestore(version)}
            />
          </View>
        ) : null}
      </View>
    </Modal>
  );
}

const styles = StyleSheet.create((theme, rt) => ({
  screen: {
    flex: 1,
  },
  error: {
    paddingTop: theme.space(1),
    paddingBottom: theme.space(2),
    paddingHorizontal: theme.space(5),
  },
  list: {
    paddingBottom: rt.insets.bottom,
  },
  // An empty state sits in the middle of the free space.
  listEmpty: {
    flexGrow: 1,
    justifyContent: 'center',
  },
  row: {
    paddingHorizontal: theme.space(4),
  },
  rowPressed: {
    backgroundColor: theme.colors.surfaceRowHover,
  },
  rowBody: {
    gap: theme.space(1),
    paddingVertical: theme.space(3),
  },
  divider: {
    borderTopWidth: StyleSheet.hairlineWidth,
    borderTopColor: theme.colors.borderSubtle,
  },
  rowLabel: {
    ...theme.type.bodyStrong,
    top: theme.space(0.5),
    color: theme.colors.fg,
  },
  rowPreview: {
    ...theme.type.preview,
    color: theme.colors.fgSecondary,
  },
  sheet: {
    flex: 1,
    backgroundColor: theme.colors.panel1,
  },
  preview: {
    flex: 1,
    marginHorizontal: theme.space(5),
  },
  footer: {
    paddingTop: theme.space(4),
    paddingBottom: rt.insets.bottom + theme.space(2),
    paddingHorizontal: theme.space(5),
  },
  // The editor's metrics (mobile/editor/editorCss.ts).
  standIn: {
    paddingVertical: 12,
    paddingHorizontal: theme.space(5),
    backgroundColor: theme.colors.elevated,
  },
  standInText: {
    ...theme.type.prose,
    color: theme.colors.fg,
  },
}));
