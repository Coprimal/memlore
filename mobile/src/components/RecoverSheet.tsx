import { useEffect, useRef, useState } from 'react';
import { AppState, Text } from 'react-native';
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
import { useDelayed } from '@/src/hooks/useDelayed';
import { useVault } from '@/src/hooks/useVault';
import { t } from '@/src/i18n';
import { SHEET } from '@/src/theme/motion';

// Mirrors MIN_PASSWORD_LEN in memlore-engine (vault/mod.rs), which still
// validates it (ERR_FORMAT).
const MIN_PASSWORD_LEN = 8;

/**
 * Away from the app for longer than this, the sheet closes on return and forgets what was typed:
 * the lock screen must not keep a filled-in phrase for whoever picks the phone up later. Long
 * enough to copy the words from another app.
 */
const AWAY_MAX_MS = 60_000;

/** The most the unlock waits for the sheet to be gone, if iOS never says so. */
const LEAVE_MAX_MS = SHEET.duration * 3;

/**
 * Forgot password: sets a new one with the recovery phrase, from the unlock and the
 * `boot_file_corrupt` screens. The phrase and passwords live only in this sheet's state, are
 * cleared whenever it is hidden and are never logged. After a success the vault is
 * unlocked, which takes this screen away: the sheet leaves first (`leave`).
 *
 * Mount it outside any ScrollView (see `PasswordSheet`).
 */
export function RecoverSheet(props: { visible: boolean; onClose: () => void }) {
  const { visible } = props;
  const vault = useVault();
  const [phrase, setPhrase] = useState('');
  const [password, setPassword] = useState('');
  const [confirm, setConfirm] = useState('');
  const [error, setError] = useState<string | null>(null);
  // Of submits: an error that stays the same is spoken again.
  const [attempt, setAttempt] = useState(0);
  const [busy, setBusy] = useState(false);
  const spinner = useDelayed(busy);
  // Set while `leave` waits for the system to have taken the sheet away.
  const onGone = useRef<(() => void) | null>(null);

  // One place that forgets the values: whenever the sheet is not shown.
  useEffect(() => {
    if (visible) return;
    setPhrase('');
    setPassword('');
    setConfirm('');
    setError(null);
    setBusy(false);
  }, [visible]);

  // `background` only: Control Center and alerts make the app `inactive`, not away.
  const { onClose } = props;
  const running = useRef(false);
  // Back too late while a recovery ran: the sheet closes when that one fails.
  const expired = useRef(false);
  useEffect(() => {
    if (!visible) return;
    expired.current = false;
    let leftAt: number | null = null;
    const sub = AppState.addEventListener('change', (state) => {
      if (state === 'background') {
        leftAt ??= Date.now();
      } else if (state === 'active' && leftAt !== null) {
        const away = Date.now() - leftAt;
        leftAt = null;
        // A clock that went back counts as too long.
        if (away >= 0 && away <= AWAY_MAX_MS) return;
        if (running.current) expired.current = true;
        else onClose();
      }
    });
    return () => sub.remove();
  }, [visible, onClose]);

  function close() {
    if (!busy) props.onClose();
  }

  // Read-only while the call runs: what was sent is what was typed at the tap.
  const unlessBusy = (set: (text: string) => void) => (text: string) => {
    if (!busy) set(text);
  };

  /** Closes the sheet; resolves once it is gone: no `Modal` may be up when the route changes. */
  function leave(): Promise<void> {
    return new Promise((resolve) => {
      onGone.current = resolve;
      setTimeout(resolve, LEAVE_MAX_MS);
      props.onClose();
    });
  }

  async function submit() {
    if (busy) return;
    setAttempt((n) => n + 1);
    if (phraseWordCount(phrase) !== PHRASE_WORD_COUNT) {
      setError(t('forgot.error_fallback'));
      return;
    }
    // In code points, as the engine counts.
    if ([...password].length < MIN_PASSWORD_LEN) {
      setError(t('mobile.password_too_short', { count: MIN_PASSWORD_LEN }));
      return;
    }
    if (password !== confirm) {
      setError(t('forgot.mismatch'));
      return;
    }
    // The tap shows at once: the button changes now, the call runs after.
    setError(null);
    setBusy(true);
    running.current = true;
    const result = await vault.recover(normalizePhrase(phrase), password, leave);
    running.current = false;
    setBusy(false);
    if (result.ok) return;
    if (expired.current) {
      props.onClose();
      return;
    }
    if (result.error === null) return;
    // The lengths are checked above: what is left of it is a mistyped word.
    setError(
      result.error === 'invalid_input' ? t('forgot.error_fallback') : errorMessage(result.error),
    );
    // Shown here only, not on the form under the sheet too.
    vault.clearError();
    // The passwords are retyped from scratch; the phrase stays for a retry.
    setPassword('');
    setConfirm('');
  }

  return (
    <Sheet
      testID="recover-sheet"
      visible={visible}
      title={t('forgot.title')}
      left={{
        label: t('common:confirm_dialog.cancel'),
        onPress: close,
        testID: 'recover-cancel',
        disabled: busy,
      }}
      spinner={spinner}
      onClose={close}
      onDismissed={() => {
        onGone.current?.();
        onGone.current = null;
      }}
      locked
      tall
    >
      <Text style={styles.description}>{t('forgot.body')}</Text>
      <FormCard>
        <RecoveryPhraseInput
          testID="recover-phrase-input"
          active={visible}
          disabled={busy}
          value={phrase}
          onChangeText={unlessBusy(setPhrase)}
          autoFocus
        />
        <PasswordInput
          testID="recover-password"
          placeholder={t('forgot.new_password_label')}
          value={password}
          onChangeText={unlessBusy(setPassword)}
        />
        <PasswordInput
          testID="recover-password-confirm"
          placeholder={t('forgot.confirm_password_label')}
          value={confirm}
          onChangeText={unlessBusy(setConfirm)}
          onSubmitEditing={() => void submit()}
        />
        <ActionButton
          testID="recover-submit"
          size="lg"
          label={busy ? t('forgot.submitting') : t('forgot.submit')}
          disabled={busy}
          onPress={() => void submit()}
        />
        <FormError message={error} attempt={attempt} />
      </FormCard>
    </Sheet>
  );
}

const styles = StyleSheet.create((theme) => ({
  description: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
}));
