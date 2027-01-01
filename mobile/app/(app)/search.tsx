import { Stack, useRouter } from 'expo-router';
import { useHeaderHeight } from 'expo-router/react-navigation';
import { SymbolView } from 'expo-symbols';
import { useEffect, useState } from 'react';
import {
  FlatList,
  KeyboardAvoidingView,
  Pressable,
  ScrollView,
  StyleSheet as NativeStyleSheet,
  Text,
  View,
} from 'react-native';
import Animated from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import type { Emotion, SearchResult } from '@/modules/memlore-core';
import {
  EntryRowTitle,
  EntryRowTop,
  LARGE_PREVIEW_LINES,
} from '@/src/components/EntryRowTop';
import { ErrorText } from '@/src/components/ErrorText';
import { JournalPicker } from '@/src/components/JournalPicker';
import { TagPicker } from '@/src/components/TagPicker';
import { Card } from '@/src/components/ui/Card';
import { EmptyState } from '@/src/components/ui/EmptyState';
import { FadeIn } from '@/src/components/ui/FadeIn';
import { ListRow } from '@/src/components/ui/ListRow';
import { Pill } from '@/src/components/ui/Pill';
import { Sheet } from '@/src/components/ui/Sheet';
import { TextField } from '@/src/components/ui/TextField';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useLargeText } from '@/src/hooks/useLargeText';
import { useLockSession } from '@/src/hooks/useLockSession';
import { useJournals } from '@/src/hooks/useOrganize';
import { type SearchUiFilters, useSearch } from '@/src/hooks/useSearch';
import { useTheme } from '@/src/hooks/useTheme';
import { activeLocale, t } from '@/src/i18n';
import { EMOTION_EMOJI, EMOTIONS } from '@/src/lib/emotions';
import { journalColors } from '@/src/lib/journalColors';
import { highlightParts, RANGE_PRESETS, type RangePreset } from '@/src/lib/searchText';
import { FADE_IN } from '@/src/theme/motion';

const NO_FILTERS: SearchUiFilters = { journalId: null, tagIds: [], emotions: [], range: 'all' };

const dateFormat = new Intl.DateTimeFormat(activeLocale, {
  year: 'numeric',
  month: 'short',
  day: 'numeric',
});

/**
 * Keyword search over the listed entries, accent-insensitive, with filters
 * (journal, tags, emotions, time range). Matches are highlighted in each
 * result's title and preview; a tap opens the entry. With large text the filters are one
 * sideways row that scrolls away with the results: above the list they left it no room.
 */
