import { useEffect, useRef, useState } from 'react';
import { Keyboard, Platform, Text } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { Device } from '@/modules/memlore-core';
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
import { Card } from '@/src/components/ui/Card';
import { FormCard } from '@/src/components/ui/FormCard';
import { ListRow } from '@/src/components/ui/ListRow';
import { NoticeBox } from '@/src/components/ui/NoticeBox';
import { Sheet } from '@/src/components/ui/Sheet';
import { useAccount } from '@/src/hooks/useAccount';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useRotationResume } from '@/src/hooks/useRotationResume';
import { t } from '@/src/i18n';
import { success, warning } from '@/src/lib/haptics';

/** As much of a device's id as tells two of the same name apart. */
const ID_SHOWN = 8;

/** "ID 1a2b3c4d" and when it last synced: a device writes its own name, so the name is not enough. */
export function deviceIdentity(device: Device, now: number): string {
  return `${t('mobile.account.device_id', { id: device.id.slice(0, ID_SHOWN) })}\n${lastSeenLabel(device, now)}`;
}

/** "Last synced 5 minutes ago", or that the device never did. */
export function lastSeenLabel(device: Device, now: number): string {
  if (device.lastSeenMs <= 0) return t('mobile.account.device_never_seen');
  return t('settings:security.devices.last_seen', { relative: ago(now - device.lastSeenMs) });
}

/** The same steps as the Sync panel's "Last sync". */
function ago(ms: number): string {
  const minutes = Math.floor(ms / 60_000);
  if (minutes < 1) return t('settings:security.devices.relative.just_now');
  if (minutes < 60) return t('settings:security.devices.relative.minutes_ago', { count: minutes });
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return t('settings:security.devices.relative.hours_ago', { count: hours });
  return t('settings:security.devices.relative.days_ago', { count: Math.floor(hours / 24) });
}

/**
 * Cuts `device` off with new keys for the vault, which every other device then needs the
 * recovery phrase for; open while `device` is not null. The phrase is the confirmation: nothing
 * else is typed to confirm. When the key change is left half done, or another one is, the sheet
 * that finishes it opens in its place. The phrase and the password live only in this sheet's
 * state, are cleared whenever it is hidden and are never logged.
 *
 * Mount it outside any ScrollView (see `PasswordSheet`).
 */
export function RevokeDeviceSheet(props: { device: Device | null; onClose: () => void }) {
  const visible = props.device !== null;
  const account = useAccount();
  const resume = useRotationResume();
  const [phrase, setPhrase] = useState('');
  const [password, setPassword] = useState('');
  const [error, setError] = useState<string | null>(null);
  // Of submits: an error that stays the same is spoken again.
  const [attempt, setAttempt] = useState(0);
  const [busy, setBusy] = useState(false);
  const spinner = useDelayed(busy);
  // It stays on the sheet while that fades away.
  const shown = useRef(props.device);
  if (props.device) shown.current = props.device;
  const device = shown.current;
  // The key change is not finished: the sheet for that comes once this one has gone.
  const resumeNext = useRef(false);

  // One place that forgets the values: whenever the sheet is not shown.
  useEffect(() => {
    if (visible) return;
    setPhrase('');
    setPassword('');
    setError(null);
    setBusy(false);
  }, [visible]);

  function close() {
    if (!busy) props.onClose();
  }

  function dismissed() {
    if (!resumeNext.current) return;
    resumeNext.current = false;
    resume.show();
  }

  // Read-only while the call runs: what was sent is what was typed at the tap.
  const unlessBusy = (set: (text: string) => void) => (text: string) => {
    if (!busy) set(text);
  };

  async function submit() {
    if (busy || !device) return;
    setAttempt((n) => n + 1);
    if (phraseWordCount(phrase) !== PHRASE_WORD_COUNT) {
      setError(t('mobile.account.phrase_incomplete'));
      return;
    }
    if (password.length === 0) {
      setError(t('mobile.account.current_required'));
      return;
    }
    // The tap shows at once: the button disables now, the call runs after.
    setError(null);
    setBusy(true);
    // It can take minutes, and the keyboard covers what says so on a small phone.
    Keyboard.dismiss();
    const result = await account.revoke(device.id, password, normalizePhrase(phrase));
    setBusy(false);
    if (result.ok) {
      success();
      props.onClose();
      return;
    }
    // The lock screen is up.
    if (result.error === 'locked') return;
    // Whatever the error was, only finishing that key change helps now.
    if (result.error === 'rotation_pending' || result.rotation === 'pending') {
      resumeNext.current = true;
      props.onClose();
      if (Platform.OS !== 'ios') dismissed();
      return;
    }
    switch (result.error) {
      case 'not_found':
        // Already off the list, so no key changed: closing here would look like a revoke that
        // worked. The list is read again under the sheet.
        void account.refreshDevices();
        warning();
        setError(t('mobile.account.revoke_not_listed'));
        return;
      case 'busy':
      case 'sync_busy':
        // Nothing wrong with what was typed: it stays for the next try.
        setError(t('mobile.account.sync_busy'));
        return;
      case 'wrong_password':
        warning();
        setError(t('editor:second_lock_prompt.error_incorrect'));
        break;
      case 'wrong_phrase':
      case 'invalid_input':
        // The word count is checked above: what is left of `invalid_input` is a mistyped word.
        warning();
        setError(t('onboard.passphrase_wrong'));
        break;
      case 'failed':
        setError(
          result.rotation === 'none'
            ? t('settings:security.revoke.error_fallback')
            : t('mobile.account.rotation_unknown'),
        );
        break;
      default:
        setError(errorMessage(result.error));
    }
    // The password is retyped from scratch; the phrase stays for a retry.
    setPassword('');
  }

  return (
    <Sheet
      testID="revoke-device-sheet"
      visible={visible}
      title={t('settings:security.revoke.modal_title')}
      left={{
        label: t('common:confirm_dialog.cancel'),
        onPress: close,
        testID: 'revoke-cancel',
        disabled: busy,
      }}
      spinner={spinner}
      onClose={close}
      onDismissed={dismissed}
      locked
      tall
    >
      {device ? (
        <Card>
          {/* More than the name: a device writes its own, so two can look alike. */}
          <ListRow
            symbol="laptopcomputer.and.iphone"
            named
            label={device.name}
            hint={deviceIdentity(device, Date.now())}
          />
        </Card>
      ) : null}
      <NoticeBox
        tone="danger"
        text={`${t('settings:security.revoke.warning')}\n\n${t('settings:security.revoke.warning_repair')}`}
      />
      <FormCard>
        {/* No autofocus: the form would scroll the device and the warning away. */}
        <RecoveryPhraseInput
          testID="revoke-phrase-input"
          active={visible}
          disabled={busy}
          value={phrase}
          onChangeText={unlessBusy(setPhrase)}
        />
        <PasswordInput
          testID="revoke-password"
          placeholder={t('settings:security.revoke.password_placeholder')}
          value={password}
          onChangeText={unlessBusy(setPassword)}
          onSubmitEditing={() => void submit()}
        />
        <ActionButton
          testID="revoke-submit"
          variant="danger"
          size="lg"
          label={t('settings:security.revoke.revoke')}
          disabled={busy}
          onPress={() => void submit()}
        />
        {busy ? <Text style={styles.keepOpen}>{t('mobile.account.keep_open')}</Text> : null}
        <FormError message={error} attempt={attempt} />
      </FormCard>
    </Sheet>
  );
}

const styles = StyleSheet.create((theme) => ({
  keepOpen: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
}));
