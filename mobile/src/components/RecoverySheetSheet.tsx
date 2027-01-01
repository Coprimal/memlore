import { useEffect, useRef, useState } from 'react';
import { Keyboard, Text, View } from 'react-native';
import Animated, { LayoutAnimationConfig } from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import type { MemloreErrorCode } from '@/modules/memlore-core';
import { ActionButton } from '@/src/components/ActionButton';
import { PasswordInput } from '@/src/components/PasswordInput';
import {
  normalizePhrase,
  PHRASE_WORD_COUNT,
  phraseWordCount,
  RecoveryPhraseInput,
} from '@/src/components/RecoveryPhraseInput';
import { FormCard } from '@/src/components/ui/FormCard';
import { NoticeBox } from '@/src/components/ui/NoticeBox';
import { Sheet } from '@/src/components/ui/Sheet';
import { useAnnounce } from '@/src/hooks/useAnnounce';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useRecoverySheet } from '@/src/hooks/useRecoverySheet';
import { t } from '@/src/i18n';
import { warning } from '@/src/lib/haptics';
import { transferErrorKey } from '@/src/lib/transfer';
import { FADE_IN } from '@/src/theme/motion';

function failureText(code: MemloreErrorCode): string {
  // As the other sheets that ask for the vault's password and phrase.
  if (code === 'ERR_WRONG_PASSWORD') return t('editor:second_lock_prompt.error_incorrect');
  return t(transferErrorKey('sheet', code));
}

/**
 * The 24 words on one page, to preview, print or share. With `phrase` (the words are on the
 * screen behind it: a new vault, a reset) the page is made as the sheet opens; without it, the
 * sheet first asks for the vault's password and the words. `resetting`: the words are not the
 * vault's yet.
 *
 * The page is deleted when the sheet closes. Typed words and the password live only in this
 * sheet's state, are cleared once the page is made and whenever the sheet is hidden, and are
 * never logged.
 *
 * Without `phrase`, mount it outside any ScrollView, or under one with
 * keyboardShouldPersistTaps "handled" (see `PasswordSheet`).
 */
