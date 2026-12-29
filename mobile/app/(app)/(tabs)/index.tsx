import { useLocalSearchParams, useRouter } from 'expo-router';
import { SymbolView } from 'expo-symbols';
import { useEffect, useMemo, useRef, useState } from 'react';
import { Platform, Pressable, RefreshControl, SectionList, Text, View } from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

import type { EntryRow, Template } from '@/modules/memlore-core';
import { ActionButton } from '@/src/components/ActionButton';
import { EntryThumb } from '@/src/components/EntryThumb';
import { ErrorText } from '@/src/components/ErrorText';
import { JournalPicker } from '@/src/components/JournalPicker';
import { PasswordSheet } from '@/src/components/PasswordSheet';
import { TemplatePicker } from '@/src/components/TemplatePicker';
import { CardSlice } from '@/src/components/ui/CardSlice';
import { EmptyState } from '@/src/components/ui/EmptyState';
import { FadeIn } from '@/src/components/ui/FadeIn';
import { IconButton } from '@/src/components/ui/IconButton';
import { ScreenHeader } from '@/src/components/ui/ScreenHeader';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useEntries } from '@/src/hooks/useEntries';
import { useEntryThumb, useEntryThumbs } from '@/src/hooks/useEntryThumbs';
import { useLockSession } from '@/src/hooks/useLockSession';
import { useSync, useSyncRefresh } from '@/src/hooks/useSync';
import { useJournals } from '@/src/hooks/useOrganize';
import { activeLocale, t } from '@/src/i18n';
import { type DayKey, groupByDay } from '@/src/lib/dayGroups';
import { notedPreviewLines, notePreviewLines } from '@/src/lib/thumbCache';

/** The lines a row's preview may take. */
const PREVIEW_LINES = 2;

const timeFormat = new Intl.DateTimeFormat(activeLocale, { hour: 'numeric', minute: '2-digit' });
// The desktop's day labels (formatGroupDateLabel in src/lib/dates.ts).
const dayFormat = new Intl.DateTimeFormat(activeLocale, {
  weekday: 'short',
  month: 'short',
  day: 'numeric',
});
const dayYearFormat = new Intl.DateTimeFormat(activeLocale, {
  year: 'numeric',
  month: 'short',
  day: 'numeric',
});

function dayLabel(key: DayKey, now: Date): string {
  if (key === 'today') return t('nav:entry_list.today');
  if (key === 'yesterday') return t('nav:entry_list.yesterday');
  const [year, month, day] = key.split('-').map(Number);
  const date = new Date(year, month - 1, day);
  return (year === now.getFullYear() ? dayFormat : dayYearFormat).format(date);
}

/**
 * The entries of every listed journal, or of the one in the `journal` param
 * (set by the Journals tab and the filter picker), newest first, one card per day.
 * While an invisible vault is open, an eye in the header closes it; a new
 * entry goes into the filtered journal (a vault journal included).
 */
