import { Stack } from 'expo-router';
import { SymbolView } from 'expo-symbols';
import { useRef, useState } from 'react';
import { Alert, FlatList, Platform, Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { TrashRow } from '@/modules/memlore-core';
import { ActionButton } from '@/src/components/ActionButton';
import {
  EntryRowTitle,
  EntryRowTop,
  LARGE_PREVIEW_LINES,
  useMarkScale,
} from '@/src/components/EntryRowTop';
import { ErrorText } from '@/src/components/ErrorText';
import { PasswordSheet } from '@/src/components/PasswordSheet';
import { Card } from '@/src/components/ui/Card';
import { EmptyState } from '@/src/components/ui/EmptyState';
import { FadeIn } from '@/src/components/ui/FadeIn';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useLargeText } from '@/src/hooks/useLargeText';
import { useLockSession } from '@/src/hooks/useLockSession';
import { trashDaysLeft, useTrash } from '@/src/hooks/useOrganize';
import { useReduceMotion } from '@/src/hooks/useReduceMotion';
import { useTheme } from '@/src/hooks/useTheme';
import { t } from '@/src/i18n';
import { closeGap } from '@/src/theme/motion';

/**
 * Recently deleted entries, most recently trashed first. Each row restores at
 * once or deletes for good after a confirmation; Empty trash deletes the rows
 * shown when the user tapped it, after a confirmation with their count.
 * A locked entry shows redacted (lock and days left) unless revealed; its
 * Delete forever asks for the reveal first (the engine refuses the purge
 * while covered), and Empty trash leaves it out.
 */
export default function TrashScreen() {
  // A reveal, re-lock or lock change reloads the list (the engine decides what it shows).
  const trash = useTrash();
  const session = useLockSession();
  const reduceMotion = useReduceMotion();
  // A restore or delete that was refused (the list has reloaded already).
  const [changeFailed, setChangeFailed] = useState(false);
  // A locked row while not revealed shows redacted (Covered). Under Hidden
  // (show existence off) the next read omits it; until then it is left out.
  // So is an invisible row once its vault closed.
  const listed = trash.rows.filter((row) => !row.isInvisible || session.vaultOpen);
  const shown = session.showExistence
    ? listed
    : listed.filter((row) => !row.isLocked || session.revealed);
  // The rows Empty trash deletes: the engine skips covered ones.
  const deletable = shown.filter((row) => !isCovered(row));
  const showSpinner = useDelayed(trash.loading && shown.length === 0);
  const nowSecs = Math.floor(Date.now() / 1000);

  // The reveal sheet is open; what runs once it closed after a successful reveal.
  const [revealOpen, setRevealOpen] = useState(false);
  const afterReveal = useRef<(() => void) | null>(null);
  const revealed = useRef(false);

  /** Locked and not revealed: shown redacted. */
  function isCovered(row: TrashRow) {
    return row.isLocked && !session.revealed;
  }

  /** Shows the reveal sheet at once; `then` runs after a successful reveal. */
  function askReveal(then: () => void) {
    afterReveal.current = then;
    revealed.current = false;
    setRevealOpen(true);
  }

  /**
   * The sheet closed: after a reveal, what it was for runs once the sheet has
   * slid away (iOS), else nothing. An Alert shown while the sheet is still
   * dismissing may never appear.
   */
  function closeReveal() {
    if (!revealed.current) afterReveal.current = null;
    revealed.current = false;
    setRevealOpen(false);
    if (Platform.OS !== 'ios') runAfterReveal();
  }

  function runAfterReveal() {
    const then = afterReveal.current;
    afterReveal.current = null;
    if (then) then();
  }

  /** Runs `action` at once, or after a reveal for a covered row. */
  function gated(row: TrashRow, action: () => void) {
    if (isCovered(row)) askReveal(action);
    else action();
  }

  async function run(change: Promise<boolean | number | null>) {
    setChangeFailed(false);
    const done = await change;
    if (done === false || done === null) setChangeFailed(true);
  }

  function confirmPurge(id: string) {
    Alert.alert(
      t('settings:data_section.trash.delete_forever_title'),
      t('settings:data_section.trash.delete_forever_body'),
      [
        { text: t('common:confirm_dialog.cancel'), style: 'cancel' },
        {
          text: t('settings:data_section.trash.delete_forever'),
          style: 'destructive',
          onPress: () => {
            closeGap(reduceMotion);
            void run(trash.purge(id));
          },
        },
      ],
    );
  }

  function confirmEmpty() {
    // The deletable rows on screen now: the count the user confirms is what
    // gets deleted (covered rows stay).
    const ids = deletable.map((row) => row.id);
    if (ids.length === 0) return;
    Alert.alert(
      t('settings:data_section.trash.empty_trash_title'),
      t('settings:data_section.trash.empty_trash_body', { count: ids.length }),
      [
        { text: t('common:confirm_dialog.cancel'), style: 'cancel' },
        {
          text: t('settings:data_section.trash.empty_trash'),
          style: 'destructive',
          onPress: () => void run(trash.emptyTrash(ids)),
        },
      ],
    );
  }

  return (
    <View style={styles.screen}>
      <Stack.Screen options={{ title: t('settings:data_section.tabs.trash') }} />
      {trash.error || changeFailed ? (
        <View style={styles.error}>
          <ErrorText message={t('mobile.error')} />
        </View>
      ) : null}
      <FlatList
        data={shown}
        keyExtractor={(row) => row.id}
        contentContainerStyle={[styles.list, shown.length === 0 && styles.listEmpty]}
        ListHeaderComponent={
          deletable.length > 0 ? (
            <View style={styles.head}>
              <Text style={styles.hint}>{t('settings:data_section.trash.hint')}</Text>
              <ActionButton
                testID="empty-trash-button"
                variant="caution"
                onPage
                symbol="trash"
                label={t('settings:data_section.trash.empty_trash')}
                onPress={confirmEmpty}
              />
            </View>
          ) : undefined
        }
        renderItem={({ item, index }) => (
          <Card style={styles.card}>
            <TrashListRow
              row={item}
              index={index}
              // Under Hidden the next read omits it; until then it shows redacted.
              covered={isCovered(item)}
              daysLeft={trashDaysLeft(item.trashedAt, nowSecs)}
              onRestore={() => {
                closeGap(reduceMotion);
                void run(trash.restore(item.id));
              }}
              onPurge={() => gated(item, () => confirmPurge(item.id))}
            />
          </Card>
        )}
        ListEmptyComponent={
          trash.loading ? (
            <FadeIn visible={showSpinner} />
          ) : trash.error ? undefined : (
            <EmptyState
              testID="trash-empty"
              symbol="trash"
              title={t('mobile.trash_empty_title')}
              hint={t('settings:data_section.trash.hint')}
            />
          )
        }
      />
      {/* Outside the list: a list ancestor would take the sheet's first tap. */}
      <PasswordSheet
        visible={revealOpen}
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
    </View>
  );
}

