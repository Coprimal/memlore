import { Stack, useRouter } from 'expo-router';
import { useHeaderHeight } from 'expo-router/react-navigation';
import { useState } from 'react';
import { FlatList, KeyboardAvoidingView, Pressable, ScrollView, Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { Emotion, SearchResult } from '@/modules/memlore-core';
import { ErrorText } from '@/src/components/ErrorText';
import { JournalPicker } from '@/src/components/JournalPicker';
import { TagPicker } from '@/src/components/TagPicker';
import { CardSlice } from '@/src/components/ui/CardSlice';
import { EmptyState } from '@/src/components/ui/EmptyState';
import { FadeIn } from '@/src/components/ui/FadeIn';
import { Pill } from '@/src/components/ui/Pill';
import { TextField } from '@/src/components/ui/TextField';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useJournals } from '@/src/hooks/useOrganize';
import { type SearchUiFilters, useSearch } from '@/src/hooks/useSearch';
import { activeLocale, t } from '@/src/i18n';
import { highlightParts, RANGE_PRESETS } from '@/src/lib/searchText';

const EMOTIONS: readonly Emotion[] = ['bad', 'neutral', 'good'];

const NO_FILTERS: SearchUiFilters = { journalId: null, tagIds: [], emotions: [], range: 'all' };

const dateFormat = new Intl.DateTimeFormat(activeLocale, {
  year: 'numeric',
  month: 'short',
  day: 'numeric',
});

/**
 * Keyword search over the listed entries, accent-insensitive, with filters
 * (journal, tags, emotions, time range). Matches are highlighted in each
 * result's title and preview; a tap opens the entry.
 */
