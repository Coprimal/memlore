import { type ReactNode, useEffect, useRef, useState } from 'react';
import { Alert, ScrollView, type ScrollViewInstance, Text, View } from 'react-native';
import Animated, { LayoutAnimationConfig } from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import { ActionButton } from '@/src/components/ActionButton';
import { errorMessage } from '@/src/components/ErrorText';
import { FormError, FormScroll } from '@/src/components/FormScreen';
import { PasswordInput } from '@/src/components/PasswordInput';
import { PhraseCard } from '@/src/components/PhraseCard';
import { Card } from '@/src/components/ui/Card';
import { ClaySwitch } from '@/src/components/ui/ClaySwitch';
import { FormCard } from '@/src/components/ui/FormCard';
import { ListRow } from '@/src/components/ui/ListRow';
import { NoticeBox } from '@/src/components/ui/NoticeBox';
import { Sheet } from '@/src/components/ui/Sheet';
import { type AccountError, useAccount } from '@/src/hooks/useAccount';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useReduceMotion } from '@/src/hooks/useReduceMotion';
import { useRotationResume } from '@/src/hooks/useRotationResume';
import { t } from '@/src/i18n';
import { success, warning } from '@/src/lib/haptics';
import { coverPhrase } from '@/src/lib/phraseWords';
import { FADE_IN } from '@/src/theme/motion';

type Step = 'explain' | 'words' | 'confirm' | 'done';

/** Why the new words were not given; null when there is nothing to say. */
function beginMessage(error: AccountError): string | null {
  switch (error) {
    case 'locked':
      return null;
    case 'wrong_password':
      return t('editor:second_lock_prompt.error_incorrect');
    case 'busy':
      return t('mobile.account.sync_busy');
    case 'failed':
    case 'invalid_input':
    case 'not_found':
      return t('settings:security.reset.error_fallback');
    default:
      return errorMessage(error);
  }
}

/**
 * New words for the vault, in four steps: what it means and the password, the 24 new words, the
 * password again, done. Nothing changes before the button of the third one. The password is
 * forgotten as soon as the words are given and asked again for the change itself, so the words on
 * screen are never one tap away from being the vault's. Password and words live only in this sheet's
 * state, are cleared when it is hidden, and are never logged.
 *
 * A vault lock takes the sheet away but does not cancel the reset: started again, it shows the
 * same words.
 *
 * Mount it outside any ScrollView (see `PasswordSheet`).
 */
