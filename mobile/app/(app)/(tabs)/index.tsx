import { useLocalSearchParams, useRouter } from 'expo-router';
import { SymbolView } from 'expo-symbols';
import {
  Children,
  cloneElement,
  isValidElement,
  memo,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import {
  type LayoutChangeEvent,
  Platform,
  Pressable,
  RefreshControl,
  ScrollView,
  type ScrollViewProps,
  SectionList,
  Text,
  useWindowDimensions,
  View,
} from 'react-native';
import Animated from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import type { EntryRow, Template } from '@/modules/memlore-core';
import { ActionButton } from '@/src/components/ActionButton';
import {
  EntryRowTitle,
  EntryRowTop,
  LARGE_PREVIEW_LINES,
  useMarkScale,
} from '@/src/components/EntryRowTop';
import { EntrySwipe } from '@/src/components/EntrySwipe';
import { EntryThumb } from '@/src/components/EntryThumb';
import { ErrorText } from '@/src/components/ErrorText';
import { JournalPicker } from '@/src/components/JournalPicker';
import { PasswordSheet } from '@/src/components/PasswordSheet';
import { TemplatePicker } from '@/src/components/TemplatePicker';
import { Card } from '@/src/components/ui/Card';
import { EmptyState } from '@/src/components/ui/EmptyState';
import { FadeIn } from '@/src/components/ui/FadeIn';
import { IconButton } from '@/src/components/ui/IconButton';
import { ScreenHeader } from '@/src/components/ui/ScreenHeader';
import { Title } from '@/src/components/ui/Title';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useEntries } from '@/src/hooks/useEntries';
import { useEntryThumb, useEntryThumbs } from '@/src/hooks/useEntryThumbs';
import { useLargeText } from '@/src/hooks/useLargeText';
import { useLockSession } from '@/src/hooks/useLockSession';
import { useSync, useSyncRefresh } from '@/src/hooks/useSync';
import { useJournals } from '@/src/hooks/useOrganize';
import { useReduceMotion } from '@/src/hooks/useReduceMotion';
import { useTheme } from '@/src/hooks/useTheme';
import { activeLocale, t } from '@/src/i18n';
import { type DayKey, groupByDay } from '@/src/lib/dayGroups';
import { tapLight } from '@/src/lib/haptics';
import { journalColors } from '@/src/lib/journalColors';
import { notedPreviewLines, notePreviewLines, thumbEpoch } from '@/src/lib/thumbCache';
import { closeGap, FADE_IN } from '@/src/theme/motion';
import { typeCap } from '@/src/theme/unistyles';

/** The lines a row's preview may take. */
const PREVIEW_LINES = 2;

/**
 * The list counts cells, and a day's label and its end are one each: a day with one entry is
 * three. 20 are about 7 such rows, more than a screen, or 18 rows of one day. Ten would be
 * only three rows.
 */
const CELLS_PER_BATCH = 20;
/** In screens: three above and three below the one seen. */
const WINDOW_SCREENS = 7;
/** In screens, before the end: the next rows are asked for while there is still room to scroll. */
const LOAD_AHEAD = 2;

const timeFormat = new Intl.DateTimeFormat(activeLocale, { hour: 'numeric', minute: '2-digit' });
const dayFormat = new Intl.DateTimeFormat(activeLocale, {
  weekday: 'short',
  month: 'short',
  day: 'numeric',
});
const monthDayFormat = new Intl.DateTimeFormat(activeLocale, { month: 'long', day: 'numeric' });
const monthDayYearFormat = new Intl.DateTimeFormat(activeLocale, {
  year: 'numeric',
  month: 'long',
  day: 'numeric',
});
const weekdayFormat = new Intl.DateTimeFormat(activeLocale, { weekday: 'long' });