export function RecoverySheetSheet(props: {
  visible: boolean;
  onClose: () => void;
  phrase?: string;
  resetting?: boolean;
}) {
  const { visible, phrase } = props;
  // Not by its length: an empty phrase must not ask for a password.
  const asks = phrase === undefined;
  const { state, make, makeFromVault, preview, sharing, share, discard } = useRecoverySheet();
  const [password, setPassword] = useState('');
  const [words, setWords] = useState('');
  // What the form misses, before any call.
  const [invalid, setInvalid] = useState<string | null>(null);
  // Why the page could not be shown or shared.
  const [fileError, setFileError] = useState<MemloreErrorCode | null>(null);
  // Of everything that can be refused: an error that stays the same is spoken again.
  const [attempt, setAttempt] = useState(0);
  const busy = state.status === 'preparing' || state.status === 'running';
  const spinner = useDelayed(busy);

  // One place that forgets the values: whenever the sheet is not shown.
  const [wasVisible, setWasVisible] = useState(visible);
  if (visible !== wasVisible) {
    setWasVisible(visible);
    setPassword('');
    setWords('');
    setInvalid(null);
    setFileError(null);
  }

  useEffect(() => {
    if (visible && phrase !== undefined) make(phrase);
  }, [visible]);

  // The page goes with the sheet, also one that was finished after it closed.
  useEffect(() => {
    if (!visible) discard();
  }, [visible, state]);

  useEffect(() => {
    if (!visible) return;
    if (state.status === 'ready') {
      setPassword('');
      setWords('');
    } else if (state.status === 'failed') {
      if (state.code === 'ERR_WRONG_PASSWORD') warning();
      // Retyped from scratch, unless nothing was refused; the words stay for a retry.
      if (state.code !== 'ERR_SYNC_BUSY') setPassword('');
    }
  }, [state]);

  // A sheet that leaves keeps its look, though its page is gone already.
  const lastShown = useRef(state);
  if (visible) lastShown.current = state;
  const shown = lastShown.current;
  const ready = shown.status === 'ready';
  const failed = shown.status === 'failed';
  const form = asks && !ready;
  useAnnounce(visible && ready ? t('mobile.transfer.sheet_ready') : null);

  function close() {
    // Not while the share sheet opens: it reads the file that a close deletes.
    if (!(form && busy) && !sharing) props.onClose();
  }

  // Read-only while the call runs: what was sent is what was typed at the tap.
  const unlessBusy = (set: (text: string) => void) => (text: string) => {
    if (visible && !busy) set(text);
  };

  function submit() {
    if (busy) return;
    // The message is under the button.
    Keyboard.dismiss();
    setAttempt((n) => n + 1);
    if (password === '') {
      setInvalid(t('mobile.account.current_required'));
      return;
    }
    if (phraseWordCount(words) !== PHRASE_WORD_COUNT) {
      setInvalid(t('mobile.account.phrase_incomplete'));
      return;
    }
    setInvalid(null);
    setFileError(null);
    makeFromVault(password, normalizePhrase(words));
  }

  async function showPreview() {
    setAttempt((n) => n + 1);
    setFileError(null);
    setFileError(await preview());
  }

  async function sharePage() {
    setAttempt((n) => n + 1);
    setFileError(null);
    setFileError((await share()).error);
  }

  let message = invalid;
  if (message === null && failed) message = failureText(shown.code);
  // While the file is there: once it is gone, the state says so.
  if (ready && fileError !== null) message = failureText(fileError);
  const error = message ? (
    <NoticeBox
      testID="recovery-sheet-error"
      tone="danger"
      text={message}
      // Leaving forgets what the form missed, which can bring back an older failure: not spoken.
      announce={visible}
      attempt={attempt}
    />
  ) : null;

  return (
    <Sheet
      testID="recovery-sheet"
      visible={visible}
      title={t('mobile.transfer.sheet_row')}
      left={
        form
          ? {
              label: t('common:confirm_dialog.cancel'),
              onPress: close,
              testID: 'recovery-sheet-cancel',
              disabled: busy,
            }
          : undefined
      }
      spinner={spinner}
      onClose={close}
      locked={form || sharing}
      tall={asks}
    >
      {/* The page's view fades in after the form; the first view comes with the sheet. */}
      <LayoutAnimationConfig skipEntering>
        <Animated.View key={form ? 'form' : 'page'} entering={FADE_IN}>
          {form ? (
            <View style={styles.stack}>
              <Text style={styles.text}>{t('mobile.transfer.sheet_need_words')}</Text>
              {/* No autofocus: the keyboard would cover what is to be read first. */}
              <FormCard>
                <PasswordInput
                  testID="recovery-sheet-password"
                  placeholder={t('settings:security.rotate.password_placeholder')}
                  value={password}
                  onChangeText={unlessBusy(setPassword)}
                />
                <RecoveryPhraseInput
                  testID="recovery-sheet-phrase-input"
                  active={visible}
                  value={words}
                  onChangeText={unlessBusy(setWords)}
                  onSubmitEditing={submit}
                  disabled={busy}
                />
                <ActionButton
                  testID="recovery-sheet-submit"
                  size="lg"
                  label={t('mobile.transfer.sheet_make')}
                  disabled={busy}
                  onPress={submit}
                />
                {error}
              </FormCard>
            </View>
          ) : (
            <View style={styles.stack}>
              {/* Its room is kept until the page is there, so nothing jumps. */}
              {failed ? null : (
                <Text
                  testID={ready ? 'recovery-sheet-ready' : undefined}
                  accessibilityElementsHidden={!ready}
                  style={[styles.headline, !ready && styles.unseen]}
                >
                  {t('mobile.transfer.sheet_ready')}
                </Text>
              )}
              <NoticeBox tone="warning" text={t('mobile.transfer.sheet_warning')} />
              {props.resetting ? (
                <NoticeBox tone="warning" text={t('mobile.account.reset_keep_both')} />
              ) : null}
              {failed && phrase !== undefined ? (
                <ActionButton
                  testID="recovery-sheet-retry"
                  size="lg"
                  label={t('mobile.transfer.sheet_make')}
                  onPress={() => {
                    setAttempt((n) => n + 1);
                    setFileError(null);
                    make(phrase);
                  }}
                />
              ) : (
                <>
                  <ActionButton
                    testID="recovery-sheet-preview"
                    variant="secondary"
                    onPage
                    size="lg"
                    label={t('mobile.transfer.sheet_preview')}
                    disabled={!ready}
                    onPress={() => void showPreview()}
                  />
                  <ActionButton
                    testID="recovery-sheet-share"
                    size="lg"
                    label={t('mobile.transfer.sheet_share')}
                    disabled={!ready || sharing}
                    onPress={() => void sharePage()}
                  />
                </>
              )}
              {error}
              <ActionButton
                testID="recovery-sheet-done"
                variant="ghost"
                label={t('settings:security.rotate.done')}
                disabled={sharing}
                onPress={close}
              />
            </View>
          )}
        </Animated.View>
      </LayoutAnimationConfig>
    </Sheet>
  );
}

const styles = StyleSheet.create((theme) => ({
  // As `Sheet` spaces its own content.
  stack: {
    gap: theme.space(4),
  },
  text: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
  headline: {
    ...theme.type.body,
    color: theme.colors.fg,
  },
  unseen: {
    opacity: 0,
  },
}));