export default function SearchScreen() {
  const router = useRouter();
  // The keyboard's frame is in window coordinates; this screen starts below the header.
  const headerHeight = useHeaderHeight();
  const [query, setQuery] = useState('');
  const [filters, setFilters] = useState<SearchUiFilters>(NO_FILTERS);
  const [journalPickerOpen, setJournalPickerOpen] = useState(false);
  const [tagPickerOpen, setTagPickerOpen] = useState(false);
  const [rangeOpen, setRangeOpen] = useState(false);
  const session = useLockSession();
  const { theme } = useTheme();
  const large = useLargeText();
  const search = useSearch(query, filters);
  const { journals } = useJournals();
  const showSpinner = useDelayed(search.loading && search.results.length === 0);
  // The filter's journal is gone, or locked or invisible now (a re-lock): back to all journals, as
  // in the Entries tab.
  useEffect(() => {
    if (search.journalGone) setFilters((f) => ({ ...f, journalId: null }));
  }, [search.journalGone]);
  const trimmed = query.trim();
  const found = search.results.length > 0;

  const journalName = journals.find((journal) => journal.id === filters.journalId)?.name;
  const tagCount = filters.tagIds.length;
  const rangeLabel = t(`nav:entry_list.filter.range.${filters.range}`);
  // The journals the Entries tab lists, so a journal has the same colour on both screens.
  const unhidden = journals.filter((journal) => !journal.isInvisible || session.vaultOpen);
  const listed = session.showExistence
    ? unhidden
    : unhidden.filter((journal) => !journal.isLocked || session.revealed);
  const colors = journalColors(listed, theme.colors);
  // Rows name their journal only where the results may mix several.
  const rowJournals =
    filters.journalId === null && listed.length > 1
      ? new Map(
          listed.map(({ id, name }) => [id, { name, color: colors.get(id) ?? theme.colors.viz1 }]),
        )
      : null;

  function selectJournal(id: string | null) {
    setJournalPickerOpen(false);
    setFilters((f) => ({ ...f, journalId: id }));
  }

  function selectRange(range: RangePreset) {
    setRangeOpen(false);
    setFilters((f) => ({ ...f, range }));
  }

  function toggleEmotion(emotion: Emotion) {
    setFilters((f) => ({
      ...f,
      emotions: f.emotions.includes(emotion)
        ? f.emotions.filter((e) => e !== emotion)
        : [...f.emotions, emotion],
    }));
  }

  // The tap navigates in the same frame; the entry screen loads the entry.
  function open(id: string) {
    router.push({ pathname: '/entry/[id]', params: { id } });
  }

  const places = (
    <>
      <Pill
        testID="search-journal-filter"
        label={journalName ?? t('mobile.search.filter.journal')}
        symbol="chevron.down"
        fill={!large}
        selected={filters.journalId !== null}
        onPress={() => setJournalPickerOpen(true)}
        style={large && styles.pillSideways}
      />
      <Pill
        testID="search-tag-filter"
        label={
          tagCount > 0
            ? t('mobile.search.filter.tags_count', { count: tagCount })
            : t('mobile.search.filter.tags')
        }
        symbol="chevron.down"
        fill={!large}
        selected={tagCount > 0}
        onPress={() => setTagPickerOpen(true)}
      />
      <Pill
        testID="search-range-filter"
        label={rangeLabel}
        accessibilityLabel={`${t('nav:entry_list.filter.range_menu_label')}, ${rangeLabel}`}
        leading={
          <SymbolView
            name="calendar"
            tintColor={
              theme.material.slab[filters.range === 'all' ? 'raised' : 'selected'].label
            }
            size={15}
          />
        }
        symbol="chevron.down"
        fill={!large}
        selected={filters.range !== 'all'}
        onPress={() => setRangeOpen(true)}
      />
    </>
  );
  const moods = EMOTIONS.map((emotion) => {
    const on = filters.emotions.includes(emotion);
    return (
      <Pill
        key={emotion}
        testID={`search-emotion-${emotion}`}
        label={t(`editor:emotion.${emotion}`)}
        leading={
          <Text allowFontScaling={false} style={styles.face}>
            {EMOTION_EMOJI[emotion]}
          </Text>
        }
        fill={!large}
        role="checkbox"
        accessibilityState={{ checked: on }}
        selected={on}
        onPress={() => toggleEmotion(emotion)}
      />
    );
  });

  return (
    <View style={styles.screen}>
      <Stack.Screen options={{ title: t('mobile.search.title') }} />
      <View style={styles.head}>
        <View pointerEvents="none" style={styles.fade} />
        <TextField
          testID="search-input"
          symbol="magnifyingglass"
          value={query}
          onChangeText={setQuery}
          autoFocus
          placeholder={t('mobile.search.input_placeholder')}
          accessibilityLabel={t('mobile.search.input_aria')}
          autoCapitalize="none"
          autoCorrect={false}
          clearButtonMode="while-editing"
          returnKeyType="search"
        />
        {large ? null : (
          <>
            <View style={styles.pills}>{places}</View>
            <View style={styles.pills}>{moods}</View>
          </>
        )}
      </View>
      {search.error ? (
        <View style={styles.error}>
          <ErrorText message={t('mobile.error')} />
        </View>
      ) : null}
      {/* The list ends at the keyboard, so an empty state is centred above it. */}
      <KeyboardAvoidingView
        style={styles.screen}
        behavior="padding"
        keyboardVerticalOffset={headerHeight}
      >
        {/* The list fades in when it gets its first results; each letter typed then only swaps rows. */}
        <Animated.View
          // With large text the filters are in it too, so it stays.
          key={found || large ? 'results' : 'none'}
          entering={found && !large ? FADE_IN : undefined}
          style={layers.fill}
        >
          <FlatList
            data={search.results}
            keyExtractor={(result) => result.id}
            keyboardShouldPersistTaps="handled"
            keyboardDismissMode="on-drag"
            contentContainerStyle={[styles.list, !found && !large && styles.listEmpty]}
            ListHeaderComponent={
              large ? (
                <ScrollView
                  horizontal
                  showsHorizontalScrollIndicator={false}
                  keyboardShouldPersistTaps="handled"
                  style={styles.sideways}
                  contentContainerStyle={styles.sidewaysPills}
                >
                  {places}
                  {moods}
                </ScrollView>
              ) : undefined
            }
            renderItem={({ item, index }) => (
              <Card>
                <ResultRow
                  result={item}
                  index={index}
                  query={trimmed}
                  journal={rowJournals?.get(item.journalId)}
                  onPress={() => open(item.id)}
                />
              </Card>
            )}
            ListEmptyComponent={
              !search.active ? (
                <EmptyState
                  testID="search-hint"
                  // No disc with large text: the words have to show above the keyboard.
                  symbol={large ? undefined : 'magnifyingglass'}
                  title={t('mobile.search.placeholder_title')}
                  hint={t('mobile.search.placeholder_hint')}
                />
              ) : search.loading ? (
                <FadeIn visible={showSpinner} />
              ) : search.error ? undefined : (
                <EmptyState
                  testID="search-empty"
                  symbol={large ? undefined : 'text.magnifyingglass'}
                  title={
                    trimmed
                      ? t('mobile.search.empty_keyword', { query: trimmed })
                      : t('mobile.search.empty_filtered_no_query')
                  }
                />
              )
            }
          />
        </Animated.View>
      </KeyboardAvoidingView>
      <JournalPicker
        visible={journalPickerOpen}
        title={t('mobile.search.filter.journal')}
        selectedId={filters.journalId}
        includeAll
        onSelect={selectJournal}
        onClose={() => setJournalPickerOpen(false)}
      />
      <TagPicker
        visible={tagPickerOpen}
        onClose={() => setTagPickerOpen(false)}
        selectedTagIds={filters.tagIds}
        onAdd={(tag) =>
          setFilters((f) =>
            f.tagIds.includes(tag.id) ? f : { ...f, tagIds: [...f.tagIds, tag.id] },
          )
        }
        onRemove={(tagId) =>
          setFilters((f) => ({ ...f, tagIds: f.tagIds.filter((id) => id !== tagId) }))
        }
        allowCreate={false}
      />
      <Sheet
        testID="range-picker"
        visible={rangeOpen}
        title={t('nav:entry_list.filter.range_menu_label')}
        right={{ label: t('mobile.done'), onPress: () => setRangeOpen(false) }}
        onClose={() => setRangeOpen(false)}
      >
        <Card>
          {RANGE_PRESETS.map((range) => (
            <ListRow
              key={range}
              testID={`search-range-${range}`}
              symbol="calendar"
              label={t(`nav:entry_list.filter.range.${range}`)}
              checked={filters.range === range}
              onPress={() => selectRange(range)}
            />
          ))}
        </Card>
      </Sheet>
    </View>
  );
}

