import { useRouter } from 'expo-router';
import { type ReactNode, useEffect, useRef, useState } from 'react';
import { Text, View } from 'react-native';
import Animated, { LayoutAnimationConfig } from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import { ActionButton } from '@/src/components/ActionButton';
import { FormError, FormScreen } from '@/src/components/FormScreen';
import { PasswordInput } from '@/src/components/PasswordInput';
import {
  normalizePhrase,
  PHRASE_WORD_COUNT,
  phraseWordCount,
  RecoveryPhraseInput,
} from '@/src/components/RecoveryPhraseInput';
import {
  connectErrorMessage,
  PROVIDER_SYMBOL,
  providerName,
  type SyncProvider,
} from '@/src/components/SyncPanel';
import { BrandHeader } from '@/src/components/ui/BrandHeader';
import { Card } from '@/src/components/ui/Card';
import { FormCard } from '@/src/components/ui/FormCard';
import { FadeIn } from '@/src/components/ui/FadeIn';
import { ListRow } from '@/src/components/ui/ListRow';
import { Spinner } from '@/src/components/ui/Spinner';
import { Title } from '@/src/components/ui/Title';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useSync } from '@/src/hooks/useSync';
import { errorCode } from '@/src/hooks/useVault';
import { t } from '@/src/i18n';
import { MIN_PASSWORD_LEN } from '@/src/lib/password';
import { FADE_IN } from '@/src/theme/motion';

type Step =
  /** Google Drive or iCloud Drive; a cancelled or failed connect comes back here. */
  | { kind: 'choose_provider'; error: string | null }
  /** The Google sign-in sheet or the iCloud folder picker is up, then the connect runs. */
  | { kind: 'connecting'; provider: SyncProvider }
  | { kind: 'no_cloud_vault'; provider: SyncProvider }
  | { kind: 'phrase'; provider: SyncProvider; sessionId: string }
  | { kind: 'password'; provider: SyncProvider; sessionId: string };

/**
 * First launch, "I already use Memlore on another device": Google Drive or
 * iCloud Drive (Google sign-in, or the iCloud folder the other device syncs
 * to), then the recovery phrase of the vault there, then a new password for
 * this phone. `onboardComplete` leaves the vault unlocked, the app switches to
 * it (the root guard drops this route) and the first sync starts natively.
 * The phrase and passwords live only in this screen's state and are never
 * logged; a session left unfinished is dropped on the way out.
 */