export function ResetPhraseSheet({ visible, onClose }: { visible: boolean; onClose: () => void }) {
  const account = useAccount();
  const resume = useRotationResume();
  const [step, setStep] = useState<Step>('explain');
  const [password, setPassword] = useState('');
  const [words, setWords] = useState('');
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Of submits: an error that stays the same is spoken again.
  const [attempt, setAttempt] = useState(0);
  const [busy, setBusy] = useState(false);
  const slow = useDelayed(busy);
  // Set at once, unlike `busy`: a second tap in the same frame must not end the first one's lock.
  const running = useRef(false);
  // A reset ended without saying how: from then on, never say that nothing changed.
  const uncertain = useRef(false);
  // What follows once the sheet is gone.
  const afterwards = useRef<(() => void) | null>(null);

  // One place that forgets the values: whenever the sheet is not shown.
  const [wasVisible, setWasVisible] = useState(visible);
  if (visible !== wasVisible) {
    setWasVisible(visible);
    setPassword('');
    setError(null);
    if (visible) {
      setStep('explain');
      setSaved(false);
    } else {
      // Dots until it is gone, so that nothing jumps in the sheet that leaves.
      setWords(coverPhrase);
    }
  }

  // Opened again while it was leaving: what was to follow must not follow this time's end.
  useEffect(() => {
    if (visible) afterwards.current = null;
  }, [visible]);

  function leave(then: () => void) {
    afterwards.current = then;
    onClose();
  }

  /** The key change that was interrupted comes first. */
  function leaveToResume() {
    leave(resume.show);
  }

  function dismissed() {
    if (!visible) setWords('');
    const then = afterwards.current;
    afterwards.current = null;
    then?.();
  }

  function cancel() {
    if (running.current) return;
    if (step === 'explain' || step === 'done') {
      onClose();
      return;
    }
    // Left behind by a reset that timed out here.
    if (account.pendingRotation !== null) {
      leaveToResume();
      return;
    }
    // The engine refuses it while a reset that timed out still runs.
    const cancelled = account.cancelReset();
    const mayHaveChanged = uncertain.current;
    leave(async () => {
      const result = await cancelled;
      if (!result.ok && result.error === 'locked') return;
      if (!result.ok && result.rotation === 'pending') {
        resume.show();
        return;
      }
      // Also when the cancel was refused: without an uncertain reset, nothing can have changed.
      Alert.alert(
        t('settings:security.reset.confirm'),
        mayHaveChanged ? t('mobile.account.reset_unknown') : t('mobile.account.reset_not_started'),
      );
    });
  }

  /** Runs one call. The tap shows at once: the button changes now, the call runs after. */
  async function run(action: () => Promise<void>) {
    if (running.current) return;
    running.current = true;
    setError(null);
    setBusy(true);
    try {
      await action();
    } finally {
      running.current = false;
      setBusy(false);
    }
  }

  async function begin() {
    setAttempt((n) => n + 1);
    if (password.length === 0) {
      setError(t('mobile.account.current_required'));
      return;
    }
    await run(async () => {
      const result = await account.beginReset(password);
      if (result.ok) {
        uncertain.current = false;
        // Asked again for the change itself.
        setPassword('');
        setWords(result.value);
        setStep('words');
        return;
      }
      if (result.error === 'rotation_pending' || result.rotation === 'pending') {
        leaveToResume();
        return;
      }
      setError(beginMessage(result.error));
      if (result.error === 'wrong_password') {
        warning();
        setPassword('');
      }
    });
  }

  async function submit() {
    setAttempt((n) => n + 1);
    if (password.length === 0) {
      setError(t('mobile.account.current_required'));
      return;
    }
    await run(async () => {
      const result = await account.submitReset(password);
      if (result.ok) {
        success();
        setStep('done');
        setPassword('');
        setWords('');
        return;
      }
      // The lock screen is up.
      if (result.error === 'locked') return;
      if (result.rotation === 'pending') {
        leaveToResume();
        return;
      }
      // Not started: another account call of the app was running.
      if (result.error === 'busy') {
        setError(t('mobile.account.sync_busy'));
        return;
      }
      if (result.error === 'wrong_password') {
        warning();
        setPassword('');
        setError(t('editor:second_lock_prompt.error_incorrect'));
        return;
      }
      // `invalid_input`: the engine holds no new words any more, as after a reset that timed out
      // here and finished later.
      if (result.rotation === 'unknown' || result.error === 'invalid_input') {
        uncertain.current = true;
      }
      if (result.error === 'sync_busy') {
        setError(t('mobile.account.sync_busy'));
      } else if (uncertain.current) {
        setError(t('mobile.account.rotation_unknown'));
      } else {
        setError(t('mobile.account.reset_not_started'));
      }
    });
  }

  let title: string;
  let body: ReactNode;
  switch (step) {
    case 'explain':
      title = t('settings:security.reset.modal_title');
      body = (
        <>
          <Text style={styles.text}>{t('settings:security.reset.forward_only')}</Text>
          <NoticeBox tone="warning" text={t('settings:security.reset.other_devices')} />
          <Text style={styles.text}>{t('mobile.account.reset_intro')}</Text>
          {/* No autofocus: the keyboard would cover what is to be read first. */}
          <FormCard>
            <PasswordInput
              testID="reset-password"
              placeholder={t('settings:security.reset.password_placeholder')}
              value={password}
              // Read-only while the call runs.
              onChangeText={(text) => {
                if (!busy) setPassword(text);
              }}
              onSubmitEditing={() => void begin()}
            />
            <ActionButton
              testID="reset-begin"
              size="lg"
              label={t('mobile.account.reset_show_words')}
              disabled={busy}
              onPress={() => void begin()}
            />
            <FormError message={error} attempt={attempt} />
          </FormCard>
        </>
      );
      break;
    case 'words':
      title = t('mobile.account.reset_words_title');
      body = (
        <>
          <PhraseCard testID="reset-words" phrase={words} resetting />
          <NoticeBox tone="warning" text={t('mobile.account.reset_keep_both')} />
          <Text style={styles.text}>{t('mobile.account.reset_use_these')}</Text>
          <Card>
            <ListRow
              label={t('settings:security.rotate.i_saved_checkbox')}
              trailing={
                <ClaySwitch
                  testID="reset-saved-checkbox"
                  accessibilityLabel={t('settings:security.rotate.i_saved_checkbox')}
                  value={saved}
                  disabled={busy}
                  onValueChange={setSaved}
                />
              }
            />
            <View style={styles.actions}>
              <ActionButton
                testID="reset-continue"
                size="lg"
                label={t('onboard.continue')}
                disabled={!saved}
                onPress={() => {
                  setError(null);
                  setStep('confirm');
                }}
              />
            </View>
          </Card>
        </>
      );
      break;
    case 'confirm':
      title = t('settings:security.reset.confirm');
      body = (
        <>
          <Text style={styles.text}>{t('mobile.account.reset_confirm_password')}</Text>
          <FormCard>
            <PasswordInput
              testID="reset-confirm-password"
              placeholder={t('settings:security.reset.password_placeholder')}
              value={password}
              // Read-only while the call runs.
              onChangeText={(text) => {
                if (!busy) setPassword(text);
              }}
              onSubmitEditing={() => void submit()}
            />
            <ActionButton
              testID="reset-submit"
              size="lg"
              label={t('settings:security.reset.confirm')}
              disabled={busy}
              onPress={() => void submit()}
            />
            {slow ? <NoticeBox tone="warning" text={t('mobile.account.keep_open')} /> : null}
            <FormError message={error} attempt={attempt} />
          </FormCard>
          <ActionButton
            testID="reset-back-to-words"
            variant="ghost"
            label={t('mobile.account.reset_back_to_words')}
            disabled={busy}
            onPress={() => {
              setPassword('');
              setError(null);
              setStep('words');
            }}
          />
        </>
      );
      break;
    case 'done':
      title = t('mobile.account.reset_done_title');
      body = (
        <>
          <Text style={styles.text}>{t('mobile.account.reset_done')}</Text>
          <ActionButton
            testID="reset-done"
            size="lg"
            label={t('settings:security.rotate.done')}
            onPress={onClose}
          />
        </>
      );
      break;
  }

  return (
    <Sheet
      testID="reset-phrase-sheet"
      visible={visible}
      title={title}
      left={
        step === 'done'
          ? undefined
          : {
              label: t('settings:security.reset.cancel'),
              onPress: cancel,
              testID: 'reset-cancel',
              disabled: busy,
            }
      }
      spinner={slow}
      onClose={cancel}
      onDismissed={dismissed}
      locked
      // Cancel drops the new words from there on: too much for a gesture.
      noEscape={step === 'words' || step === 'confirm'}
      tall
      ownScroll
    >
      {/* What follows in the sheet fades in; the first step comes with it. */}
      <LayoutAnimationConfig skipEntering>
        <StepScroll
          key={step}
          form={step === 'explain' || step === 'confirm'}
          follow={slow || error !== null}
        >
          <Animated.View entering={FADE_IN}>
            <View style={styles.stack}>{body}</View>
          </Animated.View>
        </StepScroll>
      </LayoutAnimationConfig>
    </Sheet>
  );
}

/**
 * A step's own scroll view, new for each step: the words must not open scrolled up by the keyboard of
 * the step before. Without a field (`form`) nothing else brings a message under the button into view:
 * `follow` scrolls to it as it appears.
 */
function StepScroll(props: { form: boolean; follow: boolean; children: ReactNode }) {
  const reduceMotion = useReduceMotion();
  const scroll = useRef<ScrollViewInstance>(null);
  if (props.form) {
    return (
      <FormScroll style={styles.scroll} contentContainerStyle={styles.content}>
        {props.children}
      </FormScroll>
    );
  }
  return (
    <ScrollView
      ref={scroll}
      style={styles.scroll}
      contentContainerStyle={styles.content}
      keyboardShouldPersistTaps="handled"
      onContentSizeChange={() => {
        if (props.follow) scroll.current?.scrollToEnd({ animated: !reduceMotion });
      }}
    >
      {props.children}
    </ScrollView>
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
  text: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
  actions: {
    gap: theme.space(4),
    paddingTop: theme.space(2),
    paddingBottom: theme.layout.card,
    paddingHorizontal: theme.layout.card,
  },
}));
