import { type ReactNode, useEffect, useRef, useState } from 'react';
import { Text, View } from 'react-native';
import Animated, { LayoutAnimationConfig } from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import type { ExportPreview } from '@/modules/memlore-core';
import { ActionButton } from '@/src/components/ActionButton';
import { FormScroll } from '@/src/components/FormScreen';
import { PasswordInput } from '@/src/components/PasswordInput';
import { TransferProgress } from '@/src/components/TransferProgress';
import { Card } from '@/src/components/ui/Card';
import { CardSection } from '@/src/components/ui/CardSection';
import { FormCard } from '@/src/components/ui/FormCard';
import { ListRow } from '@/src/components/ui/ListRow';
import { NoticeBox } from '@/src/components/ui/NoticeBox';
import { Sheet } from '@/src/components/ui/Sheet';
import { Spinner } from '@/src/components/ui/Spinner';
import { useAnnounce } from '@/src/hooks/useAnnounce';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useLockSession } from '@/src/hooks/useLockSession';
import { useTransfer } from '@/src/hooks/useTransfer';
import { activeLocale, t } from '@/src/i18n';
import { success, warning } from '@/src/lib/haptics';
import { IDLE, transferErrorKey, type TransferState } from '@/src/lib/transfer';
import { FADE_IN } from '@/src/theme/motion';

const sizeFormat = new Intl.NumberFormat(activeLocale, { maximumFractionDigits: 1 });
const SIZE_UNITS = ['B', 'KB', 'MB', 'GB'];

