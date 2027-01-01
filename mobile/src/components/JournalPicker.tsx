import { type SFSymbol, SymbolView } from 'expo-symbols';
import { useEffect, useRef, useState } from 'react';
import { Platform, ScrollView, type ScrollViewInstance, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { ErrorText } from '@/src/components/ErrorText';
import { PasswordSheet } from '@/src/components/PasswordSheet';
import { Card } from '@/src/components/ui/Card';
import { ListRow } from '@/src/components/ui/ListRow';
import { Sheet } from '@/src/components/ui/Sheet';
import { useLockSession } from '@/src/hooks/useLockSession';
import { useJournals } from '@/src/hooks/useOrganize';
import { useTheme } from '@/src/hooks/useTheme';
import { t } from '@/src/i18n';
import { journalColors } from '@/src/lib/journalColors';

type Props = {
  visible: boolean;
  title: string;
  /** The checked journal; null checks the "All journals" row. */
  selectedId: string | null;
  /** Adds an "All journals" row first, which selects null. */
  includeAll?: boolean;
  /** A row was tapped; the picker stays open until the caller hides it. */
  onSelect: (journalId: string | null) => void;
  /** Done, or a tap beside the sheet. */
  onClose: () => void;
};

/**
 * A sheet listing the journals with a check mark on the selected one: the
 * Entries filter, the search filter and the entry's move use it. The list
 * reloads each time the sheet opens. A locked journal shows a lock; choosing
 * it while not revealed (Covered) asks for the second-lock password first and
 * selects it only after a successful reveal.
 */
export function JournalPicker(props: Props) {
  const { journals, error, refresh } = useJournals();
  const session = useLockSession();
  const { theme } = useTheme();
  // The covered journal whose reveal sheet is open; the one selected once revealed.
  const [revealFor, setRevealFor] = useState<string | null>(null);
  const selectAfterReveal = useRef<string | null>(null);

  useEffect(() => {
    if (props.visible) void refresh();
  }, [props.visible, refresh]);

  // A reveal left open when the picker hides is not shown again on the next open.
  useEffect(() => {
    if (props.visible) return;
    selectAfterReveal.current = null;
    setRevealFor(null);
  }, [props.visible]);

  // Under Hidden (show existence off) the next read omits a locked journal;
  // until then it is left out. So is an invisible one once its vault closed.
  const listed = journals.filter((journal) => !journal.isInvisible || session.vaultOpen);
  const shown = session.showExistence
    ? listed
    : listed.filter((journal) => !journal.isLocked || session.revealed);

  /**
   * The sheet closes: after a successful reveal, the journal is selected once
   * it has slid away (iOS). Selecting may hide this picker, and hiding it while
   * the sheet inside it is still dismissing leaves a stuck blank sheet.
   */
  function closeReveal() {
    setRevealFor(null);
    if (Platform.OS !== 'ios') selectRevealed();
  }

  function selectRevealed() {
    const id = selectAfterReveal.current;
    selectAfterReveal.current = null;
    if (id !== null) props.onSelect(id);
  }

  const colors = journalColors(shown, theme.colors);
  const options: Option[] = shown.map((journal, index) => ({
    id: journal.id,
    testID: `journal-option-${index}`,
    label: journal.name,
    symbol: 'book.closed.fill',
    color: colors.get(journal.id),
    locked: journal.isLocked,
    checked: props.selectedId === journal.id,
    // The reveal sheet shows at once (no data needed).
    onPress: () =>
      journal.isLocked && !session.revealed ? setRevealFor(journal.id) : props.onSelect(journal.id),
  }));
  if (props.includeAll) {
    options.unshift({
      id: 'all',
      testID: 'journal-option-all',
      label: t('nav:entry_list.filter.journal.all'),
      symbol: 'books.vertical.fill',
      locked: false,
      checked: props.selectedId === null,
      onPress: () => props.onSelect(null),
    });
  }

  return (
    <Sheet
      testID="journal-picker"
      visible={props.visible}
      title={props.title}
      right={{ label: t('mobile.done'), onPress: props.onClose }}
      onClose={props.onClose}
      ownScroll
    >
      {error ? (
        <View style={styles.error}>
          <ErrorText message={t('mobile.error')} />
        </View>
      ) : null}
      <Options options={options} />
      {/* Outside the list: a list ancestor would take the sheet's first tap. */}
      <PasswordSheet
        visible={revealFor !== null}
        title={t('nav:sidebar.unlock_second_lock')}
        description={t('nav:sidebar.unlock_second_lock_description')}
        placeholder={t('editor:second_lock_prompt.password_placeholder')}
        submitLabel={t('editor:second_lock_prompt.unlock')}
        onSubmit={async (password) => {
          if (!(await session.reveal(password))) return false;
          selectAfterReveal.current = revealFor;
          return true;
        }}
        onClose={closeReveal}
        onDismissed={selectRevealed}
      />
    </Sheet>
  );
}

type Option = {
  id: string;
  testID: string;
  label: string;
  symbol: SFSymbol;
  /** The journal's own. */
  color?: string;
  /** Second-locked: a lock shows after the name. */
  locked: boolean;
  checked: boolean;
  onPress: () => void;
};

/** The options, scrolled to the checked one. Mounted anew each time the picker opens. */
function Options(props: { options: Option[] }) {
  const { theme, rt } = useTheme();
  const scroll = useRef<ScrollViewInstance>(null);
  const height = useRef(0);
  const checkedBottom = useRef(0);
  const dragged = useRef(false);

  // Again on each layout (the list may load after the sheet opened), until the user scrolls.
  function showChecked() {
    if (dragged.current || height.current === 0) return;
    const hidden = checkedBottom.current + rt.insets.bottom + theme.space(4) - height.current;
    scroll.current?.scrollTo({ y: Math.max(0, hidden), animated: false });
  }

  return (
    <ScrollView
      ref={scroll}
      style={styles.list}
      contentContainerStyle={styles.content}
      keyboardShouldPersistTaps="handled"
      onLayout={(event) => {
        height.current = event.nativeEvent.layout.height;
        showChecked();
      }}
      onScrollBeginDrag={() => {
        dragged.current = true;
      }}
    >
      <Card>
        {props.options.map((option) => (
          <View
            key={option.id}
            onLayout={(event) => {
              if (!option.checked) return;
              const { y, height: rowHeight } = event.nativeEvent.layout;
              checkedBottom.current = y + rowHeight;
              showChecked();
            }}
          >
            <ListRow
              testID={option.testID}
              symbol={option.symbol}
              color={option.color}
              label={option.label}
              named
              clamped
              checked={option.checked}
              accessibilityValue={
                option.locked ? { text: t('nav:media_gallery.badge.locked') } : undefined
              }
              trailing={
                option.locked ? (
                  // Hidden: the row's value says "Locked".
                  <SymbolView
                    accessibilityElementsHidden
                    name="lock.fill"
                    tintColor={theme.colors.fgMuted}
                    size={14}
                  />
                ) : undefined
              }
              onPress={option.onPress}
            />
          </View>
        ))}
      </Card>
    </ScrollView>
  );
}

const styles = StyleSheet.create((theme, rt) => ({
  error: {
    paddingBottom: theme.space(3),
    paddingHorizontal: theme.layout.gutter,
  },
  // As high as its rows, up to the sheet's room.
  list: {
    flexGrow: 0,
  },
  content: {
    // Room for the card's shadow.
    paddingTop: theme.space(3),
    paddingBottom: rt.insets.bottom + theme.space(4),
    paddingHorizontal: theme.layout.gutter,
  },
}));