export default function SearchScreen() {
  const router = useRouter();
  // The keyboard's frame is in window coordinates; this screen starts below the header.
  const headerHeight = useHeaderHeight();
  const [query, setQuery] = useState('');
  const [filters, setFilters] = useState<SearchUiFilters>(NO_FILTERS);
  const [journalPickerOpen, setJournalPickerOpen] = useState(false);
  const [tagPickerOpen, setTagPickerOpen] = useState(false);
  const search = useSearch(query, filters);
  const { journals } = useJournals();
  const showSpinner = useDelayed(search.loading && search.results.length === 0);
  const trimmed = query.trim();

  const journalName = journals.find((journal) => journal.id === filters.journalId)?.name;
  const tagCount = filters.tagIds.length;

  function selectJournal(id: string | null) {
    setJournalPickerOpen(false);
    setFilters((f) => ({ ...f, journalId: id }));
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

  return (
    <View style={styles.screen}>
      <Stack.Screen options={{ title: t('mobile.search.title') }} />
      <View style={styles.field}>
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
      </View>
      <ScrollView
        horizontal
        showsHorizontalScrollIndicator={false}
        keyboardShouldPersistTaps="handled"
        style={styles.pillRow}
        contentContainerStyle={styles.pills}
      >
        <Pill
          testID="search-journal-filter"
          label={journalName ?? t('mobile.search.filter.journal')}
          symbol="chevron.down"
          selected={filters.journalId !== null}
          onPress={() => setJournalPickerOpen(true)}
        />
        <Pill
          testID="search-tag-filter"
          label={
            tagCount > 0
              ? t('mobile.search.filter.tags_count', { count: tagCount })
              : t('mobile.search.filter.tags')
          }
          symbol="chevron.down"
          selected={tagCount > 0}
          onPress={() => setTagPickerOpen(true)}
        />
        <View style={styles.pillDivider} />
        {EMOTIONS.map((emotion) => {
          const on = filters.emotions.includes(emotion);
          return (
            <Pill
              key={emotion}
              testID={`search-emotion-${emotion}`}
              label={t(`editor:emotion.${emotion}`)}
              leading={
                <View
                  style={[
                    styles.dot,
                    emotion === 'good'
                      ? styles.dotGood
                      : emotion === 'neutral'
                        ? styles.dotNeutral
                        : styles.dotBad,
                    on && styles.dotOn,
                  ]}
                />
              }
              role="checkbox"
              accessibilityState={{ checked: on }}
              selected={on}
              onPress={() => toggleEmotion(emotion)}
            />
          );
        })}
        <View style={styles.pillDivider} />
        <View
          style={styles.ranges}
          accessibilityLabel={t('nav:entry_list.filter.range_menu_label')}
        >
          {RANGE_PRESETS.map((range) => {
            const on = filters.range === range;
            return (
              <Pill
                key={range}
                testID={`search-range-${range}`}
                label={t(`nav:entry_list.filter.range.${range}`)}
                role="radio"
                accessibilityState={{ selected: on }}
                selected={on}
                onPress={() => setFilters((f) => ({ ...f, range }))}
              />
            );
          })}
        </View>
      </ScrollView>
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
        <FlatList
          data={search.results}
          keyExtractor={(result) => result.id}
          keyboardShouldPersistTaps="handled"
          keyboardDismissMode="on-drag"
          contentContainerStyle={[styles.list, search.results.length === 0 && styles.listEmpty]}
          renderItem={({ item, index }) => (
            <CardSlice first={index === 0} last={index === search.results.length - 1}>
              <ResultRow
                result={item}
                index={index}
                query={trimmed}
                onPress={() => open(item.id)}
              />
            </CardSlice>
          )}
          ListEmptyComponent={
            !search.active ? (
              <EmptyState
                testID="search-hint"
                symbol="magnifyingglass"
                title={t('mobile.search.placeholder_title')}
                hint={t('mobile.search.placeholder_hint')}
              />
            ) : search.loading ? (
              <FadeIn visible={showSpinner} />
            ) : search.error ? undefined : (
              <EmptyState
                testID="search-empty"
                symbol="text.magnifyingglass"
                title={
                  trimmed
                    ? t('mobile.search.empty_keyword', { query: trimmed })
                    : t('mobile.search.empty_filtered_no_query')
                }
              />
            )
          }
        />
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
  onPress: () => void;
}) {
  const { result } = props;
  const title = result.title?.trim();
  return (
    <Pressable
      testID={`search-result-${props.index}`}
      accessibilityRole="button"
      onPress={props.onPress}
      style={({ pressed }) => [styles.row, pressed && styles.rowPressed]}
    >
      <View style={[styles.rowBody, props.index > 0 && styles.divider]}>
        <View style={styles.rowTop}>
          <Text style={styles.title} numberOfLines={1}>
            {title ? (
              <Highlighted text={title} query={props.query} />
            ) : (
              t('nav:media_gallery.untitled')
            )}
          </Text>
          <Text style={styles.date}>{dateFormat.format(result.entryDate * 1000)}</Text>
        </View>
        {result.previewText ? (
          <Text style={styles.preview} numberOfLines={2}>
            <Highlighted text={result.previewText} query={props.query} />
          </Text>
        ) : null}
      </View>
    </Pressable>
  );
}

const styles = StyleSheet.create((theme, rt) => ({
  screen: {
    flex: 1,
  },
  field: {
    paddingTop: theme.space(1),
    paddingBottom: theme.space(2),
    paddingHorizontal: theme.space(5),
  },
  pillRow: {
    flexGrow: 0,
  },
  pills: {
    alignItems: 'center',
    gap: theme.space(2),
    // Vertical room for the pills' touch area.
    paddingTop: theme.space(1),
    paddingBottom: theme.space(2),
    paddingHorizontal: theme.space(5),
  },
  // Between what filters by group, by mood and by time.
  pillDivider: {
    width: StyleSheet.hairlineWidth,
    height: theme.space(5),
    backgroundColor: theme.colors.borderStrong,
  },
  ranges: {
    flexDirection: 'row',
    gap: theme.space(2),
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
  // The mood colours vanish on the accent without a ring.
  dotOn: {
    borderWidth: 1.5,
    borderColor: theme.colors.fgInverse,
  },
  // The same row as in the Entries list ((tabs)/index.tsx).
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
  date: {
    ...theme.type.caption,
    top: theme.space(0.5),
    color: theme.colors.fgMuted,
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
