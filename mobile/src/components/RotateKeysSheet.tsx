import { useEffect, useRef, useState } from 'react';
import { Keyboard, Text } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { ActionButton } from '@/src/components/ActionButton';
import { errorMessage } from '@/src/components/ErrorText';
import { FormError } from '@/src/components/FormScreen';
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
import { type AccountResult, useAccount } from '@/src/hooks/useAccount';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useRotationResume } from '@/src/hooks/useRotationResume';
import { t } from '@/src/i18n';
import { success, warning } from '@/src/lib/haptics';

/**
 * What a failed rotation asks for: a text in the sheet, the sheet that finishes the rotation
 * (`resume`), or nothing (null: the vault locked, which takes the tree away).
 */
function outcomeOf(
  failure: Extract<AccountResult, { ok: false }>,
): { text: string } | 'resume' | null {
  const { error, rotation } = failure;
  switch (error) {
    case 'locked':
      return null;
    case 'wrong_password':
      return { text: t('editor:second_lock_prompt.error_incorrect') };
    // The word count is checked before the call: what is left of `invalid_input` is a mistyped
    // word. `errorMessage` has the password reset's text for a wrong phrase.
    case 'wrong_phrase':
    case 'invalid_input':
      return { text: t('onboard.passphrase_wrong') };
    // Before `rotation` is looked at: this call did not start, whatever another one does.
    case 'busy':
      return { text: t('mobile.account.sync_busy') };
    case 'rotation_pending':
      return 'resume';
  }
  if (rotation === 'pending') return 'resume';
  // After `pending`: a recovery on another device is refused with it too, and that refusal can
  // come once the job is written.
  if (error === 'sync_busy') return { text: t('mobile.account.sync_busy') };
  if (error !== 'failed' && error !== 'not_found') {
    return { text: errorMessage(error) ?? t('mobile.error') };
  }
  return {
    text:
      rotation === 'none'
        ? t('settings:security.rotate.error_fallback')
        : t('mobile.account.rotation_unknown'),
  };
}

/**
 * New keys for the vault, with the current recovery phrase (which stays the same) and the
 * password. The phrase and the password live only in this sheet's state, are cleared whenever it
 * is hidden and once the keys are new, and are never logged. It cannot be left while the call runs.
 *
 * Mount it outside any ScrollView, or under one with keyboardShouldPersistTaps "handled" (see
 * `PasswordSheet`).
 */
export function RotateKeysSheet(props: { visible: boolean; onClose: () => void }) {
  const { visible } = props;
  const account = useAccount();
  const rotationResume = useRotationResume();
  const [phrase, setPhrase] = useState('');
  const [password, setPassword] = useState('');
  const [error, setError] = useState<string | null>(null);
  // Of submits: an error that stays the same is spoken again.
  const [attempt, setAttempt] = useState(0);
  const [busy, setBusy] = useState(false);
  const [done, setDone] = useState(false);
  const spinner = useDelayed(busy);
  // Set synchronously, unlike `busy`: a second tap in the same frame.
  const running = useRef(false);
  // The sheet leaves for the one that finishes the rotation.
  const resumeNext = useRef(false);

  useEffect(() => {
    if (visible) {
      // Not when it is hidden: it is still on screen then, and would show the form again.
      setDone(false);
      resumeNext.current = false;
      return;
    }
    setPhrase('');
    setPassword('');
    setError(null);
  }, [visible]);

  function close() {
    if (!busy) props.onClose();
  }

  // Read-only while the call runs: what was sent is what was typed at the tap.
  const unlessBusy = (set: (text: string) => void) => (text: string) => {
    if (!busy) set(text);
  };

  async function submit() {
    if (running.current) return;
    setAttempt((n) => n + 1);
    if (phraseWordCount(phrase) !== PHRASE_WORD_COUNT) {
      setError(t('mobile.account.phrase_incomplete'));
      return;
    }
    if (password === '') {
      setError(t('mobile.account.current_required'));
      return;
    }
    // The tap shows at once: the button changes now, the call runs after.
    setError(null);
    setBusy(true);
    running.current = true;
    // It can take minutes, and the text under the button says so.
    Keyboard.dismiss();
    const result = await account.rotate(password, normalizePhrase(phrase));
    running.current = false;
    setBusy(false);
    if (result.ok) {
      setPhrase('');
      setPassword('');
      setDone(true);
      success();
      return;
    }
    const outcome = outcomeOf(result);
    if (outcome === null) return;
    if (outcome === 'resume') {
      resumeNext.current = true;
      props.onClose();
      return;
    }
    setError(outcome.text);
    if (result.error === 'wrong_password') warning();
    // Nothing was refused: the same tap again is all it takes.
    if (result.error === 'busy' || result.error === 'sync_busy') return;
    // The password is retyped from scratch; the phrase stays for a retry.
    setPassword('');
  }

  return (
    <Sheet
      testID="rotate-keys-sheet"
      visible={visible}
      title={t('settings:security.rotate.modal_title')}
      left={
        done
          ? undefined
          : {
              label: t('common:confirm_dialog.cancel'),
              onPress: close,
              testID: 'rotate-cancel',
              disabled: busy,
            }
      }
      spinner={spinner}
      onClose={close}
      onDismissed={() => {
        if (!resumeNext.current) return;
        resumeNext.current = false;
        rotationResume.show();
      }}
      locked
      tall
    >
      {done ? (
        <FormCard>
          <Text accessibilityRole="header" style={styles.title}>
            {t('settings:security.rotate.success_title')}
          </Text>
          <Text style={styles.description}>
            {t('settings:security.rotate.success_repair_hint')}
          </Text>
          <ActionButton
            testID="rotate-done"
            size="lg"
            label={t('settings:security.rotate.done')}
            onPress={close}
          />
        </FormCard>
      ) : (
        <>
          <NoticeBox tone="warning" text={t('settings:security.rotate.warning')} />
          <FormCard>
            <RecoveryPhraseInput
              testID="rotate-phrase-input"
              active={visible}
              disabled={busy}
              value={phrase}
              onChangeText={unlessBusy(setPhrase)}
              autoFocus
            />
            <PasswordInput
              testID="rotate-password"
              placeholder={t('settings:security.rotate.password_placeholder')}
              value={password}
              onChangeText={unlessBusy(setPassword)}
              onSubmitEditing={() => void submit()}
            />
            <ActionButton
              testID="rotate-submit"
              size="lg"
              label={
                busy ? t('settings:security.rotate.busy') : t('settings:security.rotate.rotate')
              }
              disabled={busy}
              onPress={() => void submit()}
            />
            {/* Under the button, as the error is: nothing moves when it shows. */}
            {busy ? (
              <Text style={styles.description}>{t('mobile.account.keep_open')}</Text>
            ) : null}
            <FormError message={error} attempt={attempt} />
          </FormCard>
        </>
      )}
    </Sheet>
  );
}

const styles = StyleSheet.create((theme) => ({
  title: {
    ...theme.type.bodyStrong,
    color: theme.colors.fg,
  },
  description: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
}));
