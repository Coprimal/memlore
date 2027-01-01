import { useRouter } from 'expo-router';
import { type ReactNode, useCallback, useEffect, useState } from 'react';
import { ActivityIndicator, Text, View } from 'react-native';
import Animated, { LayoutAnimationConfig } from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import { ActionButton } from '@/src/components/ActionButton';
import { errorMessage } from '@/src/components/ErrorText';
import { FormError, FormKeep, FormScreen } from '@/src/components/FormScreen';
import { PasswordInput } from '@/src/components/PasswordInput';
import { PhraseCard } from '@/src/components/PhraseCard';
import { RecoverSheet } from '@/src/components/RecoverSheet';
import { biometricName } from '@/src/components/SecurityPanel';
import { BrandHeader } from '@/src/components/ui/BrandHeader';
import { FormCard } from '@/src/components/ui/FormCard';
import { NoticeBox } from '@/src/components/ui/NoticeBox';
import { Title } from '@/src/components/ui/Title';
import { useLargeText } from '@/src/hooks/useLargeText';
import { useTheme } from '@/src/hooks/useTheme';
import { useVault, type Vault } from '@/src/hooks/useVault';
import { t } from '@/src/i18n';
import { MIN_PASSWORD_LEN } from '@/src/lib/password';
import { FADE_IN } from '@/src/theme/motion';

/**
 * Everything shown while the vault is not unlocked. The root layout guards
 * this route with `!unlocked`, so an unlock replaces it with the tabs.
 */
export default function VaultScreen() {
  const vault = useVault();
  const { theme } = useTheme();

  const [recovering, setRecovering] = useState(false);

  function openRecover() {
    // Also while a recovery ends: the sheet that just left must not come back over the unlock.
    if (vault.busy) return;
    // The sheet has an error line of its own: none stays under it.
    vault.clearError();
    // Face ID must not unlock the vault under the sheet (back from another app, for one).
    vault.holdAutoPrompt(true);
    setRecovering(true);
  }

  // Stable: the sheet's away timer is an effect on it.
  const { holdAutoPrompt } = vault;
  const closeRecover = useCallback(() => {
    setRecovering(false);
    holdAutoPrompt(false);
  }, [holdAutoPrompt]);

  // The unlock form stays as it is while the app fades in over it.
  const [shown, setShown] = useState(vault.status);
  if (vault.status !== shown && !(vault.status === 'unlocked' && shown === 'locked')) {
    setShown(vault.status);
  }

  let body: ReactNode;
  switch (shown) {
    case 'loading':
      body = <ActivityIndicator color={theme.colors.fgMuted} />;
      break;
    case 'first_launch':
      body = <CreateVault vault={vault} />;
      break;
    case 'show_phrase':
      body = <RecoveryPhrase vault={vault} />;
      break;
    case 'locked':
      body = <Unlock vault={vault} onForgot={openRecover} />;
      break;
    case 'unlocked':
      // Only for the frame before the guard swaps this route for the tabs.
      body = null;
      break;
    case 'boot_file_corrupt':
      body = (
        <>
          <Title type="screenTitle">{t('boot_file_corrupt.title')}</Title>
          <Text style={styles.body}>{t('boot_file_corrupt.body')}</Text>
          <Text style={styles.body}>{t('boot_file_corrupt.safe_note')}</Text>
          <ActionButton
            testID="boot-file-recover"
            size="lg"
            label={t('boot_file_corrupt.cta')}
            disabled={vault.busy}
            onPress={openRecover}
          />
          <Text style={styles.body}>{t('boot_file_corrupt.hint')}</Text>
        </>
      );
      break;
    case 'error':
      body = (
        <>
          <Text style={styles.error}>{t('mobile.error')}</Text>
          <ActionButton testID="retry-button" label={t('mobile.retry')} onPress={vault.retry} />
        </>
      );
      break;
  }

  // Only the two password forms have a field; the rest sits in the middle.
  const form = shown === 'first_launch' || shown === 'locked';
  return (
    <>
      <FormScreen centered={!form}>
        {/* What follows on this screen fades in; what it arrives with, at a lock, is there at once. */}
        <LayoutAnimationConfig skipEntering>
          <Animated.View key={shown} entering={FADE_IN}>
            <View style={styles.stack}>{body}</View>
          </Animated.View>
        </LayoutAnimationConfig>
      </FormScreen>
      {/* Outside the keyed view, so that a change of status does not take it away. */}
      <RecoverSheet visible={recovering} onClose={closeRecover} />
    </>
  );
}

