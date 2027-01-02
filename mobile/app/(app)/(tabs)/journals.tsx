import { useRouter } from 'expo-router';
import { SymbolView } from 'expo-symbols';
import { useEffect, useRef, useState } from 'react';
import { Alert, Platform, RefreshControl, ScrollView, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { Journal, MemloreErrorCode } from '@/modules/memlore-core';
import { ErrorText } from '@/src/components/ErrorText';
import { NameSheet } from '@/src/components/NameSheet';
import { PasswordSheet } from '@/src/components/PasswordSheet';
import { Card } from '@/src/components/ui/Card';
import { EmptyState } from '@/src/components/ui/EmptyState';
import { FadeIn } from '@/src/components/ui/FadeIn';
import { IconButton } from '@/src/components/ui/IconButton';
import { ListRow } from '@/src/components/ui/ListRow';
import { type Menu, MenuSheet } from '@/src/components/ui/MenuSheet';
import { ScreenHeader } from '@/src/components/ui/ScreenHeader';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useLockSession } from '@/src/hooks/useLockSession';
import { useJournals } from '@/src/hooks/useOrganize';
import { useSync, useSyncRefresh } from '@/src/hooks/useSync';
import { useTheme } from '@/src/hooks/useTheme';
import { errorCode } from '@/src/hooks/useVault';
import { t } from '@/src/i18n';
import { journalColors } from '@/src/lib/journalColors';

/** Entry counts by journal id. */
type Counts = Record<string, number>;
const NO_COUNTS: Counts = {};

/**
 * The listed journals. A tap shows the Entries tab filtered by that journal;
 * a long press renames it (and changes its colour) or deletes it, and locks or
 * unlocks it while a second-lock password is set; the header button creates one.
 *
 * Second lock: a locked journal shows its name with a lock (Covered or
 * revealed; under Hidden the engine omits it). While not revealed, a tap or
 * any menu action on it asks for the reveal first and runs after a
 * successful one; a call refused with ERR_SECOND_LOCK_REQUIRED does the same
 * and is tried once more.
 *
 * Invisible vault: a long press also adds the journal to the open vault or
 * removes it, with its entries, after a confirmation that says so (and that a
 * locked journal loses its second lock). Adding with no vault open asks for a
 * vault password first. Any refusal is the generic "Unable to update".
 */
