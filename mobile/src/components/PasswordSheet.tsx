import { useEffect, useState } from 'react';
import { Text } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { ActionButton } from '@/src/components/ActionButton';
import { FormError } from '@/src/components/FormScreen';
import { PasswordInput } from '@/src/components/PasswordInput';
import { FormCard } from '@/src/components/ui/FormCard';
import { NoticeBox } from '@/src/components/ui/NoticeBox';
import { Sheet } from '@/src/components/ui/Sheet';
import { useDelayed } from '@/src/hooks/useDelayed';
import { errorCode } from '@/src/hooks/useVault';
import { t } from '@/src/i18n';
import { warning } from '@/src/lib/haptics';

// Mirrors MIN_SECOND_LOCK_PASSWORD_LEN and MIN_INVISIBLE_PASSWORD_LEN in
// memlore-engine (ops/), which still validate it. Counted in code points.
export const MIN_LOCK_PASSWORD_LEN = 4;

export type PasswordSheetProps = {
  visible: boolean;
  title: string;
  description?: string;
  /** What to know first, in a notice: no recovery, what a disable clears. */
  warning?: string;
  /** What it does cannot be undone: the notice and the button are red. */
  destructive?: boolean;
  /** The main field: the password, or the new one when `currentPlaceholder` is set. */
  placeholder: string;
  /** Adds a first field for the current password (a change flow). */
  currentPlaceholder?: string;
  /** Adds a confirm field that must match the main one (a new password). */
  confirmPlaceholder?: string;
  submitLabel: string;
  /** The shortest main password, in code points; default `MIN_LOCK_PASSWORD_LEN`. */
  minLength?: number;
  /** Instead of the second lock's "too short", "mismatch" and "current required" texts. */
  tooShortMessage?: string;
  mismatchMessage?: string;
  currentRequiredMessage?: string;
  /**
   * Runs the call. Resolve `false`, or reject with ERR_WRONG_PASSWORD, for a
   * wrong password: the sheet stays open with an inline error. Resolve a string
   * to show it inline with no haptic (the caller gave its own). Anything else
   * that resolves closes it. `current` is '' without `currentPlaceholder`.
   */
  onSubmit: (password: string, current: string) => Promise<boolean | string | void>;
  /** Shown when the call rejects with an unexpected error; default `mobile.error`. */
  failedMessage?: string;
  /** Cancel or a successful submit; a tap beside the sheet does nothing. */
  onClose: () => void;
  /**
   * iOS only: the sheet is gone. A follow-up that hides an
   * outer Modal waits for this, or UIKit drops that dismissal mid-transition
   * and leaves a blank sheet on screen.
   */
  onDismissed?: () => void;
};

/**
 * A sheet asking for a password (second lock, invisible vault). The
 * values live only in this component's state and are cleared when it closes;
 * they are never logged.
 *
 * Mount it outside any ScrollView, or under one with keyboardShouldPersistTaps
 * "handled": the Modal is still a React child of it, and a "never" ancestor
 * takes the first tap on Submit/Cancel just to dismiss the keyboard.
 */
export function PasswordSheet(props: PasswordSheetProps) {
  const { visible } = props;
  const [password, setPassword] = useState('');
  const [current, setCurrent] = useState('');
  const [confirm, setConfirm] = useState('');
  const [error, setError] = useState<string | null>(null);
  // Of submits: an error that stays the same is spoken again.
  const [attempt, setAttempt] = useState(0);
  const [busy, setBusy] = useState(false);
  const spinner = useDelayed(busy);
  const minLength = props.minLength ?? MIN_LOCK_PASSWORD_LEN;
  const tooShort = () =>
    props.tooShortMessage ?? t('settings:security.second_lock.too_short', { count: minLength });

  // Read-only while the call runs. Not `editable`: that would drop the keyboard.
  const unlessBusy = (set: (text: string) => void) => (text: string) => {
    if (!busy) set(text);
  };

  // One place that forgets the values: whenever the sheet is not shown.
  useEffect(() => {
    if (visible) return;
    setPassword('');
    setCurrent('');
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
    if (props.currentPlaceholder !== undefined && current.length === 0) {
      setError(props.currentRequiredMessage ?? t('settings:security.second_lock.current_required'));
      return;
    }
    if ([...password].length < minLength) {
      setError(tooShort());
      return;
    }
    if (props.confirmPlaceholder !== undefined && password !== confirm) {
      setError(props.mismatchMessage ?? t('settings:security.second_lock.mismatch'));
      return;
    }
    // The click shows at once: the button disables now, the call runs after.
    setError(null);
    setBusy(true);
    let message: string | null = null;
    let wrong = false;
    try {
      const ok = await props.onSubmit(password, current);
      wrong = ok === false;
      if (typeof ok === 'string') message = ok;
    } catch (e) {
      const code = errorCode(e);
      if (code === 'ERR_WRONG_PASSWORD') {
        wrong = true;
      } else if (code === 'ERR_FORMAT') {
        message = tooShort();
      } else if (code !== 'ERR_LOCKED') {
        // ERR_LOCKED: the lock screen covers everything; just close.
        message = props.failedMessage ?? t('mobile.error');
      }
    }
    if (wrong) {
      message = t('editor:second_lock_prompt.error_incorrect');
      warning();
    }
    setBusy(false);
    if (message === null) {
      props.onClose();
      return;
    }
    setError(message);
    // A wrong password is retyped from scratch.
    setPassword('');
    setCurrent('');
    setConfirm('');
  }

  return (
    <Sheet
      testID="password-sheet"
      visible={visible}
      title={props.title}
      left={{
        label: t('editor:second_lock_prompt.cancel'),
        onPress: close,
        testID: 'password-sheet-cancel',
        disabled: busy,
      }}
      spinner={spinner}
      onClose={close}
      onDismissed={props.onDismissed}
      locked
      tall
    >
      {props.description ? <Text style={styles.description}>{props.description}</Text> : null}
      {props.warning ? (
        <NoticeBox tone={props.destructive ? 'danger' : 'warning'} text={props.warning} />
      ) : null}
      <FormCard>
        {props.currentPlaceholder !== undefined ? (
          <PasswordInput
            testID="password-sheet-current"
            placeholder={props.currentPlaceholder}
            value={current}
            onChangeText={unlessBusy(setCurrent)}
            autoFocus
          />
        ) : null}
        <PasswordInput
          testID="password-sheet-input"
          placeholder={props.placeholder}
          value={password}
          onChangeText={unlessBusy(setPassword)}
          autoFocus={props.currentPlaceholder === undefined}
          onSubmitEditing={props.confirmPlaceholder === undefined ? () => void submit() : undefined}
        />
        {props.confirmPlaceholder !== undefined ? (
          <PasswordInput
            testID="password-sheet-confirm"
            placeholder={props.confirmPlaceholder}
            value={confirm}
            onChangeText={unlessBusy(setConfirm)}
            onSubmitEditing={() => void submit()}
          />
        ) : null}
        <ActionButton
          testID="password-sheet-submit"
          variant={props.destructive ? 'danger' : 'primary'}
          size="lg"
          label={props.submitLabel}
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