function CreateVault({ vault }: { vault: Vault }) {
  const router = useRouter();
  const [password, setPassword] = useState('');
  const [confirm, setConfirm] = useState('');
  const [invalid, setInvalid] = useState<string | null>(null);
  // Of submits: an error that stays the same is spoken again.
  const [attempt, setAttempt] = useState(0);

  async function submit() {
    if (vault.busy) return;
    setAttempt((n) => n + 1);
    if (password.length < MIN_PASSWORD_LEN) {
      setInvalid(t('mobile.password_too_short', { count: MIN_PASSWORD_LEN }));
      return;
    }
    if (password !== confirm) {
      setInvalid(t('set_password.mismatch'));
      return;
    }
    setInvalid(null);
    if (await vault.createVault(password)) {
      setPassword('');
      setConfirm('');
    }
  }

  return (
    <>
      <BrandHeader title={t('set_password.title')} subtitle={t('set_password.description')} />
      <FormCard>
        <PasswordInput
          testID="password-input"
          placeholder={t('set_password.password_label')}
          value={password}
          onChangeText={setPassword}
        />
        <PasswordInput
          testID="confirm-password-input"
          placeholder={t('set_password.confirm_label')}
          value={confirm}
          onChangeText={setConfirm}
        />
        <ActionButton
          testID="create-vault-button"
          size="lg"
          label={vault.busy ? t('set_password.creating') : t('mobile.create_vault')}
          disabled={vault.busy}
          onPress={submit}
        />
        <FormError message={invalid ?? errorMessage(vault.error)} attempt={attempt} />
        <NoticeBox testID="backup-notice" tone="warning" text={t('mobile.backup_notice')} />
      </FormCard>
      {/* Joins the vault another device syncs through Google Drive or iCloud Drive (app/onboard.tsx). */}
      <ActionButton
        testID="onboard-start"
        variant="ghost"
        label={t('mobile.onboard.start')}
        disabled={vault.busy}
        onPress={() => router.push('/onboard')}
      />
    </>
  );
}

function RecoveryPhrase({ vault }: { vault: Vault }) {
  return (
    <>
      <Title type="screenTitle">{t('recovery.intro_title')}</Title>
      <Text style={styles.body}>{t('recovery.intro_body')}</Text>
      <PhraseCard testID="recovery-phrase" phrase={vault.recoveryPhrase ?? ''} />
      <ActionButton
        testID="phrase-saved-button"
        size="lg"
        label={t('recovery.continue_to_confirm')}
        onPress={vault.confirmPhraseSaved}
      />
    </>
  );
}

function Unlock({ vault, onForgot }: { vault: Vault; onForgot: () => void }) {
  const [password, setPassword] = useState('');
  const { available, kind, enabled } = vault.biometric;
  const biometric = biometricName(kind);
  const large = useLargeText();

  // Mounted only while locked: after an auto-lock, the shield comes off now.
  // The root layout swaps to this route without animation, so the protected
  // screen is already covered when this runs.
  useEffect(() => {
    vault.lockScreenShown();
  }, []);

  async function submit() {
    if (vault.busy || vault.biometricPrompting || password.length === 0) return;
    await vault.unlock(password);
    // Cleared either way: a wrong password is retyped from scratch.
    setPassword('');
  }

  return (
    <>
      {/* Large text: the mascot and the wordmark would push the field off the first screen. */}
      {large ? (
        <View>
          <Title type="screenTitle">{t('lock.welcome_back')}</Title>
          <Text style={styles.body}>{t('lock.encrypted_device')}</Text>
        </View>
      ) : (
        <BrandHeader title={t('lock.welcome_back')} subtitle={t('lock.encrypted_device')} />
      )}
      <FormCard>
        <FormKeep>
          <PasswordInput
            testID="password-input"
            placeholder={t('lock.password_placeholder')}
            value={password}
            onChangeText={setPassword}
            onSubmitEditing={submit}
          />
          <ActionButton
            testID="unlock-button"
            size="lg"
            label={vault.busy ? t('lock.unlocking') : t('lock.unlock')}
            disabled={vault.busy || password.length === 0}
            onPress={submit}
          />
        </FormKeep>
        {available && enabled ? (
          <ActionButton
            testID="biometric-unlock-button"
            variant="secondary"
            size="lg"
            symbol={kind === 'touchID' ? 'touchid' : 'faceid'}
            label={
              vault.biometricPrompting
                ? t('mobile.biometric_waiting', { kind: biometric })
                : t('mobile.unlock_with_biometric', { kind: biometric })
            }
            disabled={vault.busy || vault.biometricPrompting}
            onPress={() => void vault.unlockWithBiometric()}
          />
        ) : null}
        <FormError message={errorMessage(vault.error)} />
      </FormCard>
      <ActionButton
        testID="forgot-password"
        variant="ghost"
        label={t('mobile.account.forgot')}
        disabled={vault.busy || vault.biometricPrompting}
        onPress={onForgot}
      />
    </>
  );
}

const styles = StyleSheet.create((theme) => ({
  // As `FormScreen` spaces its own children.
  stack: {
    gap: theme.space(4),
  },
  body: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
  error: {
    ...theme.type.label,
    color: theme.colors.dangerText,
  },
}));