export default function EntriesScreen() {
  const router = useRouter();
  const params = useLocalSearchParams<{ journal?: string }>();
  // '' (the picker's "All journals") and a missing param both mean no filter.
  const journalId = typeof params.journal === 'string' && params.journal ? params.journal : null;
  const list = useEntries(journalId);
  const { journals } = useJournals();
  const session = useLockSession();
  const sync = useSync();
  const pull = useSyncRefresh();
  const { theme } = useUnistyles();
  const [pickerOpen, setPickerOpen] = useState(false);
  const [templatePickerOpen, setTemplatePickerOpen] = useState(false);
  // Both new-entry buttons dim at once while `createEntry` runs.
  const [creating, setCreating] = useState(false);
  // The covered row whose reveal sheet is open; the entry it opens once revealed.
  const [revealFor, setRevealFor] = useState<string | null>(null);
  const openAfterReveal = useRef<string | null>(null);
  // The first sync after onboarding may still bring the entries: the empty
  // list shows the loading placeholder, not "no entries". A reload of a list
  // already read as empty (each focus) keeps "no entries" up.
  const waiting = (list.loading && list.total !== 0) || sync.awaitingFirstSync;
  const showSpinner = useDelayed(waiting && list.rows.length === 0);
  // The vault indicator was tapped: it and the vault's rows go in the tap's
  // frame, while the close saves the open edits first.
  const [closingVault, setClosingVault] = useState(false);
  const vaultShown = session.vaultOpen && !closingVault;

  // A covered row has no picture, and is never asked about.
  const readable = useMemo(
    () => list.rows.filter((row) => !row.isLocked || session.revealed),
    [list.rows, session.revealed],
  );
  useEntryThumbs(readable, list.view);

  const now = new Date();
  // A locked row while not revealed is redacted by the engine (Covered). Under
  // Hidden (show existence off) the next read omits it; until then it is left out.
  // So is an invisible row once its vault closed.
  const listed = list.rows.filter((row) => !row.isInvisible || vaultShown);
  const shown = session.showExistence
    ? listed
    : listed.filter((row) => !row.isLocked || session.revealed);
  let index = 0;
  const sections = groupByDay(shown, now).map((group) => ({
    key: group.key,
    title: dayLabel(group.key, now),
    // The flat index across sections, for `entry-row-<index>`.
    data: group.items.map((row, i) => ({
      row,
      index: index++,
      first: i === 0,
      last: i === group.items.length - 1,
    })),
  }));

  // The journal the list last started loading, so an older failure never counts.
  const loadingFor = useRef<string | null | undefined>(undefined);
  // A filter journal that is gone (deleted), or locked and not revealed (a
  // re-lock, or locked here or on the desktop) shows All journals: its list
  // read answered ERR_NOT_FOUND (Hidden, or gone) or ERR_SECOND_LOCK_REQUIRED
  // (Covered). The new param reloads the list.
  useEffect(() => {
    if (list.loading) {
      loadingFor.current = journalId;
      return;
    }
    const unreadable =
      journalId !== null &&
      loadingFor.current === journalId &&
      (list.failure === 'ERR_SECOND_LOCK_REQUIRED' || list.failure === 'ERR_NOT_FOUND');
    if (unreadable) router.setParams({ journal: '' });
  }, [journalId, list.loading, list.failure]);

  // The filtered journal's name; "All journals" too until the list knows it.
  // A locked journal left out under Hidden, or an invisible one once its vault
  // closed, never lends its name.
  const unhidden = journals.filter((journal) => !journal.isInvisible || vaultShown);
  const listedJournals = session.showExistence
    ? unhidden
    : unhidden.filter((journal) => !journal.isLocked || session.revealed);
  const filterLabel =
    listedJournals.find((journal) => journal.id === journalId)?.name ??
    t('nav:entry_list.filter.journal.all');
  // Rows name their journal only where the list mixes several.
  const journalNames =
    journalId === null && listedJournals.length > 1
      ? new Map(listedJournals.map((journal) => [journal.id, journal.name]))
      : null;

  function selectJournal(id: string | null) {
    setPickerOpen(false);
    router.setParams({ journal: id ?? '' });
  }

  // The tap navigates in the same frame; the entry screen shows the cached row.
  function open(id: string) {
    router.push({ pathname: '/entry/[id]', params: { id } });
  }

  /** A covered row: its sheet opens; no earlier reveal's entry is left to open. */
  function askReveal(id: string) {
    openAfterReveal.current = null;
    setRevealFor(id);
  }

  /**
   * The sheet closes: after a successful reveal, the entry opens once the
   * sheet has slid away (iOS); a push while it is still dismissing may be lost.
   */
  function closeReveal() {
    setRevealFor(null);
    if (Platform.OS !== 'ios') openRevealed();
  }

  function openRevealed() {
    const id = openAfterReveal.current;
    openAfterReveal.current = null;
    if (id !== null) open(id);
  }

  /** Never rejects; the list refetches on the session's new generation. */
  async function closeVault() {
    if (closingVault) return;
    setClosingVault(true);
    try {
      await session.closeVault();
    } finally {
      setClosingVault(false);
    }
  }

  async function newEntry() {
    if (creating) return;
    setCreating(true);
    try {
      const id = await list.createEntry();
      if (id !== null) open(id);
    } finally {
      setCreating(false);
    }
  }

  /** A blank entry in the filtered journal; the entry screen applies the template. */
  async function newEntryFromTemplate(template: Template) {
    setTemplatePickerOpen(false);
    if (creating) return;
    setCreating(true);
    try {
      const id = await list.createEntry();
      if (id !== null) {
        router.push({ pathname: '/entry/[id]', params: { id, template: template.id } });
      }
    } finally {
      setCreating(false);
    }
  }

  return (
    <View style={styles.screen}>
      <ScreenHeader
        title={
          <Pressable
            testID="journal-filter-button"
            accessibilityRole="button"
            accessibilityLabel={t('nav:entry_list.filter.journal.menu_label')}
            accessibilityValue={{ text: filterLabel }}
            hitSlop={8}
            onPress={() => setPickerOpen(true)}
            style={({ pressed }) => [styles.filter, pressed && styles.filterPressed]}
          >
            <Text style={styles.filterLabel} numberOfLines={1}>
              {filterLabel}
            </Text>
            <FilterChevron />
          </Pressable>
        }
        caption={
          <Text testID="entry-count" style={styles.count}>
            {list.total === null ? '…' : t('nav:entry_list.entry_count', { count: list.total })}
          </Text>
        }
        right={
          <>
            {vaultShown ? (
              <IconButton
                testID="invisible-vault-indicator"
                symbol="eye"
                variant="accent"
                accessibilityLabel={t('nav:sidebar.lock_invisible')}
                onPress={() => void closeVault()}
              />
            ) : null}
            <IconButton
              testID="search-button"
              symbol="magnifyingglass"
              accessibilityLabel={t('mobile.search.title')}
              onPress={() => router.push('/search')}
            />
            <IconButton
              testID="new-from-template-button"
              symbol="doc.badge.plus"
              accessibilityLabel={t('editor:templates.modal_title')}
              disabled={creating}
              onPress={() => setTemplatePickerOpen(true)}
            />
          </>
        }
      />
      {list.error ? (
        <View style={styles.error}>
          <ErrorText message={t('mobile.error')} />
        </View>
      ) : null}
      <SectionList
        sections={sections}
        keyExtractor={(item) => item.row.id}
        renderItem={({ item }) => {
          const { row } = item;
          return (
            <CardSlice first={item.first} last={item.last}>
              {row.isLocked && !session.revealed ? (
                // The tap shows the reveal sheet at once (no data needed).
                <CoveredRow row={row} divided={!item.first} onPress={() => askReveal(row.id)} />
              ) : (
                <EntryListRow
                  row={row}
                  index={item.index}
                  journalName={journalNames?.get(row.journalId)}
                  divided={!item.first}
                  onPress={() => open(row.id)}
                />
              )}
            </CardSlice>
          );
        }}
        renderSectionHeader={({ section }) => (
          <Text style={styles.sectionHeader}>{section.title}</Text>
        )}
        stickySectionHeadersEnabled
        contentContainerStyle={styles.listContent}
        onEndReached={() => void list.loadMore()}
        onEndReachedThreshold={0.5}
        refreshControl={
          <RefreshControl
            refreshing={pull.refreshing}
            onRefresh={pull.onRefresh}
            tintColor={theme.colors.fgMuted}
          />
        }
        ListEmptyComponent={
          waiting ? (
            <FadeIn visible={showSpinner} />
          ) : list.error ? undefined : (
            <EmptyState
              image={require('@/assets/images/mascot.png')}
              title={t('mobile.entries.empty_title')}
              hint={t('mobile.entries.empty_hint')}
              action={
                <ActionButton
                  testID="entries-empty-create"
                  label={t('nav:new_entry')}
                  disabled={creating}
                  onPress={() => void newEntry()}
                />
              }
            />
          )
        }
        ListFooterComponent={list.loadingMore ? <DelayedFooterSpinner /> : undefined}
      />
      {/* The screen ends at the tab bar's top: no safe-area inset to add. */}
      <View style={styles.compose}>
        <IconButton
          testID="new-entry-button"
          symbol="square.and.pencil"
          variant="accent"
          size={56}
          accessibilityLabel={t('nav:new_entry')}
          disabled={creating}
          onPress={() => void newEntry()}
        />
      </View>
      <JournalPicker
        visible={pickerOpen}
        title={t('nav:entry_list.filter.journal.menu_label')}
        selectedId={journalId}
        includeAll
        onSelect={selectJournal}
        onClose={() => setPickerOpen(false)}
      />
      <TemplatePicker
        visible={templatePickerOpen}
        onSelect={(template) => void newEntryFromTemplate(template)}
        onClose={() => setTemplatePickerOpen(false)}
      />
      {/* Outside the list: a list ancestor would take the sheet's first tap. */}
      <PasswordSheet
        visible={revealFor !== null}
        title={t('nav:sidebar.unlock_second_lock')}
        description={t('nav:sidebar.unlock_second_lock_description')}
        placeholder={t('editor:second_lock_prompt.password_placeholder')}
        submitLabel={t('editor:second_lock_prompt.unlock')}
        onSubmit={async (password) => {
          if (!(await session.reveal(password))) return false;
          openAfterReveal.current = revealFor;
          return true;
        }}
        onClose={closeReveal}
        onDismissed={openRevealed}
      />
    </View>
  );
}

