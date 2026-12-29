import { Stack } from 'expo-router';
import { useMemo, useState } from 'react';
import { ActionSheetIOS, Alert, FlatList, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { MemloreErrorCode, Tag } from '@/modules/memlore-core';
import { ErrorText } from '@/src/components/ErrorText';
import { CardSlice } from '@/src/components/ui/CardSlice';
import { EmptyState } from '@/src/components/ui/EmptyState';
import { FadeIn } from '@/src/components/ui/FadeIn';
import { ListRow } from '@/src/components/ui/ListRow';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useTags } from '@/src/hooks/useOrganize';
import { t } from '@/src/i18n';

/**
 * Every tag, sorted by name. A long press renames it (a name another tag
 * holds is refused, no merge) or deletes it after a confirmation, which takes
 * it off every entry, locked ones included (desktop parity).
 */
export default function TagsScreen() {
  const list = useTags();
  // A rename or delete that failed for another reason than its name.
  const [changeFailed, setChangeFailed] = useState(false);
  const showSpinner = useDelayed(list.loading && list.tags.length === 0);
  // Sorted here: a rename replaces the tag in place.
  const tags = useMemo(
    () => [...list.tags].sort((a, b) => a.name.localeCompare(b.name)),
    [list.tags],
  );

  function showRefusal(code: MemloreErrorCode) {
    if (code === 'ERR_NAME_TAKEN') Alert.alert(t('nav:tag_editor.errors.name_taken'));
    else if (code === 'ERR_FORMAT') Alert.alert(t('nav:tag_editor.name_required'));
    // A lock shows the unlock screen instead.
    else if (code !== 'ERR_LOCKED') setChangeFailed(true);
  }

  async function saveName(tag: Tag, name: string) {
    setChangeFailed(false);
    const result = await list.renameTag(tag.id, name);
    if (typeof result === 'string') showRefusal(result);
  }

  async function remove(tag: Tag) {
    setChangeFailed(false);
    const code = await list.deleteTag(tag.id);
    if (code !== null) showRefusal(code);
  }

  function rename(tag: Tag) {
    Alert.prompt(
      t('nav:tag_editor.edit_title'),
      undefined,
      [
        { text: t('nav:tag_editor.cancel'), style: 'cancel' },
        {
          text: t('nav:tag_editor.save'),
          // Trimmed by the hook; an empty name is refused without a call.
          onPress: (name?: string) => void saveName(tag, name ?? ''),
        },
      ],
      'plain-text',
      tag.name,
    );
  }

  function confirmDelete(tag: Tag) {
    // Desktop renders the <b> through <Trans>; an alert shows plain text.
    // Stripped before the name goes in, so a name with "<b>" stays whole.
    const body = t('nav:tag_editor.delete_body')
      .replace(/<\/?b>/g, '')
      .replace('{{name}}', () => tag.name);
    Alert.alert(t('nav:tag_editor.delete_title'), body, [
      { text: t('nav:tag_editor.cancel'), style: 'cancel' },
      {
        text: t('nav:tag_editor.delete'),
        style: 'destructive',
        onPress: () => void remove(tag),
      },
    ]);
  }

  function openMenu(tag: Tag) {
    ActionSheetIOS.showActionSheetWithOptions(
      {
        title: tag.name,
        options: [
          t('mobile.journal.rename'),
          t('nav:tag_editor.delete'),
          t('nav:tag_editor.cancel'),
        ],
        destructiveButtonIndex: 1,
        cancelButtonIndex: 2,
      },
      (index) => {
        if (index === 0) rename(tag);
        else if (index === 1) confirmDelete(tag);
      },
    );
  }

  return (
    <View style={styles.screen}>
      <Stack.Screen options={{ title: t('nav:tags') }} />
      {list.error || changeFailed ? (
        <View style={styles.error}>
          <ErrorText message={t('mobile.error')} />
        </View>
      ) : null}
      <FlatList
        data={tags}
        keyExtractor={(tag) => tag.id}
        contentContainerStyle={[styles.list, tags.length === 0 && styles.listEmpty]}
        renderItem={({ item, index }) => (
          <CardSlice first={index === 0} last={index === tags.length - 1}>
            <ListRow
              testID={`tag-row-${index}`}
              symbol="tag"
              label={item.name}
              clamped
              first={index === 0}
              accessibilityActions={[
                { name: 'rename', label: t('mobile.journal.rename') },
                { name: 'delete', label: t('nav:tag_editor.delete') },
              ]}
              onAccessibilityAction={(event) => {
                if (event.nativeEvent.actionName === 'rename') rename(item);
                else if (event.nativeEvent.actionName === 'delete') confirmDelete(item);
              }}
              onLongPress={() => openMenu(item)}
            />
          </CardSlice>
        )}
        ListEmptyComponent={
          list.loading ? (
            <FadeIn visible={showSpinner} />
          ) : list.error ? undefined : (
            <EmptyState testID="tags-empty" symbol="tag" title={t('nav:tags_view.empty_title')} />
          )
        }
      />
    </View>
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
}));