/** A day's heading and what stands small beside it: "Today" + the date, else the date + its weekday. */
function dayTitle(key: DayKey, now: Date): { title: string; caption: string } {
  if (key === 'today') return { title: t('nav:entry_list.today'), caption: dayFormat.format(now) };
  if (key === 'yesterday') {
    const date = new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1);
    return { title: t('nav:entry_list.yesterday'), caption: dayFormat.format(date) };
  }
  const [year, month, day] = key.split('-').map(Number);
  const date = new Date(year, month - 1, day);
  const format = year === now.getFullYear() ? monthDayFormat : monthDayYearFormat;
  return { title: format.format(date), caption: weekdayFormat.format(date) };
}

/**
 * The entries of every listed journal, or of the one in the `journal` param
 * (set by the Journals tab and the filter picker), newest first, one card each under its day.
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
  // Once for the list: every row that asked would listen for itself.
  const reduceMotion = useReduceMotion();
  const large = useLargeText();
  const { theme } = useTheme();
  const [pickerOpen, setPickerOpen] = useState(false);
  const [templatePickerOpen, setTemplatePickerOpen] = useState(false);
  // Both new-entry buttons dim at once while `createEntry` runs.
  const [creating, setCreating] = useState(false);
  // The covered row whose reveal sheet is open; the entry it opens once revealed.
  const [revealFor, setRevealFor] = useState<string | null>(null);
  const openAfterReveal = useRef<string | null>(null);
  // Shuts the row that is swiped open.
  const closeSwiped = useRef<(() => void) | null>(null);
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

  // The start of the day: "Today" moves on at midnight.
  const today = new Date().setHours(0, 0, 0, 0);
  // A locked row while not revealed is redacted by the engine (Covered). Under
  // Hidden (show existence off) the next read omits it; until then it is left out.
  // So is an invisible row once its vault closed.
  const sections = useMemo(() => {
    const listed = list.rows.filter((row) => !row.isInvisible || vaultShown);
    const shown = session.showExistence
      ? listed
      : listed.filter((row) => !row.isLocked || session.revealed);
    let index = 0;
    return groupByDay(shown, new Date(today)).map((group) => ({
      key: group.key,
      // The flat index across sections, for `entry-row-<index>`.
      data: group.items.map((row, i) => ({
        row,
        index: index++,
        first: i === 0,
        last: i === group.items.length - 1,
      })),
    }));
  }, [list.rows, vaultShown, session.showExistence, session.revealed, today]);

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
  const listedJournals = useMemo(() => {
    const unhidden = journals.filter((journal) => !journal.isInvisible || vaultShown);
    return session.showExistence
      ? unhidden
      : unhidden.filter((journal) => !journal.isLocked || session.revealed);
  }, [journals, vaultShown, session.showExistence, session.revealed]);
  const filterLabel =
    listedJournals.find((journal) => journal.id === journalId)?.name ??
    t('nav:entry_list.filter.journal.all');
  // Rows name their journal only where the list mixes several.
  const rowJournals = useMemo(() => {
    if (journalId !== null || listedJournals.length < 2) return null;
    const colors = journalColors(listedJournals, theme.colors);
    return new Map(
      listedJournals.map(({ id, name }) => [
        id,
        { name, color: colors.get(id) ?? theme.colors.viz1 },
      ]),
    );
  }, [journalId, listedJournals, theme.colors]);

  function selectJournal(id: string | null) {
    setPickerOpen(false);
    router.setParams({ journal: id ?? '' });
  }

  /** One row at a time is swiped open (`close` is the next one's), and none while the list moves. */
  function closeSwipe(close: (() => void) | null = null) {
    if (closeSwiped.current !== close) closeSwiped.current?.();
    closeSwiped.current = close;
  }

  // The tap navigates in the same frame; the entry screen shows the cached row.
  function open(id: string) {
    closeSwipe();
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

  // What a row calls: one object for the life of the list, as a new one would draw every row
  // again. What a row may show is never read here: it comes with its props.
  const latest = useRef<RowActions>(null);
  latest.current = {
    open,
    reveal: askReveal,
    favorite: (id) => void list.toggleFavorite(id),
    trash: (id) => {
      closeGap(reduceMotion);
      void list.trash(id);
    },
    swiped: closeSwipe,
  };
  const [actions] = useState<RowActions>(() => ({
    open: (id) => latest.current?.open(id),
    reveal: (id) => latest.current?.reveal(id),
    favorite: (id) => latest.current?.favorite(id),
    trash: (id) => latest.current?.trash(id),
    swiped: (close) => latest.current?.swiped(close),
  }));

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
    tapLight();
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
            <Text
              style={styles.filterLabel}
              maxFontSizeMultiplier={typeCap(theme.type.screenTitle.fontSize)}
              numberOfLines={1}
              adjustsFontSizeToFit
              minimumFontScale={0.6}
            >
              {filterLabel}
            </Text>
            <FilterChevron />
          </Pressable>
        }
        caption={
          <Text testID="entry-count" style={styles.count}>
            {/* A closing vault's entries are off the list, and still in the total. */}
            {list.total === null || closingVault
              ? '…'
              : t('nav:entry_list.entry_count', { count: list.total })}
          </Text>
        }
        right={
          <>
            {vaultShown ? (
              <Animated.View entering={FADE_IN}>
                <IconButton
                  testID="invisible-vault-indicator"
                  symbol="eye"
                  variant="accent"
                  accessibilityLabel={t('nav:sidebar.lock_invisible')}
                  onPress={() => void closeVault()}
                />
              </Animated.View>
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
        renderItem={({ item: { row, index, first, last } }) => {
          const covered = row.isLocked && !session.revealed;
          const journal = covered ? undefined : rowJournals?.get(row.journalId);
          return (
            <EntryItem
              row={row}
              index={index}
              first={first}
              last={last}
              covered={covered}
              readable={!covered && (!row.isInvisible || vaultShown)}
              journalName={journal?.name}
              journalColor={journal?.color}
              reduceMotion={reduceMotion}
              actions={actions}
            />
          );
        }}
        renderSectionHeader={({ section }) => <DayLabel day={section.key} today={today} />}
        renderScrollComponent={renderListScroll}
        initialNumToRender={CELLS_PER_BATCH}
        maxToRenderPerBatch={CELLS_PER_BATCH}
        windowSize={WINDOW_SCREENS}
        // With large text a day's label is a quarter of the screen: it scrolls away with its rows.
        stickySectionHeadersEnabled={!large}
        onScrollBeginDrag={() => closeSwipe()}
        contentContainerStyle={styles.listContent}
        onEndReached={() => void list.loadMore()}
        onEndReachedThreshold={LOAD_AHEAD}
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
                  size="lg"
                  symbol="square.and.pencil"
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
      <View style={styles.compose}>
        <IconButton
          testID="new-entry-button"
          symbol="square.and.pencil"
          variant="accent"
          size={64}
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

/** What the list gives a cell (React Native 0.88, `VirtualizedListCellRenderer`). */
interface CellProps {
  cellKey: string;
  index: number;
  onCellLayout?: (event: LayoutChangeEvent, cellKey: string, index: number) => void;
  onLayout?: (event: LayoutChangeEvent) => void;
}

/**
 * The list's scroll view, which tells the list where its sticky day labels are. React Native
 * puts a sticky cell in a wrapper, and the cell then reports its place in that wrapper: 0. The
 * list looks rows up by these places and sizes what it does not draw with them, so with many
 * days it drew rows far from the ones on screen and its content shrank under the finger. The
 * wrapper does call a cell's `onLayout` with the real place: the report goes through that. It
 * changes nothing where a later version names these props otherwise; check it at an upgrade.
 */
function ListScroll({ children, ...props }: ScrollViewProps) {
  const sticky = props.stickyHeaderIndices;
  return (
    <ScrollView {...props}>
      {sticky?.length
        ? Children.toArray(children).map((cell, i) => {
            if (!sticky.includes(i) || !isValidElement<CellProps>(cell)) return cell;
            const { onCellLayout, cellKey, index } = cell.props;
            if (typeof onCellLayout !== 'function') return cell;
            return cloneElement(cell, {
              onCellLayout: undefined,
              onLayout: (event) => onCellLayout(event, cellKey, index),
            });
          })
        : children}
    </ScrollView>
  );
}

/** Not inline: the list adds its ref and its cells to this element. */
const renderListScroll = (props: ScrollViewProps) => <ListScroll {...props} />;

/** `today`: the start of the current day, in ms. */
const DayLabel = memo(function DayLabel({ day, today }: { day: DayKey; today: number }) {
  const large = useLargeText();
  const { title, caption } = dayTitle(day, new Date(today));
  return (
    <View
      accessible
      accessibilityRole="header"
      style={[styles.sectionHeader, large && styles.sectionHeaderLarge]}
    >
      <View pointerEvents="none" style={styles.fadeAbove} />
      <View pointerEvents="none" style={styles.fadeBelow} />
      <Title type="section" header={false} style={day === 'today' && styles.today}>
        {title}
      </Title>
      <Text style={styles.dayCaption}>{caption}</Text>
    </View>
  );
});

interface RowActions {
  open: (id: string) => void;
  /** Of a covered row. */
  reveal: (id: string) => void;
  favorite: (id: string) => void;
  trash: (id: string) => void;
  /** It was swiped open; `close` shuts it. */
  swiped: (close: () => void) => void;
}

/**
 * One entry's card. Drawn again only when something it shows changed, so a page that arrives
 * draws its own rows: every prop is a plain value, the engine's row or the list's one `actions`.
 */
const EntryItem = memo(function EntryItem(props: {
  row: EntryRow;
  index: number;
  /** Of its day. */
  first: boolean;
  last: boolean;
  /** Locked and not revealed: a lock and its time. */
  covered: boolean;
  /** Its picture may show. */
  readable: boolean;
  journalName?: string;
  journalColor?: string;
  reduceMotion: boolean;
  actions: RowActions;
}) {
  const { row, actions, journalName, journalColor } = props;
  const place = [styles.card, props.first && styles.cardFirst, props.last && styles.cardLast];
  if (props.covered) {
    return (
      <Card style={place}>
        {/* The tap shows the reveal sheet at once (no data needed). */}
        <CoveredRow row={row} onPress={() => actions.reveal(row.id)} />
      </Card>
    );
  }
  const onFavorite = () => actions.favorite(row.id);
  const onTrash = () => actions.trash(row.id);
  return (
    <EntrySwipe
      favorite={row.isFavorite}
      onFavorite={onFavorite}
      onTrash={onTrash}
      onOpen={actions.swiped}
      style={place}
    >
      <Card>
        <EntryListRow
          row={row}
          readable={props.readable}
          index={props.index}
          journal={
            journalName !== undefined && journalColor !== undefined
              ? { name: journalName, color: journalColor }
              : undefined
          }
          reduceMotion={props.reduceMotion}
          onPress={() => actions.open(row.id)}
          onFavorite={onFavorite}
          onTrash={onTrash}
        />
      </Card>
    </EntrySwipe>
  );
});

function FilterChevron() {
  const { theme } = useTheme();
  const scale = useMarkScale();
  return (
    <SymbolView
      name="chevron.down"
      tintColor={theme.colors.fgSecondary}
      size={theme.symbol.sm * scale}
    />
  );
}

function EntryListRow(props: {
  row: EntryRow;
  /** Its picture may show: not while it is covered, or once its vault closed. */
  readable: boolean;
  index: number;
  /** Named after the time when given. */
  journal?: { name: string; color: string };
  reduceMotion: boolean;
  onPress: () => void;
  /** What a swipe offers, for VoiceOver. */
  onFavorite: () => void;
  onTrash: () => void;
}) {
  const { row, journal } = props;
  const loaded = useEntryThumb(row.id);
  const thumb = props.readable ? loaded : null;
  // The one it was mounted in: a row never outlives a change of the list's view.
  const [epoch] = useState(thumbEpoch);
  const preview = row.previewText;
  const large = useLargeText();
  const previewMax = large ? LARGE_PREVIEW_LINES : PREVIEW_LINES;
  const { fontScale } = useWindowDimensions();
  // Its lines are counted in this face and size: another skin's, or a larger text, may break them elsewhere.
  const { fontFamily } = useTheme().theme.type.preview;
  const measured = `${fontFamily}\n${fontScale}\n${preview}`;
  // Counted again since the picture is there. State: the compiler keeps what it read from the notes.
  const [recount, setRecount] = useState<{ of: string; lines: number } | null>(null);
  const noted = thumb ? notedPreviewLines(row.id, measured) : null;
  const lines = recount?.of === measured ? recount.lines : noted;
  const note = (counted: number) => notePreviewLines(row.id, measured, counted, epoch);
  const top = (
    <EntryRowTop
      when={timeFormat.format(row.entryDate * 1000)}
      journal={journal}
      favorite={row.isFavorite}
      emotion={row.emotion}
    />
  );
  return (
    <Pressable
      testID={`entry-row-${props.index}`}
      accessibilityRole="button"
      accessibilityActions={[
        {
          name: 'favorite',
          label: t(row.isFavorite ? 'editor:pills.fav_remove' : 'editor:pills.fav_add'),
        },
        { name: 'trash', label: t('mobile.entries.swipe_trash') },
      ]}
      onAccessibilityAction={(event) => {
        if (event.nativeEvent.actionName === 'favorite') props.onFavorite();
        else if (event.nativeEvent.actionName === 'trash') props.onTrash();
      }}
      onPress={props.onPress}
      style={({ pressed }) => [styles.row, pressed && styles.rowPressed]}
    >
      <View style={[styles.rowBody, thumb && !large && styles.rowBodyPictured]}>
        {large ? (
          // The picture's place is there before the picture is: beside the stacked marks, where
          // its arrival moves nothing. The title and the preview keep the row's width.
          <View style={styles.rowTopPictured}>
            {top}
            {thumb ? (
              <EntryThumb key={thumb.mediaId} thumb={thumb} reduceMotion={props.reduceMotion} />
            ) : null}
          </View>
        ) : (
          top
        )}
        <EntryRowTitle title={row.title?.trim() || t('nav:media_gallery.untitled')} />
        {preview ? (
          <Text
            style={styles.preview}
            // A picture narrows the text; one more line would change the row's height.
            numberOfLines={(thumb && !large && lines) || previewMax}
            onTextLayout={(event) => {
              if (!thumb) note(event.nativeEvent.lines.length);
            }}
          >
            {preview}
          </Text>
        ) : null}
        {/* The picture was there before this face was: counted again, unseen, at the full width. */}
        {preview && thumb && !large && lines === null ? (
          <View accessibilityElementsHidden pointerEvents="none" style={styles.uncounted}>
            <Text
              style={styles.preview}
              numberOfLines={PREVIEW_LINES}
              onTextLayout={(event) => {
                const counted = event.nativeEvent.lines.length;
                note(counted);
                setRecount({ of: measured, lines: counted });
              }}
            >
              {preview}
            </Text>
          </View>
        ) : null}
        {thumb && !large ? (
          <EntryThumb key={thumb.mediaId} thumb={thumb} reduceMotion={props.reduceMotion} />
        ) : null}
      </View>
    </Pressable>
  );
}

/** A locked entry shown redacted (Covered): a lock and its time, nothing else. */
function CoveredRow(props: { row: EntryRow; onPress: () => void }) {
  const { theme } = useTheme();
  const large = useLargeText();
  const scale = useMarkScale();
  return (
    <Pressable
      testID="entry-row-locked"
      accessibilityRole="button"
      onPress={props.onPress}
      style={({ pressed }) => [styles.row, pressed && styles.rowPressed]}
    >
      <View style={styles.rowBody}>
        <View style={[styles.rowTop, large && styles.rowTopLarge]}>
          {/* Hidden: the text says it, and the row's label would start with "lock". */}
          <SymbolView
            accessibilityElementsHidden
            name="lock.fill"
            tintColor={theme.colors.fgMuted}
            size={14 * scale}
          />
          <Text
            style={[styles.lockedTitle, large && styles.lockedTitleLarge]}
            numberOfLines={large ? undefined : 1}
          >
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

const styles = StyleSheet.create((theme, rt) => ({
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
    color: theme.colors.fg,
  },
  count: {
    ...theme.type.caption,
    color: theme.colors.fgMuted,
  },
  error: {
    paddingBottom: theme.space(2),
    paddingHorizontal: theme.space(5),
  },
  // The last row scrolls clear of the compose button, which is above the tab bar.
  listContent: {
    paddingBottom: theme.tabBarRoom(rt.insets.bottom) + theme.space(16),
  },
  compose: {
    position: 'absolute',
    right: theme.layout.gutter,
    bottom: theme.tabBarRoom(rt.insets.bottom),
  },
  sectionHeader: {
    flexDirection: 'row',
    alignItems: 'baseline',
    gap: theme.space(2),
    paddingTop: theme.space(1),
    paddingHorizontal: theme.layout.gutter,
    // Opaque: the cards scroll under the sticky label.
    backgroundColor: theme.colors.page,
  },
  // The weekday under the date: beside it, it would leave the screen.
  sectionHeaderLarge: {
    flexDirection: 'column',
    alignItems: 'flex-start',
    gap: 0,
  },
  // The label's edges are soft where they cut a card's shadow, or a card that scrolls under it.
  fadeAbove: {
    position: 'absolute',
    bottom: '100%',
    left: 0,
    right: 0,
    height: theme.space(6),
    transform: [{ scaleY: -1 }],
    experimental_backgroundImage: theme.material.fadeDown,
  },
  fadeBelow: {
    position: 'absolute',
    top: '100%',
    left: 0,
    right: 0,
    height: theme.space(2),
    experimental_backgroundImage: theme.material.fadeDown,
  },
  today: {
    color: theme.colors.accentText,
  },
  dayCaption: {
    ...theme.type.caption,
    color: theme.colors.fgMuted,
  },
  card: {
    marginBottom: theme.layout.gap,
    marginHorizontal: theme.layout.gutter,
  },
  // Clear of the fades of its day's label and of the next one's.
  cardFirst: {
    marginTop: theme.space(2),
  },
  cardLast: {
    marginBottom: theme.space(6),
  },
  row: {
    paddingHorizontal: theme.layout.card,
  },
  rowPressed: {
    backgroundColor: theme.colors.rowPressed,
  },
  rowBody: {
    gap: theme.space(0.5),
    paddingVertical: theme.space(3.5),
  },
  // Room for the picture, which is absolute.
  rowBodyPictured: {
    paddingRight: theme.layout.thumb + theme.space(3.5),
  },
  // With large text. As high as a picture needs with one line in it, so every row is before
  // its picture comes. `EntryThumb` keeps `space(2)` off the top and the bottom of what it is in.
  rowTopPictured: {
    minHeight: theme.layout.row + theme.space(2) * 2,
    marginVertical: -theme.space(2),
    paddingVertical: theme.space(2),
    paddingRight: theme.layout.thumb + theme.space(3.5),
    justifyContent: 'center',
  },
  rowTop: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(2),
  },
  // As `EntryRowTop` stacks the others.
  rowTopLarge: {
    flexDirection: 'column',
    alignItems: 'flex-start',
    gap: theme.space(1),
  },
  // The UI face: it is the app's label, not an entry's title.
  lockedTitle: {
    flex: 1,
    ...theme.type.body,
    top: theme.textDrop.md,
    color: theme.colors.fgMuted,
  },
  lockedTitleLarge: {
    flex: 0,
  },
  time: {
    ...theme.type.caption,
    top: theme.textDrop.sm,
    color: theme.colors.fgMuted,
  },
  uncounted: {
    position: 'absolute',
    left: 0,
    right: 0,
    opacity: 0,
  },
  preview: {
    ...theme.type.preview,
    color: theme.colors.fgSecondary,
  },
}));