function formatSize(bytes: number): string {
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < SIZE_UNITS.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${sizeFormat.format(value)} ${SIZE_UNITS[unit]}`;
}

/**
 * Exports what the lists show readably to one file: what will be in it and the vault password, the
 * progress, then the file to share or delete. The job and its file belong to `useTransfer`, which
 * outlives this sheet: it opens at the step the job is at. Closing it deletes the file. The password
 * lives only in this sheet's state until the export starts, and is never logged.
 *
 * Only `lockedLeftOut` may tell that something is left out, and the engine gives it in the covered
 * view alone.
 *
 * Mount it outside any ScrollView, or under one with keyboardShouldPersistTaps "handled" (see
 * `PasswordSheet`).
 */
export function ExportSheet({ visible, onClose }: { visible: boolean; onClose: () => void }) {
  const transfer = useTransfer();
  const session = useLockSession();
  const [preview, setPreview] = useState<ExportPreview | null>(null);
  // Why there is no preview.
  const [previewError, setPreviewError] = useState<string | null>(null);
  // For the attachments that are not here; null until the user chose.
  const [fetchMissing, setFetchMissing] = useState<boolean | null>(null);
  const [password, setPassword] = useState('');
  // Of a start that was refused, or of the share sheet.
  const [error, setError] = useState<string | null>(null);
  // Of starts and shares: an error that stays the same is spoken again.
  const [attempt, setAttempt] = useState(0);

  // The provider's state is an import's too.
  const { state } = transfer;
  const own: TransferState = state.status !== 'idle' && state.kind === 'export' ? state : IDLE;
  const active = own.status === 'preparing' || own.status === 'running';
  // The sheet that leaves keeps the step it was closed at.
  const shown = useRef<TransferState>(own);
  if (visible) shown.current = own;
  const step = shown.current;
  // Only the headline: the notes under it are there to be read.
  const headline = visible && own.status === 'ready' && own.kind === 'export' ? own.texts[0] : null;
  useAnnounce(headline && t(headline.key, headline.vars));

  function forgetPreview() {
    setPreview(null);
    setPreviewError(null);
    setFetchMissing(null);
  }

  const [wasVisible, setWasVisible] = useState(visible);
  if (visible !== wasVisible) {
    setWasVisible(visible);
    setPassword('');
    if (visible) {
      setError(null);
      forgetPreview();
    }
  }
  // A reveal or a re-lock under the sheet: other entries are readable now.
  const [generation, setGeneration] = useState(session.generation);
  if (session.generation !== generation) {
    setGeneration(session.generation);
    forgetPreview();
  }

  const asking =
    visible &&
    (own.status === 'idle' || own.status === 'failed') &&
    preview === null &&
    previewError === null;
  const slow = useDelayed(asking);
  useEffect(() => {
    if (!asking) return;
    let dropped = false;
    void transfer.exportPreview().then((answer) => {
      if (dropped) return;
      if ('preview' in answer) setPreview(answer.preview);
      // Null: the lock screen is up.
      else if (answer.error) setPreviewError(t(transferErrorKey('export', answer.error)));
    });
    return () => {
      dropped = true;
    };
  }, [asking, generation]);

  // One haptic for the end of a job, not for a sheet that opens on one.
  const wasActive = useRef(active);
  useEffect(() => {
    const ended = wasActive.current && !active;
    wasActive.current = active;
    if (!ended) return;
    if (own.status === 'ready') success();
    else if (own.status === 'failed' && own.code === 'ERR_WRONG_PASSWORD') warning();
  }, [active]);

  function close() {
    // Only Stop ends a job; the share sheet still reads the file.
    if (active || transfer.sharing) return;
    // Not an import's result.
    if (own.status !== 'idle') transfer.discard();
    onClose();
  }

  function submit(fetch: boolean) {
    if (password.length === 0) return;
    setAttempt((n) => n + 1);
    setError(null);
    if (transfer.startExport(password, fetch)) setPassword('');
    else setError(t('mobile.account.sync_busy'));
  }

  async function share() {
    setAttempt((n) => n + 1);
    setError(null);
    const { error: code } = await transfer.share();
    if (code !== null) setError(t(transferErrorKey('export', code)));
  }

  function retry() {
    if (own.status === 'failed') transfer.discard();
    setError(null);
    forgetPreview();
  }

  let name: string;
  let body: ReactNode;
  if (step.status === 'preparing' || step.status === 'running') {
    name = 'progress';
    body = (
      <TransferProgress
        label={t('mobile.transfer.running_export')}
        done={step.status === 'running' ? step.done : 0}
        total={step.status === 'running' ? step.total : 0}
        preparing={step.status === 'preparing'}
        onStop={transfer.cancel}
      />
    );
  } else if (step.status === 'ready' && step.kind === 'export') {
    name = 'ready';
    const [headline, ...notes] = step.texts;
    body = (
      <>
        <Card>
          <CardSection
            first
            testID="export-ready"
            title={t(headline.key, headline.vars)}
            body={formatSize(step.result.bytes)}
          >
            {notes.map(({ key, vars }) => (
              <NoticeBox key={key} tone="warning" text={t(key, vars)} />
            ))}
            <ActionButton
              testID="export-share"
              size="lg"
              symbol="square.and.arrow.up"
              label={t('mobile.transfer.share')}
              disabled={transfer.sharing}
              onPress={() => void share()}
            />
            <ActionButton
              testID="export-delete"
              variant="caution"
              size="lg"
              symbol="trash"
              label={t('mobile.transfer.delete_file')}
              disabled={transfer.sharing}
              onPress={close}
            />
            {error ? (
              <NoticeBox
                testID="export-error"
                tone="danger"
                text={error}
                announce
                attempt={attempt}
              />
            ) : null}
          </CardSection>
        </Card>
        <Text style={styles.text}>{t('mobile.transfer.deleted_note')}</Text>
      </>
    );
  } else {
    const wrongPassword = step.status === 'failed' && step.code === 'ERR_WRONG_PASSWORD';
    const failure =
      step.status === 'failed' && !wrongPassword
        ? t(transferErrorKey('export', step.code))
        : previewError;
    if (failure !== null) {
      name = 'failed';
      body = (
        <>
          <NoticeBox testID="export-error" tone="danger" text={failure} announce />
          <ActionButton testID="export-retry" size="lg" label={t('mobile.retry')} onPress={retry} />
        </>
      );
    } else if (preview === null) {
      name = 'loading';
      body = (
        <>
          <Card>
            <View style={styles.noticePlaceholder} />
          </Card>
          <Card>
            <View style={styles.formPlaceholder}>{slow ? <Spinner /> : null}</View>
          </Card>
        </>
      );
    } else {
      name = 'form';
      body = (
        <ExportForm
          preview={preview}
          revealed={session.revealed}
          fetchMissing={fetchMissing}
          onFetchMissing={setFetchMissing}
          password={password}
          onPassword={setPassword}
          error={
            error ?? (wrongPassword ? t(transferErrorKey('export', 'ERR_WRONG_PASSWORD')) : null)
          }
          attempt={attempt}
          onSubmit={submit}
        />
      );
    }
  }

  return (
    <Sheet
      testID="export-sheet"
      visible={visible}
      title={t('mobile.transfer.export_row')}
      left={
        name === 'progress'
          ? undefined
          : {
              label:
                name === 'ready' || name === 'failed'
                  ? t('editor:versionHistory.close')
                  : t('common:confirm_dialog.cancel'),
              onPress: close,
              testID: 'export-close',
              disabled: transfer.sharing,
            }
      }
      onClose={close}
      locked
      // Close deletes the finished file: not for a gesture.
      noEscape={name === 'ready'}
      tall
      ownScroll
    >
      {/* What follows in the sheet fades in; the first step comes with it. */}
      <LayoutAnimationConfig skipEntering>
        {/* A new scroll view for each step: none opens scrolled up by the keyboard of the one before. */}
        <FormScroll key={name} style={styles.scroll} contentContainerStyle={styles.content}>
          <Animated.View entering={FADE_IN}>
            <View style={styles.stack}>{body}</View>
          </Animated.View>
        </FormScroll>
      </LayoutAnimationConfig>
    </Sheet>
  );
}

/** What the file will hold and, once the missing attachments are decided on, the password. */
function ExportForm(props: {
  preview: ExportPreview;
  revealed: boolean;
  fetchMissing: boolean | null;
  onFetchMissing: (fetch: boolean) => void;
  password: string;
  onPassword: (password: string) => void;
  error: string | null;
  /** See `NoticeBox`. */
  attempt: number;
  onSubmit: (fetchMissing: boolean) => void;
}) {
  const { preview, error } = props;
  const lockedLeftOut = preview.lockedLeftOut ?? 0;
  // Without a cloud there is nothing to choose.
  const fetch = preview.missing > 0 && preview.canFetchMissing ? props.fetchMissing : false;
  return (
    <>
      <Text style={styles.counts}>
        {t(
          // The size is the attachments': a journal of text alone has none to tell.
          preview.bytes > 0
            ? 'mobile.transfer.export_counts'
            : 'mobile.transfer.export_counts_no_size',
          {
            entries: t('mobile.transfer.export_entries', { count: preview.entries }),
            attachments: t('mobile.transfer.export_attachments', { count: preview.attachments }),
            size: formatSize(preview.bytes),
          },
        )}
      </Text>
      <NoticeBox tone="warning" text={t('mobile.transfer.export_plain')} />
      {lockedLeftOut > 0 ? (
        <Text style={styles.text}>
          {t('mobile.transfer.export_locked_left_out', { count: lockedLeftOut })}
        </Text>
      ) : null}
      {preview.openVaultIncluded || props.revealed ? (
        <NoticeBox tone="warning" text={t('mobile.transfer.export_unprotected')} />
      ) : null}
      {preview.missing > 0 ? (
        <Card>
          <CardSection
            first
            title={t('mobile.transfer.missing_title', { count: preview.missing })}
          />
          {preview.canFetchMissing ? (
            <ListRow
              testID="export-missing-fetch"
              label={t('mobile.transfer.missing_fetch')}
              checked={fetch === true}
              onPress={() => props.onFetchMissing(true)}
            />
          ) : null}
          <ListRow
            testID="export-missing-skip"
            label={t('mobile.transfer.missing_skip')}
            checked={fetch === false}
            onPress={() => props.onFetchMissing(false)}
          />
        </Card>
      ) : null}
      {fetch !== null ? (
        // No autofocus: the keyboard would cover what is to be read first.
        <FormCard>
          <PasswordInput
            testID="export-password"
            placeholder={t('settings:security.password.current_placeholder')}
            value={props.password}
            onChangeText={props.onPassword}
            onSubmitEditing={() => props.onSubmit(fetch)}
          />
          <ActionButton
            testID="export-submit"
            size="lg"
            label={t('mobile.transfer.export_submit')}
            disabled={props.password.length === 0}
            onPress={() => props.onSubmit(fetch)}
          />
          {error ? (
            <NoticeBox
              testID="export-error"
              tone="danger"
              text={error}
              announce
              attempt={props.attempt}
            />
          ) : null}
        </FormCard>
      ) : null}
    </>
  );
}

const styles = StyleSheet.create((theme, rt) => ({
  scroll: {
    flex: 1,
  },
  // As `Sheet` spaces its own content.
  content: {
    paddingTop: theme.space(3),
    paddingBottom: rt.insets.bottom + theme.space(6),
    paddingHorizontal: theme.layout.gutter,
  },
  stack: {
    gap: theme.space(4),
  },
  counts: {
    ...theme.type.bodyStrong,
    color: theme.colors.fg,
  },
  text: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
  // The cheap stand-in until the preview is read: a notice and the form.
  noticePlaceholder: {
    height: theme.space(20),
  },
  formPlaceholder: {
    height: theme.space(40),
    alignItems: 'center',
    justifyContent: 'center',
  },
}));
