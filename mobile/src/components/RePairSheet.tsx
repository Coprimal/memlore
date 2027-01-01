import { useEffect, useState } from 'react';
import { Text } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { ActionButton } from '@/src/components/ActionButton';
import { FormError } from '@/src/components/FormScreen';
import { PasswordInput } from '@/src/components/PasswordInput';
import {
  normalizePhrase,
  PHRASE_WORD_COUNT,
  phraseWordCount,
  RecoveryPhraseInput,
} from '@/src/components/RecoveryPhraseInput';
import { biometricName } from '@/src/components/SecurityPanel';
import { FormCard } from '@/src/components/ui/FormCard';
import { Sheet } from '@/src/components/ui/Sheet';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useSync } from '@/src/hooks/useSync';
import { errorCode, useVault } from '@/src/hooks/useVault';
import { t } from '@/src/i18n';
import { MIN_PASSWORD_LEN } from '@/src/lib/password';

/**
 * Re-pairs this phone with the cloud vault through the recovery phrase: after
 * another device rotated the keys, or when an empty phone vault joins the
 * vault in this Drive. The vault takes the cloud's keys and the new password
 * typed here (twice: nothing checks the old one, so a typo would lock the
 * phone out). The phone's entries are kept; the engine turns Face ID/Touch ID
 * off, which the sheet says. The phrase and passwords live only in this
 * sheet's state, are cleared whenever it is hidden and are never logged.
 *
 * Mount it outside any ScrollView, or under one with keyboardShouldPersistTaps
 * "handled" (see `PasswordSheet`).
 */
export function RePairSheet(props: { visible: boolean; onClose: () => void }) {
  const { visible } = props;
  const sync = useSync();
  const { biometric } = useVault();
  const [phrase, setPhrase] = useState('');
  const [password, setPassword] = useState('');
  const [confirm, setConfirm] = useState('');
  const [error, setError] = useState<string | null>(null);
  // Of submits: an error that stays the same is spoken again.
  const [attempt, setAttempt] = useState(0);
  const [busy, setBusy] = useState(false);
  const spinner = useDelayed(busy);

  // One place that forgets the values: whenever the sheet is not shown.
  useEffect(() => {
    if (visible) return;
    setPhrase('');
    setPassword('');
    setConfirm('');
    setError(null);
    setBusy(false);
  }, [visible]);

  function close() {
    if (!busy) props.onClose();
  }

  async function submit() {
    if (busy) return;
    setAttempt((n) => n + 1);
    if (phraseWordCount(phrase) !== PHRASE_WORD_COUNT) {
      setError(t('onboard.passphrase_wrong'));
      return;
    }
    if (password.length < MIN_PASSWORD_LEN) {
      setError(t('mobile.password_too_short', { count: MIN_PASSWORD_LEN }));
      return;
    }
    if (password !== confirm) {
      setError(t('force_re_pair.mismatch'));
      return;
    }
    // The tap shows at once: the button disables now, the call runs after.
    setError(null);
    setBusy(true);
    let message: string | null = null;
    try {
      await sync.rePair(normalizePhrase(phrase), password);
    } catch (e) {
      const code = errorCode(e);
      if (code === 'ERR_WRONG_PHRASE') {
        message = t('onboard.passphrase_wrong');
      } else if (code === 'ERR_FORMAT') {
        message = t('mobile.password_too_short', { count: MIN_PASSWORD_LEN });
      } else if (code !== 'ERR_LOCKED') {
        // ERR_LOCKED: the lock screen covers everything; just close.
        message = t('force_re_pair.error_fallback');
      }
    }
    setBusy(false);
    if (message === null) {
      props.onClose();
      return;
    }
    setError(message);
    // The passwords are retyped from scratch; the phrase stays for a retry.
    setPassword('');
    setConfirm('');
  }

  return (
    <Sheet
      testID="re-pair-sheet"
      visible={visible}
      title={t('force_re_pair.title')}
      left={{
        label: t('common:confirm_dialog.cancel'),
        onPress: close,
        testID: 're-pair-cancel',
        disabled: busy,
      }}
      spinner={spinner}
      onClose={close}
      locked
      tall
    >
      <Text style={styles.description}>{t('mobile.sync.re_pair_body')}</Text>
      {/* Not by `enabled`: a re-pair turns that off while this sheet still slides away. */}
      {biometric.available ? (
        <Text style={styles.description}>
          {t('mobile.sync.re_pair_biometric', { kind: biometricName(biometric.kind) })}
        </Text>
      ) : null}
      <FormCard>
        <RecoveryPhraseInput
          testID="re-pair-phrase-input"
          active={visible}
          disabled={busy}
          value={phrase}
          onChangeText={setPhrase}
          autoFocus
        />
        <Text style={styles.label}>{t('force_re_pair.new_password_label')}</Text>
        <PasswordInput
          testID="re-pair-password"
          placeholder={t('settings:security.password.new_placeholder', { count: MIN_PASSWORD_LEN })}
          value={password}
          onChangeText={setPassword}
        />
        <PasswordInput
          testID="re-pair-password-confirm"
          placeholder={t('force_re_pair.confirm_password_placeholder')}
          value={confirm}
          onChangeText={setConfirm}
          onSubmitEditing={() => void submit()}
        />
        <ActionButton
          testID="re-pair-submit"
          size="lg"
          label={t('mobile.sync.re_pair_submit')}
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
  // As `RecoveryPhraseInput`'s own label, and as close to its field.
  label: {
    ...theme.type.label,
    marginBottom: -theme.space(1.5),
    color: theme.colors.fg,
  },
}));
