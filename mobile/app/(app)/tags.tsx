import { Stack } from 'expo-router';
import { useEffect, useMemo, useState } from 'react';
import { Alert, FlatList, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { Tag } from '@/modules/memlore-core';
import { ErrorText } from '@/src/components/ErrorText';
import { NameSheet } from '@/src/components/NameSheet';
import { CardSlice } from '@/src/components/ui/CardSlice';
import { EmptyState } from '@/src/components/ui/EmptyState';
import { FadeIn } from '@/src/components/ui/FadeIn';
import { IconButton } from '@/src/components/ui/IconButton';
import { ListRow } from '@/src/components/ui/ListRow';
import { type Menu, MenuSheet } from '@/src/components/ui/MenuSheet';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useLockSession } from '@/src/hooks/useLockSession';
import { useTags } from '@/src/hooks/useOrganize';
import { t } from '@/src/i18n';

/**
 * Every tag, sorted by name. A tap opens its menu: rename it (a name another tag
 * holds is refused, no merge) or delete it after a confirmation, which takes
 * it off every entry, locked ones included (desktop parity).
 */
export default function TagsScreen() {
  const list = useTags();
  // A rename or delete that failed for another reason than its name.
  const [changeFailed, setChangeFailed] = useState(false);
  const [menu, setMenu] = useState<Menu | null>(null);
  // The tag being renamed; it stays while the sheet fades away.
  const [naming, setNaming] = useState<{ tag: Tag | null; open: boolean }>({
    tag: null,
    open: false,
  });
  const { generation } = useLockSession();
  // A re-lock may hide the tag these name.
  useEffect(() => {
    setMenu(null);
    setNaming((current) => ({ ...current, open: false }));
  }, [generation]);
  const showSpinner = useDelayed(list.loading && list.tags.length === 0);
  // Sorted here: a rename replaces the tag in place.
  const tags = useMemo(
    () => [...list.tags].sort((a, b) => a.name.localeCompare(b.name)),
    [list.tags],
  );

  /** Null once stored (or locked: the unlock screen covers it), else why not. */
  async function saveName(name: string): Promise<string | null> {
    if (!naming.tag) return null;
    setChangeFailed(false);
    const result = await list.renameTag(naming.tag.id, name);
    if (typeof result !== 'string' || result === 'ERR_LOCKED') return null;
    if (result === 'ERR_NAME_TAKEN') return t('nav:tag_editor.errors.name_taken');
    if (result === 'ERR_FORMAT') return t('nav:tag_editor.name_required');
    return t('mobile.error');
  }

  async function remove(tag: Tag) {
    setChangeFailed(false);
    const code = await list.deleteTag(tag.id);
    // A lock shows the unlock screen instead.
    if (code !== null && code !== 'ERR_LOCKED') setChangeFailed(true);
  }

  function rename(tag: Tag) {
    setNaming({ tag, open: true });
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
    setMenu({
      title: tag.name,
      items: [
        { symbol: 'pencil', label: t('mobile.journal.rename'), onPress: () => rename(tag) },
        {
          symbol: 'trash',
          hue: 'danger',
          label: t('nav:tag_editor.delete'),
          onPress: () => confirmDelete(tag),
        },
      ],
    });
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
              named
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
              trailing={
                <IconButton
                  symbol="ellipsis"
                  size={40}
                  accessibilityLabel={t('editor:pills.more_aria')}
                  onPress={() => openMenu(item)}
                />
              }
              onPress={() => openMenu(item)}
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
      <MenuSheet testID="tag-menu" menu={menu} onClose={() => setMenu(null)} />
      <NameSheet
        visible={naming.open}
        title={t('nav:tag_editor.edit_title')}
        symbol="tag.fill"
        initialName={naming.tag?.name ?? ''}
        placeholder={t('nav:tag_editor.name_placeholder')}
        accessibilityLabel={t('nav:tag_editor.name_label')}
        requiredMessage={t('nav:tag_editor.name_required')}
        submitLabel={t('nav:tag_editor.save')}
        onSubmit={saveName}
        onClose={() => setNaming((current) => ({ ...current, open: false }))}
        onDismissed={() =>
          setNaming((current) => (current.open ? current : { ...current, tag: null }))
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
    paddingHorizontal: theme.layout.gutter,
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