export default function OnboardScreen() {
  const sync = useSync();
  const router = useRouter();
  const [step, setStep] = useState<Step>({ kind: 'choose_provider', error: null });
  const [phrase, setPhrase] = useState('');
  const [password, setPassword] = useState('');
  const [confirm, setConfirm] = useState('');
  const [error, setError] = useState<string | null>(null);
  // Of submits: an error that stays the same is spoken again.
  const [attempt, setAttempt] = useState(0);
  const [busy, setBusy] = useState(false);
  const spinner = useDelayed(busy || step.kind === 'connecting');
  // The onboarding session the connect left (it holds the Drive token or the
  // iCloud folder), until it is used.
  const session = useRef<string | null>(null);
  // The screen has gone: a session that a late answer brings is dropped at once.
  const unmounted = useRef(false);

  function dropSession() {
    if (session.current === null) return;
    void sync.cancelOnboarding(session.current);
    session.current = null;
  }

  useEffect(() => {
    unmounted.current = false;
    return () => {
      unmounted.current = true;
      dropSession();
    };
  }, []);

  /** The tap switches to the progress state at once; the sheet or picker follows. */
  async function start(provider: SyncProvider) {
    dropSession();
    setError(null);
    setStep({ kind: 'connecting', provider });
    try {
      const outcome = provider === 'icloud' ? await sync.connectICloud() : await sync.connect();
      if (outcome === null) {
        // Sign-in cancelled or picker closed: back to the choice, silently.
        setStep({ kind: 'choose_provider', error: null });
      } else if (outcome.kind === 'needs_onboarding') {
        session.current = outcome.sessionId;
        if (unmounted.current) return dropSession();
        setStep({ kind: 'phrase', provider, sessionId: outcome.sessionId });
      } else if (outcome.kind === 'no_cloud_vault') {
        setStep({ kind: 'no_cloud_vault', provider });
      } else {
        // `connected` and `join_with_phrase` need a vault on this phone.
        setStep({ kind: 'choose_provider', error: t('onboard.error_fallback') });
      }
    } catch (e) {
      setStep({ kind: 'choose_provider', error: connectErrorMessage(e, provider, true) });
    }
  }

  // While the connect runs, its outcome (and any session) still lands here.
  const locked = busy || step.kind === 'connecting';

  function leave() {
    if (locked) return;
    if (router.canGoBack()) router.back();
    else router.replace('/vault');
  }

  /** Back to the provider choice; the session the connect left is dropped. */
  function chooseAgain() {
    if (locked) return;
    dropSession();
    setPhrase('');
    setError(null);
    setStep({ kind: 'choose_provider', error: null });
  }

  /** The phrase's own error, the refusal or the iCloud folder's; anything else is generic. */
  function phraseError(e: unknown, provider: SyncProvider): string {
    const code = errorCode(e);
    if (code === 'ERR_WRONG_PHRASE') return t('onboard.passphrase_wrong');
    if (
      code === 'ERR_VAULT_NOT_EMPTY' ||
      code === 'ERR_FOLDER_UNAVAILABLE' ||
      code === 'ERR_NOT_SYNC_FOLDER'
    ) {
      return connectErrorMessage(e, provider, true);
    }
    return t('onboard.error_fallback');
  }

  async function submitPhrase(provider: SyncProvider, sessionId: string) {
    if (busy) return;
    setAttempt((n) => n + 1);
    if (phraseWordCount(phrase) !== PHRASE_WORD_COUNT) {
      setError(t('onboard.passphrase_wrong'));
      return;
    }
    setError(null);
    setBusy(true);
    try {
      await sync.onboardValidatePhrase(sessionId, normalizePhrase(phrase));
      setStep({ kind: 'password', provider, sessionId });
    } catch (e) {
      setError(phraseError(e, provider));
    } finally {
      setBusy(false);
    }
  }

  async function submitPassword(provider: SyncProvider, sessionId: string) {
    if (busy) return;
    setAttempt((n) => n + 1);
    if (password.length < MIN_PASSWORD_LEN) {
      setError(t('mobile.password_too_short', { count: MIN_PASSWORD_LEN }));
      return;
    }
    if (password !== confirm) {
      setError(t('set_password.mismatch'));
      return;
    }
    setError(null);
    setBusy(true);
    // The call uses the session: the unmount that follows a success (the root
    // guard replaces this route) must not cancel it. A failure hands it back.
    session.current = null;
    try {
      await sync.onboardComplete(sessionId, normalizePhrase(phrase), password);
    } catch (e) {
      session.current = sessionId;
      if (unmounted.current) return dropSession();
      const code = errorCode(e);
      setPassword('');
      setConfirm('');
      if (code === 'ERR_WRONG_PHRASE') {
        setStep({ kind: 'phrase', provider, sessionId });
        setError(t('onboard.passphrase_wrong'));
      } else if (code === 'ERR_FORMAT') {
        setError(t('mobile.password_too_short', { count: MIN_PASSWORD_LEN }));
      } else {
        setError(phraseError(e, provider));
      }
      setBusy(false);
    }
  }

  // A step with a field: the title at the top, the spinner beside it.
  const title = (
    <View style={styles.titleRow}>
      <Title type="screenTitle" style={styles.title}>
        {t('onboard.title')}
      </Title>
      {/* Its room is always there: the title must not wrap again when it shows. */}
      <View style={styles.spinner}>{spinner ? <Spinner /> : null}</View>
    </View>
  );

  let body: ReactNode;
  switch (step.kind) {
    case 'choose_provider':
      body = (
        <>
          <BrandHeader title={t('onboard.title')} subtitle={t('mobile.onboard.choose_provider')} />
          <Card>
            <ListRow
              testID="onboard-provider-gdrive"
              symbol={PROVIDER_SYMBOL.gdrive}
              label={providerName('gdrive')}
              onPress={() => void start('gdrive')}
            />
            <ListRow
              testID="onboard-provider-icloud"
              symbol={PROVIDER_SYMBOL.icloud}
              label={providerName('icloud')}
              onPress={() => void start('icloud')}
            />
          </Card>
          <FormError message={step.error} />
        </>
      );
      break;
    case 'connecting':
      body = (
        <>
          <BrandHeader
            title={t('onboard.title')}
            subtitle={
              step.provider === 'icloud'
                ? t('mobile.onboard.icloud_opening')
                : t('onboarding.drive.progress.exchanging_token')
            }
          />
          <FadeIn visible={spinner} />
        </>
      );
      break;
    case 'no_cloud_vault':
      body = (
        <>
          <BrandHeader
            title={t('onboard.title')}
            subtitleTestID="onboard-no-vault"
            subtitle={
              step.provider === 'icloud'
                ? t('mobile.onboard.icloud_no_cloud_vault')
                : t('mobile.onboard.no_cloud_vault')
            }
          />
          <ActionButton
            size="lg"
            testID="onboard-create"
            label={t('mobile.create_vault')}
            onPress={leave}
          />
        </>
      );
      break;
    case 'phrase': {
      const { provider, sessionId } = step;
      body = (
        <>
          {title}
          <Text style={styles.body}>{t('onboard.body', { provider: providerName(provider) })}</Text>
          <FormCard>
            <RecoveryPhraseInput
              testID="onboard-phrase-input"
              disabled={busy}
              value={phrase}
              onChangeText={setPhrase}
              autoFocus
              onSubmitEditing={() => void submitPhrase(provider, sessionId)}
            />
            <ActionButton
              testID="onboard-phrase-next"
              size="lg"
              label={t('onboard.continue')}
              disabled={busy}
              onPress={() => void submitPhrase(provider, sessionId)}
            />
            <FormError message={error} attempt={attempt} />
          </FormCard>
        </>
      );
      break;
    }
    case 'password': {
      const { provider, sessionId } = step;
      body = (
        <>
          {title}
          <View>
            <Text style={styles.subtitle}>{t('onboard.set_password_title')}</Text>
            <Text style={styles.body}>{t('onboard.set_password_body')}</Text>
          </View>
          <FormCard>
            <PasswordInput
              testID="onboard-password"
              placeholder={t('set_password.password_label')}
              value={password}
              onChangeText={setPassword}
              autoFocus
            />
            <PasswordInput
              testID="onboard-password-confirm"
              placeholder={t('set_password.confirm_label')}
              value={confirm}
              onChangeText={setConfirm}
              onSubmitEditing={() => void submitPassword(provider, sessionId)}
            />
            <ActionButton
              testID="onboard-submit"
              size="lg"
              label={busy ? t('onboard.unlock_in_progress') : t('onboard.finish')}
              disabled={busy}
              onPress={() => void submitPassword(provider, sessionId)}
            />
            <FormError message={error} attempt={attempt} />
          </FormCard>
        </>
      );
      break;
    }
  }

  // Back from the password goes to the phrase (same session), from the phrase
  // or "no vault" to the provider choice; the choice itself leaves.
  let back: () => void;
  if (step.kind === 'password') {
    const { provider, sessionId } = step;
    back = () => {
      if (busy) return;
      setError(null);
      setPassword('');
      setConfirm('');
      setStep({ kind: 'phrase', provider, sessionId });
    };
  } else if (step.kind === 'phrase' || step.kind === 'no_cloud_vault') {
    back = chooseAgain;
  } else {
    back = leave;
  }

  return (
    <FormScreen>
      {/* Each step fades in; the first one comes with the push. */}
      <LayoutAnimationConfig skipEntering>
        <Animated.View key={step.kind} entering={FADE_IN}>
          <View style={styles.step}>{body}</View>
        </Animated.View>
      </LayoutAnimationConfig>
      <ActionButton
        testID="onboard-back"
        variant="ghost"
        label={t('onboard.back')}
        disabled={locked}
        onPress={back}
      />
    </FormScreen>
  );
}

const styles = StyleSheet.create((theme) => ({
  // As `FormScreen` spaces its own children.
  step: {
    gap: theme.space(4),
  },
  titleRow: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(3),
  },
  title: {
    flex: 1,
  },
  spinner: {
    width: theme.space(5),
  },
  subtitle: {
    ...theme.type.bodyStrong,
    color: theme.colors.fg,
  },
  body: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
}));