export default function JournalsScreen() {
  const router = useRouter();
  const { theme } = useTheme();
  const list = useJournals();
  const session = useLockSession();
  const sync = useSync();
  const pull = useSyncRefresh();
  // The reveal sheet is open; what runs once it closed after a successful reveal.
  const [revealOpen, setRevealOpen] = useState(false);
  const afterReveal = useRef<(() => void) | null>(null);
  const revealed = useRef(false);
  // The vault password sheet is open; `afterReveal` runs once a vault opened.
  const [vaultSheet, setVaultSheet] = useState(false);
  const [menu, setMenu] = useState<Menu | null>(null);
  // What the name sheet is for; its text stays while the sheet fades away.
  // `color` is the one tapped in it, null until then.
  const [naming, setNaming] = useState<{
    journal: Journal | null;
    color: string | null;
    open: boolean;
  }>({ journal: null, color: null, open: false });
  // Under Hidden (show existence off) the next read omits a locked journal;
  // until then it is left out. So is an invisible one once its vault closed.
  const listed = list.journals.filter((journal) => !journal.isInvisible || session.vaultOpen);
  const shown = session.showExistence
    ? listed
    : listed.filter((journal) => !journal.isLocked || session.revealed);
  // The first sync after onboarding may still bring the journals.
  const showSpinner = useDelayed((list.loading || sync.awaitingFirstSync) && shown.length === 0);
  const [counts, setCounts] = useState<Counts>(NO_COUNTS);
  const { journals, visibleEntryCount } = list;
  const { revealed: lockRevealed } = session;

  // A re-lock may hide the journal these name.
  useEffect(() => {
    setMenu(null);
    setNaming((current) => (current.journal ? { ...current, open: false } : current));
  }, [session.generation]);

  // Read once the list is on screen, again with each list read: what the
  // Entries tab lists, so hidden entries never show in a count. The old counts
  // stay up meanwhile; a lock or vault change empties the list, and the counts
  // with it.
  useEffect(() => {
    if (journals.length === 0) {
      setCounts(NO_COUNTS);
      return;
    }
    let active = true;
    const counted = journals.filter((journal) => isCounted(journal, lockRevealed));
    void Promise.all(
      counted.map(async (journal) => [journal.id, await visibleEntryCount(journal.id)] as const),
    ).then((read) => {
      if (!active) return;
      const next: Counts = {};
      // Null when it could not be read: that row shows no count.
      for (const [id, count] of read) if (count !== null) next[id] = count;
      setCounts(next);
    });
    return () => {
      active = false;
    };
  }, [journals, visibleEntryCount, lockRevealed]);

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

  /** Shows the vault password sheet at once; `then` runs after a vault opened. */
  function askVault(then: () => void) {
    afterReveal.current = then;
    revealed.current = false;
    setVaultSheet(true);
  }

  /** Like `closeReveal`, for the vault sheet. */
  function closeVaultSheet() {
    if (!revealed.current) afterReveal.current = null;
    revealed.current = false;
    setVaultSheet(false);
    if (Platform.OS !== 'ios') runAfterReveal();
  }

  /** Runs `action` at once, or after a reveal for a locked journal not revealed. */
  function gated(journal: Journal, action: () => void) {
    if (journal.isLocked && !session.revealed) askReveal(action);
    else action();
  }

  function openJournal(journal: Journal) {
    gated(journal, () => router.navigate({ pathname: '/', params: { journal: journal.id } }));
  }

  /**
   * Locks or unlocks the journal. A refusal for want of the reveal shows the
   * sheet and tries once more after a reveal.
   */
  async function changeLock(journal: Journal, lock: boolean, retried = false) {
    try {
      await list.setLocked(journal.id, lock);
    } catch (e) {
      const code = errorCode(e);
      // The lock screen shows, or the journal is gone (the list reloaded).
      if (code === 'ERR_LOCKED' || code === 'ERR_NOT_FOUND') return;
      if (code === 'ERR_SECOND_LOCK_REQUIRED' && !retried) {
        askReveal(() => void changeLock(journal, lock, true));
        return;
      }
      Alert.alert(t('mobile.journal_lock.failed'));
    }
  }

  /** Adding needs an open vault: the vault sheet first, then the move continues. */
  function startInvisible(journal: Journal, invisible: boolean) {
    if (invisible && !session.vaultOpen) askVault(() => confirmInvisible(journal, true));
    else confirmInvisible(journal, invisible);
  }

  /** The move takes every entry of the journal with it: the confirmation says so. */
  function confirmInvisible(journal: Journal, invisible: boolean) {
    const label = invisibleLabel(invisible);
    let body = invisible
      ? t('mobile.invisible.journal_move_in')
      : t('mobile.invisible.journal_move_out');
    if (invisible && journal.isLocked) body += `\n\n${t('mobile.invisible.journal_lock_removed')}`;
    Alert.alert(journal.name, body, [
      { text: t('settings:journals_section.form.cancel'), style: 'cancel' },
      { text: label, onPress: () => void changeInvisible(journal, invisible) },
    ]);
  }

  async function changeInvisible(journal: Journal, invisible: boolean) {
    try {
      await list.setInvisible(journal.id, invisible);
    } catch (e) {
      const code = errorCode(e);
      // The lock screen shows.
      if (code === 'ERR_LOCKED') return;
      // Also for a journal that is gone (the list reloaded): every refusal has the same words.
      Alert.alert(t('editor:entry_context.invisible_mark_error'));
    }
  }

  function rename(journal: Journal) {
    setNaming({ journal, color: null, open: true });
  }

  /**
   * Creates the journal or renames it, then sets its colour, only what changed;
   * null once stored, else why not.
   */
  async function saveName(name: string): Promise<string | null> {
    const { color } = naming;
    let journal = naming.journal;
    if (!journal) journal = await list.createJournal(name);
    else if (name !== journal.name) journal = await list.renameJournal(journal.id, name);
    if (!journal) return t('settings:journals_section.save_failed');
    if (color === null || color.toLowerCase() === journal.color?.toLowerCase()) return null;
    if (await list.setJournalColor(journal.id, color)) return null;
    // The name is stored: the sheet goes on with that journal, or a second try would create
    // another one.
    const named = journal;
    setNaming((current) => (current === naming ? { ...current, journal: named } : current));
    return t('settings:journals_section.save_failed');
  }

  /**
   * Asks first, with desktop's copy and the row's count, then deletes the
   * journal and every entry in it. That hidden and trashed entries go too is
   * always said: said only when there are some, it would give them away.
   */
  async function confirmDelete(journal: Journal, retried = false) {
    const count = await list.entryCount(journal.id);
    if (typeof count !== 'number') {
      if (count === 'ERR_SECOND_LOCK_REQUIRED' && !retried) {
        askReveal(() => void confirmDelete(journal, true));
      } else {
        showFailure(count);
      }
      return;
    }
    let body = `${journal.name} ${t('settings:journals_section.delete_removed')}`;
    if (count > 0) {
      const noun = t('settings:journals_section.entry', { count });
      body += ` ${t('settings:journals_section.delete_with_entries', { count, noun })}`;
    }
    body += ` ${t('mobile.journal.delete_hidden_too')}`;
    body += `\n\n${t('settings:journals_section.delete_sync_warning')}`;
    Alert.alert(t('settings:journals_section.delete_title'), body, [
      { text: t('settings:journals_section.form.cancel'), style: 'cancel' },
      {
        text: t('settings:journals_section.delete'),
        style: 'destructive',
        onPress: () => void remove(journal.id),
      },
    ]);
  }

  /** Already confirmed: a refusal for want of the reveal deletes after one. */
  async function remove(id: string, retried = false) {
    const code = await list.deleteJournal(id);
    if (code === 'ERR_SECOND_LOCK_REQUIRED' && !retried) {
      askReveal(() => void remove(id, true));
    } else if (code !== null) {
      showFailure(code);
    }
  }

  function showFailure(code: MemloreErrorCode) {
    // A lock shows the unlock screen instead.
    if (code === 'ERR_LOCKED') return;
    Alert.alert(
      code === 'ERR_LAST_JOURNAL'
        ? t('settings:journals_section.errors.last_journal')
        : t('settings:journals_section.delete_failed'),
    );
  }

  /** Lock journal / Unlock journal, only while a second-lock password is set. */
  function lockLabel(journal: Journal): string | null {
    if (!session.enabled) return null;
    return journal.isLocked ? t('mobile.journal_lock.unlock') : t('mobile.journal_lock.lock');
  }

  /**
   * Rename, Delete (then its confirmation), Lock journal / Unlock journal
   * (when `lockLabel`), Add to invisible vault / Remove from invisible. On a
   * locked journal not revealed, each asks for the reveal first.
   */
  function openMenu(journal: Journal) {
    const lock = lockLabel(journal);
    // Decided now, as the menu shows it: a refresh before the tap never flips it.
    const wantLock = !journal.isLocked;
    const wantInvisible = !journal.isInvisible;
    setMenu({
      title: journal.name,
      items: [
        {
          symbol: 'pencil',
          label: t('mobile.journal.rename'),
          onPress: () => gated(journal, () => rename(journal)),
        },
        ...(lock !== null
          ? [
              {
                symbol: wantLock ? ('lock.shield' as const) : ('lock.open' as const),
                label: lock,
                onPress: () => gated(journal, () => void changeLock(journal, wantLock)),
              },
            ]
          : []),
        {
          symbol: wantInvisible ? 'eye.slash' : 'eye',
          label: invisibleLabel(wantInvisible),
          onPress: () => gated(journal, () => startInvisible(journal, wantInvisible)),
        },
        {
          symbol: 'trash',
          hue: 'danger',
          label: t('settings:journals_section.delete'),
          onPress: () => gated(journal, () => void confirmDelete(journal)),
        },
      ],
    });
  }

  const colors = journalColors(shown, theme.colors);

  return (
    <View style={styles.screen}>
      <ScreenHeader
        title={t('mobile.tab_journals')}
        right={
          <IconButton
            testID="new-journal-button"
            symbol="plus"
            accessibilityLabel={t('settings:journals_section.form.title_new')}
            onPress={() => setNaming({ journal: null, color: null, open: true })}
          />
        }
      />
      <ScrollView
        contentContainerStyle={styles.content}
        refreshControl={
          <RefreshControl
            refreshing={pull.refreshing}
            onRefresh={pull.onRefresh}
            tintColor={theme.colors.fgMuted}
          />
        }
      >
        <ErrorText message={list.error ? t('mobile.error') : null} />
        <FadeIn visible={showSpinner} />
        {shown.length > 0 ? (
          <Card>
            {shown.map((item, index) => {
              const lock = lockLabel(item);
              const count = isCounted(item, session.revealed) ? counts[item.id] : undefined;
              return (
                <ListRow
                  key={item.id}
                  // Locked and not revealed (Covered): `journal-row-locked`, like
                  // `entry-row-locked`.
                  testID={
                    item.isLocked && !session.revealed
                      ? 'journal-row-locked'
                      : `journal-row-${index}`
                  }
                  symbol="book.closed.fill"
                  color={colors.get(item.id)}
                  label={item.name}
                  named
                  // Its line is kept from the first frame, so no row grows when the counts arrive.
                  hint={count !== undefined ? t('nav:entry_list.entry_count', { count }) : '\u00a0'}
                  clamped
                  accessibilityValue={
                    item.isLocked ? { text: t('nav:media_gallery.badge.locked') } : undefined
                  }
                  accessibilityActions={[
                    { name: 'rename', label: t('mobile.journal.rename') },
                    { name: 'delete', label: t('settings:journals_section.delete') },
                    ...(lock !== null ? [{ name: 'lock', label: lock }] : []),
                    { name: 'invisible', label: invisibleLabel(!item.isInvisible) },
                  ]}
                  onAccessibilityAction={(event) => {
                    const action = event.nativeEvent.actionName;
                    if (action === 'rename') gated(item, () => rename(item));
                    else if (action === 'delete') gated(item, () => void confirmDelete(item));
                    else if (action === 'lock') {
                      const wantLock = !item.isLocked;
                      gated(item, () => void changeLock(item, wantLock));
                    } else if (action === 'invisible') {
                      const wantInvisible = !item.isInvisible;
                      gated(item, () => startInvisible(item, wantInvisible));
                    }
                  }}
                  trailing={
                    <>
                      {item.isLocked ? (
                        // Hidden, and the chevron too: the row's value says "Locked".
                        <SymbolView
                          accessibilityElementsHidden
                          name="lock.fill"
                          tintColor={theme.colors.fgMuted}
                          size={14}
                        />
                      ) : null}
                      <SymbolView
                        accessibilityElementsHidden
                        name="chevron.right"
                        tintColor={theme.colors.fgMuted}
                        size={14}
                      />
                    </>
                  }
                  onPress={() => openJournal(item)}
                  onLongPress={() => openMenu(item)}
                />
              );
            })}
          </Card>
        ) : list.loading || sync.awaitingFirstSync || list.error ? null : (
          <EmptyState symbol="book.closed" title={t('settings:journals_section.empty')} />
        )}
      </ScrollView>
      <MenuSheet testID="journal-menu" menu={menu} onClose={() => setMenu(null)} />
      <NameSheet
        visible={naming.open}
        title={
          naming.journal
            ? t('mobile.journal.rename_title')
            : t('settings:journals_section.form.title_new')
        }
        symbol="book.closed.fill"
        color={naming.color ?? (naming.journal ? colors.get(naming.journal.id) : undefined)}
        initialName={naming.journal?.name ?? ''}
        placeholder={t('settings:journals_section.form.name_placeholder')}
        accessibilityLabel={t('settings:journals_section.form.name_label')}
        requiredMessage={t('settings:journals_section.form.name_required')}
        colorChoice={{
          selected: naming.color ?? naming.journal?.color ?? null,
          onSelect: (color) => setNaming((current) => ({ ...current, color })),
        }}
        submitLabel={
          naming.journal
            ? t('settings:journals_section.form.save')
            : t('settings:journals_section.form.create')
        }
        onSubmit={saveName}
        onClose={() => setNaming((current) => ({ ...current, open: false }))}
        onDismissed={() =>
          setNaming((current) =>
            current.open ? current : { ...current, journal: null, color: null },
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
      {/* Opens the vault the password opens, or silently an empty new one. */}
      <PasswordSheet
        visible={vaultSheet}
        title={t('settings:security.invisible_lock.open_title')}
        description={t('settings:security.invisible_lock.open_description')}
        placeholder={t('settings:security.invisible_lock.open_placeholder')}
        submitLabel={t('settings:security.invisible_lock.open_button')}
        failedMessage={t('editor:entry_context.invisible_mark_error')}
        onSubmit={async (password) => {
          await session.openVault(password);
          revealed.current = true;
        }}
        onClose={closeVaultSheet}
        onDismissed={runAfterReveal}
      />
    </View>
  );
}

/** Add to invisible vault (`invisible`) or Remove from invisible. */
function invisibleLabel(invisible: boolean): string {
  return invisible
    ? t('editor:entry_context.add_to_invisible_vault')
    : t('editor:entry_context.remove_invisible');
}

/** Whether the journal's row can show a count: a covered one refuses it. */
function isCounted(journal: Journal, revealed: boolean): boolean {
  return !journal.isLocked || revealed;
}

const styles = StyleSheet.create((theme, rt) => ({
  screen: {
    flex: 1,
  },
  content: {
    gap: theme.space(3),
    paddingTop: theme.space(3),
    paddingBottom: theme.tabBarRoom(rt.insets.bottom),
    paddingHorizontal: theme.layout.gutter,
  },
}));