/** `text` with the query's words marked. */
function Highlighted(props: { text: string; query: string }) {
  return highlightParts(props.text, props.query).map((part, i) =>
    part.match ? (
      <Text key={i} style={styles.match}>
        {part.text}
      </Text>
    ) : (
      part.text
    ),
  );
}

function ResultRow(props: {
  result: SearchResult;
  index: number;
  query: string;
  journal?: { name: string; color: string };
  onPress: () => void;
}) {
  const { result } = props;
  const large = useLargeText();
  const title = result.title?.trim() || t('nav:media_gallery.untitled');
  return (
    <Pressable
      testID={`search-result-${props.index}`}
      accessibilityRole="button"
      onPress={props.onPress}
      style={({ pressed }) => [styles.row, pressed && styles.rowPressed]}
    >
      <View style={styles.rowBody}>
        {/* TODO(later): no star or mood here, the engine's search answer does not carry them
            (docs/LATER.md "Mobile M8a — finishing notes"). */}
        <EntryRowTop when={dateFormat.format(result.entryDate * 1000)} journal={props.journal} />
        <EntryRowTitle title={title}>
          {result.title?.trim() ? <Highlighted text={title} query={props.query} /> : null}
        </EntryRowTitle>
        {result.previewText ? (
          <Text style={styles.preview} numberOfLines={large ? LARGE_PREVIEW_LINES : 2}>
            <Highlighted text={result.previewText} query={props.query} />
          </Text>
        ) : null}
      </View>
    </Pressable>
  );
}

// Unistyles does not mix with an animated view.
const layers = NativeStyleSheet.create({
  fill: { flex: 1 },
});

const styles = StyleSheet.create((theme, rt) => ({
  screen: {
    flex: 1,
  },
  // Over the list, which would cut the shadows of the chips.
  head: {
    zIndex: 1,
    gap: theme.space(3),
    paddingTop: theme.space(2),
    paddingBottom: theme.space(1),
    paddingHorizontal: theme.layout.gutter,
    backgroundColor: theme.colors.page,
  },
  // What scrolls out under it goes softly.
  fade: {
    position: 'absolute',
    top: '100%',
    left: 0,
    right: 0,
    height: theme.space(3),
    experimental_backgroundImage: theme.material.fadeDown,
  },
  // It wraps only for larger text.
  pills: {
    flexDirection: 'row',
    flexWrap: rt.fontScale > 1 ? 'wrap' : 'nowrap',
    gap: theme.space(2),
  },
  // Edge to edge over the list's own margins, with room for the lip and the shadow of its chips.
  sideways: {
    marginVertical: -theme.space(2),
    marginHorizontal: -theme.layout.gutter,
  },
  sidewaysPills: {
    gap: theme.space(2),
    paddingVertical: theme.space(2),
    paddingHorizontal: theme.layout.gutter,
  },
  // A long journal name ends in dots before it fills the row.
  pillSideways: {
    maxWidth: theme.space(70),
  },
  face: {
    fontSize: 17,
    lineHeight: 22,
  },
  error: {
    paddingTop: theme.space(1),
    paddingBottom: theme.space(2),
    paddingHorizontal: theme.layout.gutter,
  },
  list: {
    gap: theme.layout.gap,
    paddingTop: theme.space(3),
    paddingBottom: rt.insets.bottom + theme.space(7),
    paddingHorizontal: theme.layout.gutter,
  },
  // An empty state sits in the middle of the free space.
  listEmpty: {
    flexGrow: 1,
    justifyContent: 'center',
  },
  // The same card as in the Entries list ((tabs)/index.tsx).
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
  preview: {
    ...theme.type.preview,
    color: theme.colors.fgSecondary,
  },
  match: {
    backgroundColor: theme.colors.accentSoft,
    color: theme.colors.accentText,
  },
}));