function FilterChevron() {
  const { theme } = useUnistyles();
  return <SymbolView name="chevron.down" tintColor={theme.colors.fgSecondary} size={16} />;
}

function EntryListRow(props: {
  row: EntryRow;
  index: number;
  /** Shown under the preview when given. */
  journalName?: string;
  /** A line above, for every row but the day's first. */
  divided: boolean;
  onPress: () => void;
}) {
  const { theme } = useUnistyles();
  const { row } = props;
  const thumb = useEntryThumb(row.id);
  const preview = row.previewText;
  return (
    <Pressable
      testID={`entry-row-${props.index}`}
      accessibilityRole="button"
      onPress={props.onPress}
      style={({ pressed }) => [styles.row, pressed && styles.rowPressed]}
    >
      <View
        style={[styles.rowBody, props.divided && styles.divider, thumb && styles.rowBodyPictured]}
      >
        <View style={styles.rowTop}>
          <Text style={styles.title} numberOfLines={1}>
            {row.title?.trim() || t('nav:media_gallery.untitled')}
          </Text>
          {row.emotion ? (
            <View
              accessibilityLabel={t('editor:entry_card.mood_aria', {
                mood: t(`editor:emotion.${row.emotion}`),
              })}
              style={[
                styles.dot,
                row.emotion === 'good'
                  ? styles.dotGood
                  : row.emotion === 'neutral'
                    ? styles.dotNeutral
                    : styles.dotBad,
              ]}
            />
          ) : null}
          {row.isFavorite && (
            <SymbolView
              accessibilityLabel={t('editor:entry_card.favorite_aria')}
              name="star.fill"
              tintColor={theme.colors.warning}
              size={14}
            />
          )}
          <Text style={styles.time}>{timeFormat.format(row.entryDate * 1000)}</Text>
        </View>
        {preview ? (
          <Text
            style={styles.preview}
            // A picture narrows the text; one more line would change the row's height.
            numberOfLines={(thumb && notedPreviewLines(row.id, preview)) || PREVIEW_LINES}
            onTextLayout={(event) => {
              if (!thumb) notePreviewLines(row.id, preview, event.nativeEvent.lines.length);
            }}
          >
            {preview}
          </Text>
        ) : null}
        {props.journalName ? (
          <Text style={styles.journalName} numberOfLines={1}>
            {props.journalName}
          </Text>
        ) : null}
        {thumb ? <EntryThumb key={thumb.mediaId} thumb={thumb} /> : null}
      </View>
    </Pressable>
  );
}