/**
 * One trashed entry. Its buttons share one testID across rows
 * (`restore-button`, `delete-forever-button`): Maestro picks a row with `index`
 * or `childOf: { id: trash-row-<index> }`.
 */
function TrashListRow(props: {
  row: TrashRow;
  index: number;
  /** Locked and not revealed: the title is not shown. */
  covered: boolean;
  daysLeft: number;
  onRestore: () => void;
  onPurge: () => void;
}) {
  const { theme } = useTheme();
  const large = useLargeText();
  const scale = useMarkScale();
  const { row } = props;
  const daysLeft = t('settings:data_section.trash.days_left', { count: props.daysLeft });
  // What the row and its buttons are called aloud: a covered row never by its title.
  const title = props.covered
    ? t('editor:entry_card.locked_entry')
    : row.title?.trim() || t('nav:media_gallery.untitled');
  // The preview has a line per block, which is read as one run of words.
  const previewSpoken = row.previewText?.split('\n').filter(Boolean).join(', ');
  return (
    <View testID={`trash-row-${props.index}`} style={styles.row}>
      {props.covered ? (
        <View accessible accessibilityLabel={`${title}, ${daysLeft}`}>
          <View style={[styles.lockedTop, large && styles.lockedTopLarge]}>
            <SymbolView
              accessibilityElementsHidden
              name="lock.fill"
              tintColor={theme.colors.fgMuted}
              size={14 * scale}
            />
            <Text style={styles.lockedTitle} numberOfLines={large ? undefined : 1}>
              {title}
            </Text>
          </View>
          <Text style={styles.daysLeft}>{daysLeft}</Text>
        </View>
      ) : (
        // One element, with a pause between its lines. The buttons stay their own.
        <View
          accessible
          accessibilityLabel={[daysLeft, title, previewSpoken].filter(Boolean).join(', ')}
          style={styles.rowText}
        >
          <EntryRowTop when={daysLeft} />
          <EntryRowTitle title={title} />
          {row.previewText ? (
            <Text style={styles.preview} numberOfLines={large ? LARGE_PREVIEW_LINES : 2}>
              {row.previewText}
            </Text>
          ) : null}
        </View>
      )}
      <View style={styles.buttons}>
        <ActionButton
          testID="restore-button"
          label={t('settings:data_section.trash.restore')}
          accessibilityLabel={t('mobile.trash.restore_entry', { title })}
          symbol="arrow.uturn.backward"
          variant="secondary"
          size="sm"
          onPress={props.onRestore}
        />
        <ActionButton
          testID="delete-forever-button"
          label={t('settings:data_section.trash.delete_forever')}
          accessibilityLabel={t('mobile.trash.delete_entry', { title })}
          symbol="trash"
          variant="danger"
          size="sm"
          onPress={props.onPurge}
        />
      </View>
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
    paddingBottom: rt.insets.bottom + theme.space(7),
  },
  // An empty state sits in the middle of the free space.
  listEmpty: {
    flexGrow: 1,
    justifyContent: 'center',
  },
  head: {
    gap: theme.space(3),
    paddingTop: theme.space(2),
    paddingBottom: theme.space(2),
    paddingHorizontal: theme.layout.gutter,
  },
  hint: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
  // A card of its own, as in the Entries list ((tabs)/index.tsx), with its two actions under it.
  card: {
    marginTop: theme.layout.gap,
    marginHorizontal: theme.layout.gutter,
  },
  row: {
    gap: theme.space(3),
    paddingTop: theme.space(3.5),
    paddingBottom: theme.space(4),
    paddingHorizontal: theme.layout.card,
  },
  rowText: {
    gap: theme.space(0.5),
  },
  preview: {
    ...theme.type.preview,
    color: theme.colors.fgSecondary,
  },
  lockedTop: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(2),
  },
  lockedTopLarge: {
    flexDirection: 'column',
    alignItems: 'flex-start',
    gap: theme.space(1),
  },
  // The UI face: it is the app's label, not an entry's title.
  lockedTitle: {
    flexShrink: 1,
    ...theme.type.body,
    top: theme.textDrop.md,
    color: theme.colors.fgMuted,
  },
  daysLeft: {
    ...theme.type.caption,
    color: theme.colors.fgMuted,
  },
  // They wrap where a language's labels are too long for one line.
  buttons: {
    flexDirection: 'row',
    flexWrap: 'wrap',
    gap: theme.space(2.5),
  },
}));
