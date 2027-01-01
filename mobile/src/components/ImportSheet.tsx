import type { SFSymbol } from 'expo-symbols';
import { type ReactNode, useEffect, useRef, useState } from 'react';
import { Text, View } from 'react-native';
import Animated, { LayoutAnimationConfig } from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import type { ImportSource } from '@/modules/memlore-core';
import { ActionButton } from '@/src/components/ActionButton';
import { ErrorText } from '@/src/components/ErrorText';
import { JournalPicker } from '@/src/components/JournalPicker';
import { TransferProgress } from '@/src/components/TransferProgress';
import { Card } from '@/src/components/ui/Card';
import { ListRow } from '@/src/components/ui/ListRow';
import { NoticeBox } from '@/src/components/ui/NoticeBox';
import { Sheet } from '@/src/components/ui/Sheet';
import { useAnnounce } from '@/src/hooks/useAnnounce';
import { useLockSession } from '@/src/hooks/useLockSession';
import { useJournals } from '@/src/hooks/useOrganize';
import { useTheme } from '@/src/hooks/useTheme';
import { useTransfer } from '@/src/hooks/useTransfer';
import { type TKey, t } from '@/src/i18n';
import { success } from '@/src/lib/haptics';
import { journalColors } from '@/src/lib/journalColors';
import { transferErrorKey, type TransferState } from '@/src/lib/transfer';
import { FADE_IN } from '@/src/theme/motion';

type Source = {
  id: ImportSource;
  testID: string;
  label: TKey;
  symbol: SFSymbol;
  /** The system picker asks for a folder, not for a zip. */
  folder: boolean;
};

const SOURCES: readonly Source[] = [
  {
    id: 'memlore',
    testID: 'import-source-memlore',
    label: 'mobile.transfer.source_memlore',
    symbol: 'archivebox.fill',
    folder: false,
  },
  {
    id: 'dayOne',
    testID: 'import-source-dayone',
    label: 'mobile.transfer.source_dayone',
    symbol: 'sun.max.fill',
    folder: false,
  },
  {
    id: 'journey',
    testID: 'import-source-journey',
    label: 'mobile.transfer.source_journey',
    symbol: 'map.fill',
    folder: false,
  },
  {
    id: 'appleJournal',
    testID: 'import-source-apple',
    label: 'mobile.transfer.source_apple',
    symbol: 'book.fill',
    folder: true,
  },
  {
    id: 'markdown',
    testID: 'import-source-markdown',
    label: 'mobile.transfer.source_markdown',
    symbol: 'doc.richtext.fill',
    folder: true,
  },
  {
    id: 'plainText',
    testID: 'import-source-text',
    label: 'mobile.transfer.source_text',
    symbol: 'doc.text.fill',
    folder: true,
  },
];

/** The headline of a finished import and, unless it has its count already (stopped), the counts. */
function resultLines({ result, texts }: Extract<TransferState, { status: 'done' }>): string[] {
  const headline = t(texts[0].key, texts[0].vars);
  if (result.cancelled) return [headline];
  const { imported, skipped } = result;
  return [headline, t('mobile.transfer.import_counts', { imported, skipped })];
}

/**
 * An import, in one sheet: where from, into which journal and the system's picker, the progress,
 * then the counts. The job lives in `useTransfer` and outlives this screen, so its state comes
 * first: opened while one runs or its result waits, the sheet shows that. It cannot be left while
 * the job runs, only stopped. The sheet stays open under the system's picker.
 *
 * Mount it outside any ScrollView, or under one with keyboardShouldPersistTaps "handled" (see
 * `PasswordSheet`).
 */
