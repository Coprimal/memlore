import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { Keyboard, Text } from 'react-native';
import Animated from 'react-native-reanimated';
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
import { Sheet } from '@/src/components/ui/Sheet';
import { type AccountResult, useAccount } from '@/src/hooks/useAccount';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useRotationResume } from '@/src/hooks/useRotationResume';
import { useSync } from '@/src/hooks/useSync';
import { t } from '@/src/i18n';
import { success, warning } from '@/src/lib/haptics';
import { FADE_IN } from '@/src/theme/motion';

/** What a failed resume says; `locked` never gets here (the lock screen is up). */
function resumeErrorMessage(failure: Extract<AccountResult, { ok: false }>): string | null {
  switch (failure.error) {
    case 'wrong_password':
      return t('editor:second_lock_prompt.error_incorrect');
    case 'busy':
    case 'sync_busy':
      return t('mobile.account.sync_busy');
    case 'wrong_phrase':
      // `errorMessage` has the password recovery's words for it.
      return t('onboard.passphrase_wrong');
    case 'biometric_disabled':
    case 'no_recovery_slot':
    case 'boot_file_unrepairable':
    case 'rotation_pending':
      return errorMessage(failure.error);
    case 'invalid_input':
      return t('settings:security.rotation_resume.error_fallback');
    default:
      // A time-out: the change may still finish.
      if (failure.rotation === 'unknown') return t('mobile.account.rotation_unknown');
      // The job is gone and its change was not made (another device's keys won): closing here
      // would look like a revoke that worked.
      if (failure.rotation === 'none') return t('mobile.account.resume_dropped');
      // Most often no connection: nothing is wrong with what was typed.
      return t('mobile.account.resume_failed');
  }
}

/**
 * Finishes a key change that was interrupted, with the password and, for a revoked device, the
 * recovery phrase. `useRotationResume` opens it, by itself once after an unlock. "Later" leaves
 * the app usable: only sync waits. The password and phrase live only in this sheet's state, are
 * cleared whenever it is hidden and are never logged.
 *
 * Mount it once, inside `RotationResumeProvider` and outside any ScrollView (see `PasswordSheet`).
 */
export function RotationResumeSheet() {
  const { visible, hide } = useRotationResume();
  const { pendingRotation, resume } = useAccount();
  const blocked = useSync().status?.blocked ?? null;
  const [password, setPassword] = useState('');
  const [phrase, setPhrase] = useState('');
  const [error, setError] = useState<string | null>(null);
  // Of submits: an error that stays the same is spoken again.
  const [attempt, setAttempt] = useState(0);
  const [busy, setBusy] = useState(false);
  const [done, setDone] = useState(false);
  const spinner = useDelayed(busy);

  // The last job seen: it is gone before the call that finished it resolves, and the form must
  // not change under it. The sync status knows of a job that a failed read missed.
  const isRevoke = useRef(false);
  if (pendingRotation !== null) isRevoke.current = pendingRotation.isRevoke;
  else if (blocked?.kind === 'rotation_pending') isRevoke.current = blocked.isRevoke;

  // One place that forgets the values: whenever the sheet is not shown.
  useEffect(() => {
    if (visible) return;
    setPassword('');
    setPhrase('');
    setError(null);
    setBusy(false);
  }, [visible]);

  // On the way in, not out: the form would show again while the sheet leaves.
  useLayoutEffect(() => {
    if (visible) setDone(false);
  }, [visible]);

  // The job ended elsewhere while the sheet waited. What becomes of it during a call, `submit`
  // answers.
  const pending = pendingRotation !== null;
  const wasPending = useRef(false);
  useEffect(() => {
    if (visible && !busy && wasPending.current && !pending) hide();
    wasPending.current = visible && !busy && pending;
  }, [visible, busy, pending, hide]);

  function close() {
    if (!busy) hide();
  }

  // Read-only while the call runs: what was sent is what was typed at the tap.
  const unlessBusy = (set: (text: string) => void) => (text: string) => {
    if (!busy) set(text);
  };

  async function submit() {
    if (busy) return;
    setAttempt((n) => n + 1);
    if (isRevoke.current && phraseWordCount(phrase) !== PHRASE_WORD_COUNT) {
      setError(t('mobile.account.phrase_incomplete'));
      return;
    }
    if (password.length === 0) {
      setError(t('mobile.account.current_required'));
      return;
    }
    // The tap shows at once: the button changes now, the call runs after.
    setError(null);
    setBusy(true);
    // It can take minutes, and "keep Memlore open" is under the button.
    Keyboard.dismiss();
    const result = await resume(password, isRevoke.current ? normalizePhrase(phrase) : undefined);
    // Still busy: the lock takes this screen away.
    // TODO(later): a resume dropped on the old keys locks with no explanation (docs/LATER.md).
    if (!result.ok && result.error === 'locked') return;
    setBusy(false);
    if (result.ok && result.value) {
      setPassword('');
      setPhrase('');
      setDone(true);
      success();
      return;
    }
    if (!result.ok && result.error === 'wrong_password') warning();
    // Not started: a call that timed out may still run, and the job is then not read as pending.
    if (!result.ok && (result.error === 'busy' || result.error === 'sync_busy')) {
      setError(t('mobile.account.sync_busy'));
      return;
    }
    // Nothing was pending.
    if (result.ok) {
      hide();
      return;
    }
    setError(resumeErrorMessage(result));
    // A wrong password is retyped from scratch; the rest stays for a retry.
    if (result.error === 'wrong_password') setPassword('');
  }

  return (
    <Sheet
      testID="rotation-resume-sheet"
      visible={visible}
      title={t('settings:security.rotation_resume.modal_title')}
      left={
        done
          ? undefined
          : {
              label: t('mobile.account.resume_later'),
              onPress: close,
              testID: 'rotation-resume-later',
              disabled: busy,
            }
      }
      spinner={spinner}
      onClose={close}
      locked
      tall
    >
      {done ? (
        <Animated.View entering={FADE_IN}>
          <FormCard>
            <Text style={styles.done}>{t('mobile.account.resume_done')}</Text>
            <ActionButton
              testID="rotation-resume-done"
              size="lg"
              label={t('settings:security.rotate.done')}
              onPress={close}
            />
          </FormCard>
        </Animated.View>
      ) : (
        <>
          <Text style={styles.description}>{t('mobile.account.rotation_interrupted')}</Text>
          {isRevoke.current ? null : (
            <Text style={styles.description}>{t('mobile.account.resume_keep_words')}</Text>
          )}
          {/* No `autoFocus`: it opens by itself, and the keyboard would push the text away. */}
          <FormCard>
            {isRevoke.current ? (
              <RecoveryPhraseInput
                testID="rotation-resume-phrase-input"
                active={visible}
                disabled={busy}
                value={phrase}
                onChangeText={unlessBusy(setPhrase)}
              />
            ) : null}
            <PasswordInput
              testID="rotation-resume-password"
              placeholder={t('settings:security.rotation_resume.password_placeholder')}
              value={password}
              onChangeText={unlessBusy(setPassword)}
              onSubmitEditing={() => void submit()}
            />
            <ActionButton
              testID="rotation-resume-submit"
              size="lg"
              label={
                busy
                  ? t('settings:security.rotation_resume.resuming')
                  : t('settings:security.rotation_resume.resume')
              }
              disabled={busy}
              onPress={() => void submit()}
            />
            {/* Where the error goes, so the button does not move. */}
            {spinner ? (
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
  description: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
  done: {
    ...theme.type.body,
    color: theme.colors.fg,
  },
}));