/** A locked entry shown redacted (Covered): a lock and its time, nothing else. */
function CoveredRow(props: { row: EntryRow; divided: boolean; onPress: () => void }) {
  const { theme } = useUnistyles();
  return (
    <Pressable
      testID="entry-row-locked"
      accessibilityRole="button"
      onPress={props.onPress}
      style={({ pressed }) => [styles.row, pressed && styles.rowPressed]}
    >
      <View style={[styles.rowBody, props.divided && styles.divider]}>
        <View style={styles.rowTop}>
          <SymbolView name="lock.fill" tintColor={theme.colors.fgMuted} size={14} />
          <Text style={styles.lockedTitle} numberOfLines={1}>
            {t('editor:entry_card.locked_entry')}
          </Text>
          <Text style={styles.time}>{timeFormat.format(props.row.entryDate * 1000)}</Text>
        </View>
      </View>
    </Pressable>
  );
}

function DelayedFooterSpinner() {
  const visible = useDelayed(true);
  return <FadeIn visible={visible} />;
}

const styles = StyleSheet.create((theme) => ({
  screen: {
    flex: 1,
  },
  filter: {
    flexDirection: 'row',
    alignItems: 'center',
    alignSelf: 'flex-start',
    gap: theme.space(1.5),
  },
  filterPressed: {
    opacity: 0.6,
  },
  filterLabel: {
    flexShrink: 1,
    ...theme.type.screenTitle,
    // As in ScreenHeader: Baloo 2 sits high in its line.
    top: theme.space(1.5),
    color: theme.colors.fg,
  },
  count: {
    ...theme.type.caption,
    top: theme.space(0.5),
    color: theme.colors.fgMuted,
  },
  error: {
    paddingBottom: theme.space(2),
    paddingHorizontal: theme.space(5),
  },
  // The last row scrolls clear of the compose button.
  listContent: {
    paddingBottom: theme.space(14) + theme.space(8),
  },
  compose: {
    position: 'absolute',
    right: theme.space(5),
    bottom: theme.space(5),
  },
  sectionHeader: {
    ...theme.type.section,
    paddingTop: theme.space(2),
    paddingBottom: theme.space(1),
    paddingHorizontal: theme.space(5),
    color: theme.colors.fgMuted,
    // Opaque: the cards scroll under the sticky label.
    backgroundColor: theme.colors.panel1,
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
  // Room for the picture, which is absolute.
  rowBodyPictured: {
    paddingRight: theme.space(14) + theme.space(3),
  },
  divider: {
    borderTopWidth: StyleSheet.hairlineWidth,
    borderTopColor: theme.colors.borderSubtle,
  },
  rowTop: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(2),
  },
  title: {
    flex: 1,
    ...theme.type.rowTitle,
    color: theme.colors.fg,
  },
  // The UI face: it is the app's label, not an entry's title.
  lockedTitle: {
    flex: 1,
    ...theme.type.body,
    top: theme.space(0.5),
    color: theme.colors.fgMuted,
  },
  dot: {
    width: theme.space(2.5),
    height: theme.space(2.5),
    borderRadius: theme.space(1.25),
  },
  dotGood: {
    backgroundColor: theme.colors.emotionGood,
  },
  dotNeutral: {
    backgroundColor: theme.colors.emotionNeutral,
  },
  dotBad: {
    backgroundColor: theme.colors.emotionBad,
  },
  time: {
    ...theme.type.caption,
    top: theme.space(0.5),
    color: theme.colors.fgMuted,
  },
  preview: {
    ...theme.type.preview,
    color: theme.colors.fgSecondary,
  },
  journalName: {
    ...theme.type.caption,
    color: theme.colors.fgMuted,
  },
}));
