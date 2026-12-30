import { useMemo, useState } from 'react';
import { FlatList, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { Tag } from '@/modules/memlore-core';
import { ErrorText } from '@/src/components/ErrorText';
import { CardSlice } from '@/src/components/ui/CardSlice';
import { EmptyState } from '@/src/components/ui/EmptyState';
import { FadeIn } from '@/src/components/ui/FadeIn';
import { ListRow } from '@/src/components/ui/ListRow';
import { Sheet } from '@/src/components/ui/Sheet';
import { TextField } from '@/src/components/ui/TextField';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useTags } from '@/src/hooks/useOrganize';
import { t } from '@/src/i18n';

/** Case- and diacritic-blind form for search ("viec" finds "Việc"). */
function fold(value: string): string {
  return value.normalize('NFD').replace(/[̀-ͯ]/g, '').toLowerCase();
}

type Props = {
  visible: boolean;
  onClose: () => void;
  /** The ids of the tags on the entry; they show a checkmark. */
  selectedTagIds: readonly string[];
  onAdd: (tag: Tag) => void;
  onRemove: (tagId: string) => void;
  /** Offers to create a missing tag (default true); a filter turns it off. */
  allowCreate?: boolean;
};

/**
 * Puts tags on or off an entry: search, toggle, and create (get-or-create,
 * then added). The checkmarks follow `selectedTagIds`, so a toggle shows as
 * soon as the parent's optimistic update lands. The list is read each time
 * the sheet opens (its content mounts only while open).
 */
export function TagPicker(props: Props) {
  return (
    <Sheet
      testID="tag-picker"
      visible={props.visible}
      title={t('nav:tags')}
      right={{ label: t('mobile.done'), onPress: props.onClose, testID: 'tag-picker-done' }}
      onClose={props.onClose}
      tall
      ownScroll
    >
      <TagPickerContent {...props} />
    </Sheet>
  );
}

function TagPickerContent(props: Props) {
  const { tags, loading, error, createTag } = useTags();
  const [query, setQuery] = useState('');
  const [creating, setCreating] = useState(false);
  const showSpinner = useDelayed(loading && tags.length === 0);

  const trimmed = query.trim();
  const shown = useMemo(() => {
    const needle = fold(trimmed);
    return [...tags]
      .sort((a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }))
      .filter((tag) => fold(tag.name).includes(needle));
  }, [tags, trimmed]);
  // As on the desktop: only a case-blind exact name hides Create ("cafe" may
  // sit next to "café").
  const canCreate =
    props.allowCreate !== false &&
    trimmed !== '' &&
    !tags.some((tag) => tag.name.toLowerCase() === trimmed.toLowerCase());
  const selected = new Set(props.selectedTagIds);
  // A filter has nothing to create: its texts do not offer it.
  const creates = props.allowCreate !== false;

  function toggle(tag: Tag) {
    if (selected.has(tag.id)) props.onRemove(tag.id);
    else props.onAdd(tag);
  }

  async function create() {
    if (!canCreate || creating) return;
    setCreating(true);
    const tag = await createTag(trimmed);
    if (tag) {
      props.onAdd(tag);
      setQuery('');
    }
    setCreating(false);
  }

  return (
    <>
      <View style={styles.search}>
        <TextField
          testID="tag-search-input"
          symbol="magnifyingglass"
          value={query}
          onChangeText={setQuery}
          onSubmitEditing={() => void create()}
          placeholder={t(
            creates
              ? 'editor:tags_popover.search_placeholder'
              : 'settings:journals_section.form.auto_tags_search_aria',
          )}
          accessibilityLabel={t(
            creates
              ? 'editor:tags_popover.search_aria'
              : 'settings:journals_section.form.auto_tags_search_aria',
          )}
          autoCapitalize="none"
          autoCorrect={false}
          clearButtonMode="while-editing"
          returnKeyType="done"
        />
      </View>
      <FlatList
        data={shown}
        keyExtractor={(tag) => tag.id}
        contentContainerStyle={styles.list}
        keyboardShouldPersistTaps="handled"
        renderItem={({ item, index }) => (
          <CardSlice first={index === 0} last={index === shown.length - 1}>
            <ListRow
              testID={`tag-option-${index}`}
              symbol="tag"
              label={item.name}
              named
              clamped
              role="checkbox"
              checked={selected.has(item.id)}
              onPress={() => toggle(item)}
            />
          </CardSlice>
        )}
        ListHeaderComponent={
          canCreate ? (
            <CardSlice first last>
              <ListRow
                testID="tag-create-row"
                symbol="plus"
                label={t('editor:tags_popover.create', { name: trimmed })}
                clamped
                // No chevron: it acts here.
                checked={false}
                disabled={creating}
                onPress={() => void create()}
              />
            </CardSlice>
          ) : undefined
        }
        ListEmptyComponent={
          loading ? (
            <FadeIn visible={showSpinner} />
          ) : error ? (
            <View style={styles.error}>
              <ErrorText message={t('mobile.error')} />
            </View>
          ) : tags.length === 0 && trimmed === '' ? (
            <EmptyState
              symbol="tag"
              title={t(creates ? 'editor:tags_popover.empty' : 'nav:tags_view.empty_title')}
            />
          ) : undefined
        }
      />
    </>
  );
}

const styles = StyleSheet.create((theme, rt) => ({
  search: {
    paddingTop: theme.space(1),
    paddingBottom: theme.space(2),
    paddingHorizontal: theme.layout.gutter,
  },
  list: {
    paddingBottom: rt.insets.bottom,
  },
  error: {
    paddingTop: theme.space(2),
    paddingHorizontal: theme.layout.gutter,
  },
}));