export function ImportSheet(props: { visible: boolean; onClose: () => void }) {
  const { visible } = props;
  const transfer = useTransfer();
  const session = useLockSession();
  const { journals, loading, error: journalsFailed, refresh } = useJournals();
  const { theme } = useTheme();
  const [source, setSource] = useState<Source | null>(null);
  const [journalId, setJournalId] = useState<string | null>(null);
  const [pickingJournal, setPickingJournal] = useState(false);

  // Each opening starts at the sources.
  const [wasVisible, setWasVisible] = useState(visible);
  if (visible !== wasVisible) {
    setWasVisible(visible);
    setPickingJournal(false);
    if (visible) {
      setSource(null);
      setJournalId(null);
    }
  }

  const { state } = transfer;
  // An export's state is not this sheet's to show or to discard.
  const job = state.status !== 'idle' && state.kind === 'import' ? state : null;
  const active = job?.status === 'preparing' || job?.status === 'running';

  // Closing forgets the result at once: what was on screen stays while the sheet leaves.
  const shown = useRef({ source, job });
  if (visible) shown.current = { source, job };
  const view = shown.current;

  // When the sheet opens, and after each job: the journal may have been refused, or be new.
  const choosing = visible && !active;
  useEffect(() => {
    if (choosing) void refresh();
  }, [choosing]);

  const complete = job?.status === 'done' && job.complete;
  useEffect(() => {
    if (complete) success();
  }, [complete]);

  // As `JournalPicker`: after a re-lock or a close of the vault, no name of what it hides.
  const readable = journals.filter(
    (journal) =>
      (!journal.isLocked || session.revealed) && (!journal.isInvisible || session.vaultOpen),
  );
  // The chosen one only while it is still listed. The first one is the engine's own default, which
  // is never an invisible journal.
  const journal =
    readable.find(({ id }) => id === journalId) ?? readable.find((one) => !one.isInvisible);

  // The result as its card shows it, in one announcement: two would cut each other off.
  useAnnounce(visible && job?.status === 'done' ? resultLines(job).join('\n') : null);

  /** Takes the last result or failure off the screen; never a file of an export. */
  function forget() {
    if (job !== null) transfer.discard();
  }

  function close() {
    // Android's back comes here even while the sheet is locked.
    if (active) return;
    forget();
    props.onClose();
  }

  function choose(next: Source | null) {
    forget();
    setSource(next);
  }

  const failure =
    view.job?.status === 'failed' ? (
      <ErrorText message={t(transferErrorKey('import', view.job.code))} />
    ) : null;

  let step: 'sources' | 'setup' | 'progress' | 'done';
  let body: ReactNode;
  if (view.job?.status === 'preparing' || view.job?.status === 'running') {
    step = 'progress';
    const running = view.job.status === 'running' ? view.job : null;
    body = (
      <TransferProgress
        label={t('mobile.transfer.running_import')}
        done={running?.done ?? 0}
        total={running?.total ?? 0}
        // Stopped but not over yet: the number goes, so the tap on Stop shows.
        preparing={running === null || running.stopping}
        onStop={transfer.cancel}
      />
    );
  } else if (view.job?.status === 'done') {
    step = 'done';
    const [, ...notes] = view.job.texts;
    const [headline, counts] = resultLines(view.job);
    body = (
      <View testID="import-done" style={styles.stack}>
        <Card style={styles.result}>
          <Text style={styles.headline}>{headline}</Text>
          {counts ? <Text style={styles.text}>{counts}</Text> : null}
        </Card>
        {notes.map((note) => (
          <NoticeBox key={note.key} tone="warning" text={t(note.key, note.vars)} />
        ))}
        <ActionButton
          testID="import-result-close"
          size="lg"
          label={t('mobile.done')}
          onPress={close}
        />
      </View>
    );
  } else if (view.source === null) {
    step = 'sources';
    body = (
      <>
        {failure}
        <Card>
          {SOURCES.map((item) => (
            <ListRow
              key={item.id}
              testID={item.testID}
              symbol={item.symbol}
              // One tone for the six: here a symbol names an app, not a meaning.
              hue="accent"
              label={t(item.label)}
              onPress={() => choose(item)}
            />
          ))}
        </Card>
      </>
    );
  } else {
    step = 'setup';
    const from = view.source;
    // A backup brings its own journals.
    const intoJournal = from.id !== 'memlore';
    body = (
      <>
        <Card>
          <ListRow symbol={from.symbol} hue="accent" label={t(from.label)} />
          {intoJournal ? (
            <ListRow
              testID="import-journal"
              symbol="book.closed.fill"
              color={journal && journalColors(journals, theme.colors).get(journal.id)}
              label={t('mobile.transfer.into_journal')}
              value={journal?.name}
              onPress={() => setPickingJournal(true)}
            />
          ) : null}
        </Card>
        {intoJournal && journalsFailed ? <ErrorText message={t('mobile.error')} /> : null}
        <Text style={styles.text}>{t('mobile.transfer.import_note')}</Text>
        {/* After a failure it is also the way to try again. */}
        <ActionButton
          testID="import-choose"
          size="lg"
          label={t(
            from.folder ? 'mobile.transfer.import_choose_folder' : 'mobile.transfer.import_choose',
          )}
          // Not before the row names the journal. With none to name, the engine's answer says why.
          disabled={intoJournal && !journal && loading}
          onPress={() =>
            transfer.startImport(from.id, intoJournal && journal ? journal.id : null)
          }
        />
        {failure}
        <JournalPicker
          visible={pickingJournal}
          title={t('mobile.transfer.into_journal')}
          selectedId={journal?.id ?? null}
          onSelect={(id) => {
            setPickingJournal(false);
            setJournalId(id);
          }}
          onClose={() => setPickingJournal(false)}
        />
      </>
    );
  }

  const choice = step === 'sources' || step === 'setup';
  return (
    <Sheet
      testID="import-sheet"
      visible={visible}
      title={t('mobile.transfer.import_row')}
      left={
        step === 'setup'
          ? { label: t('onboard.back'), onPress: () => choose(null), testID: 'import-back' }
          : undefined
      }
      right={
        choice
          ? { label: t('editor:versionHistory.close'), onPress: close, testID: 'import-close' }
          : undefined
      }
      onClose={close}
      locked={step === 'progress'}
    >
      {/* What follows in the sheet fades in; the first step comes with it. */}
      <LayoutAnimationConfig skipEntering>
        <Animated.View key={step} entering={FADE_IN}>
          <View style={styles.stack}>{body}</View>
        </Animated.View>
      </LayoutAnimationConfig>
    </Sheet>
  );
}

const styles = StyleSheet.create((theme) => ({
  stack: {
    gap: theme.space(4),
  },
  text: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
  result: {
    gap: theme.space(2),
    padding: theme.layout.card,
  },
  headline: {
    ...theme.type.bodyStrong,
    color: theme.colors.fg,
  },
}));
