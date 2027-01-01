import { useRef, useState } from 'react';
import { View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { RelockMinutes } from '@/modules/memlore-core';
import { ActionButton } from '@/src/components/ActionButton';
import { ErrorText } from '@/src/components/ErrorText';
import {
  MIN_LOCK_PASSWORD_LEN,
  PasswordSheet,
  type PasswordSheetProps,
} from '@/src/components/PasswordSheet';
import { Card } from '@/src/components/ui/Card';
import { CardSection } from '@/src/components/ui/CardSection';
import { ClaySwitch } from '@/src/components/ui/ClaySwitch';
import { ListRow } from '@/src/components/ui/ListRow';
import { PillGroup } from '@/src/components/ui/PillGroup';
import { SectionHeader } from '@/src/components/ui/SectionHeader';
import { type LockSession, useLockSession } from '@/src/hooks/useLockSession';
import { errorCode } from '@/src/hooks/useVault';
import { type AuthKey, t } from '@/src/i18n';

/** 1 / 5 / 15 / 30 minutes, then never (0); the stored default is 5. */
const RELOCK_OPTIONS: readonly RelockMinutes[] = [1, 5, 15, 30, 0];

/** In full, for VoiceOver: the control shows "5m". */
export const SPOKEN_MINUTES: Partial<Record<RelockMinutes, AuthKey>> = {
  1: 'mobile.auto_lock_60',
  5: 'mobile.auto_lock_300',
  15: 'mobile.auto_lock_900',
  30: 'mobile.auto_lock_1800',
};

type SheetMode = 'set' | 'change' | 'disable' | 'reveal';

/**
 * Settings > Second lock: set the password, or (once set) reveal / lock now,
 * show existence, the auto re-lock interval, change and disable. Rendered in
 * the Settings tab, under the lock session provider.
 */
export function SecondLockPanel() {
  const session = useLockSession();
  const [sheet, setSheet] = useState<SheetMode | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [locking, setLocking] = useState(false);
  // A setting refused with ERR_SECOND_LOCK_REQUIRED, run again after a reveal.
  const retry = useRef<(() => Promise<void>) | null>(null);
  // What the sheet is, or last was: it keeps its text and fields while it slides away.
  const lastSheet = useRef<SheetMode>('reveal');
  if (sheet !== null) lastSheet.current = sheet;

  /**
   * Runs a setting change (shown at once by the hook). Needing the reveal
   * opens the reveal sheet and retries after it; other failures show `failed`.
   */
  async function change(action: () => Promise<void>, failed: string) {
    setError(null);
    try {
      await action();
    } catch (e) {
      const code = errorCode(e);
      if (code === 'ERR_SECOND_LOCK_REQUIRED') {
        retry.current = async () => {
          try {
            await action();
          } catch {
            setError(failed);
          }
        };
        setSheet('reveal');
      } else if (code !== 'ERR_LOCKED') {
        setError(failed);
      }
    }
  }

  async function lockNow() {
    if (locking) return;
    setLocking(true);
    try {
      await session.lockNow();
    } finally {
      setLocking(false);
    }
  }

  function closeSheet() {
    retry.current = null;
    setSheet(null);
  }

  if (!session.loaded) {
    return (
      <View testID="second-lock-panel">
        <SectionHeader title={t('settings:security.tabs.second_lock')} symbol="lock.shield.fill" />
        <Card>
          {session.failed ? (
            <CardSection first>
              <ErrorText message={t('mobile.error')} />
              <ActionButton
                testID="second-lock-retry"
                variant="secondary"
                label={t('mobile.retry')}
                onPress={session.retry}
              />
            </CardSection>
          ) : (
            <View style={styles.placeholder} />
          )}
        </Card>
      </View>
    );
  }

  return (
    <View testID="second-lock-panel">
      <SectionHeader title={t('settings:security.tabs.second_lock')} symbol="lock.shield.fill" />
      <View style={styles.stack}>
        <Card>
          {session.enabled ? (
            <EnabledControls
              session={session}
              locking={locking}
              onLockNow={() => void lockNow()}
              onSheet={setSheet}
              onChange={(action, failed) => void change(action, failed)}
            />
          ) : (
            <CardSection
              first
              body={t('settings:security.second_lock.description')}
              warning={t('settings:security.second_lock.no_recovery_warning')}
            >
              <ActionButton
                testID="second-lock-set"
                variant="secondary"
                label={t('settings:security.second_lock.set_button')}
                onPress={() => setSheet('set')}
              />
            </CardSection>
          )}
        </Card>
        <ErrorText message={error} />
      </View>
      <PasswordSheet
        visible={sheet !== null}
        onClose={closeSheet}
        {...sheetProps(lastSheet.current, session, () => retry.current)}
      />
    </View>
  );
}

function EnabledControls(props: {
  session: LockSession;
  locking: boolean;
  onLockNow: () => void;
  onSheet: (mode: SheetMode) => void;
  onChange: (action: () => Promise<void>, failed: string) => void;
}) {
  const { session } = props;
  return (
    <>
      <CardSection first body={t('settings:security.second_lock.description')}>
        {session.revealed ? (
          <ActionButton
            testID="second-lock-lock-now"
            variant="secondary"
            label={t('mobile.second_lock_lock_now')}
            disabled={props.locking}
            onPress={props.onLockNow}
          />
        ) : (
          <ActionButton
            testID="second-lock-reveal"
            variant="secondary"
            label={t('nav:sidebar.unlock_second_lock')}
            onPress={() => props.onSheet('reveal')}
          />
        )}
      </CardSection>
      <ListRow
        label={t('settings:security.second_lock.show_existence_title')}
        hint={t('settings:security.second_lock.show_existence_hint')}
        trailing={
          <ClaySwitch
            testID="second-lock-existence-toggle"
            accessibilityLabel={t('settings:security.second_lock.show_existence_title')}
            value={session.showExistence}
            onValueChange={(next) =>
              props.onChange(
                () => session.setShowExistence(next),
                t('settings:security.second_lock.visibility_failed'),
              )
            }
          />
        }
      />
      <CardSection
        afterRow
        title={t('settings:security.second_lock.auto_lock_title')}
        body={t('settings:security.second_lock.auto_lock_hint')}
      >
        <PillGroup
          label={t('settings:security.second_lock.auto_lock_title')}
          options={RELOCK_OPTIONS.map((minutes) => {
            const spoken = SPOKEN_MINUTES[minutes];
            return {
              value: minutes,
              label:
                minutes === 0
                  ? t('settings:security.second_lock.auto_lock_never')
                  : t('settings:security.second_lock.auto_lock_minutes', { count: minutes }),
              spoken: spoken && t(spoken),
              testID: `second-lock-minutes-${minutes}`,
            };
          })}
          selected={session.autoLockMinutes}
          onSelect={(minutes) => {
            if (minutes === session.autoLockMinutes) return;
            props.onChange(
              () => session.setAutoLockMinutes(minutes),
              t('settings:security.second_lock.auto_lock_failed'),
            );
          }}
        />
      </CardSection>
      <CardSection
        title={t('settings:security.second_lock.password_title')}
        body={t('settings:security.second_lock.password_hint')}
      >
        <ActionButton
          testID="second-lock-change"
          variant="secondary"
          label={t('settings:security.second_lock.change_button')}
          onPress={() => props.onSheet('change')}
        />
      </CardSection>
      <CardSection
        title={t('settings:security.second_lock.disable_title')}
        body={t('settings:security.second_lock.disable_hint')}
      >
        <ActionButton
          testID="second-lock-disable"
          variant="caution"
          symbol="lock.open"
          label={t('settings:security.second_lock.disable_title')}
          onPress={() => props.onSheet('disable')}
        />
      </CardSection>
    </>
  );
}

/** The sheet's text and call for each flow (visible and onClose come from the panel). */
function sheetProps(
  mode: SheetMode,
  session: LockSession,
  takeRetry: () => (() => Promise<void>) | null,
): Omit<PasswordSheetProps, 'visible' | 'onClose'> {
  const count = MIN_LOCK_PASSWORD_LEN;
  switch (mode) {
    case 'set':
      return {
        title: t('settings:security.second_lock.set_button'),
        description: t('settings:security.second_lock.description'),
        warning: t('settings:security.second_lock.no_recovery_warning'),
        // Not the longer `new_placeholder`, which a narrow phone cuts: the title says which password.
        placeholder: t('settings:security.second_lock.change_new_placeholder', { count }),
        confirmPlaceholder: t('settings:security.second_lock.change_confirm_placeholder'),
        submitLabel: t('settings:security.second_lock.enable_button'),
        failedMessage: t('settings:security.second_lock.set_failed'),
        onSubmit: (password) => session.setPassword(password),
      };
    case 'change':
      return {
        title: t('settings:security.second_lock.change_button'),
        description: t('settings:security.second_lock.password_hint'),
        currentPlaceholder: t('settings:security.password.current_placeholder'),
        placeholder: t('settings:security.second_lock.change_new_placeholder', { count }),
        confirmPlaceholder: t('settings:security.second_lock.change_confirm_placeholder'),
        submitLabel: t('settings:security.second_lock.update_button'),
        failedMessage: t('settings:security.second_lock.change_failed'),
        onSubmit: (password, current) => session.changePassword(current, password),
      };
    case 'disable':
      return {
        title: t('settings:security.second_lock.disable_title'),
        description: t('settings:security.second_lock.disable_modal_description'),
        warning: t('settings:security.second_lock.disable_hint'),
        placeholder: t('editor:second_lock_prompt.password_placeholder'),
        submitLabel: t('settings:security.second_lock.disable_title'),
        failedMessage: t('settings:security.second_lock.disable_failed'),
        onSubmit: (password) => session.disable(password),
      };
    case 'reveal':
      return {
        title: t('nav:sidebar.unlock_second_lock'),
        description: t('nav:sidebar.unlock_second_lock_description'),
        placeholder: t('editor:second_lock_prompt.password_placeholder'),
        submitLabel: t('editor:second_lock_prompt.unlock'),
        onSubmit: async (password) => {
          if (!(await session.reveal(password))) return false;
          // The setting that needed the reveal runs again; the sheet closes now.
          void takeRetry()?.();
          return true;
        },
      };
  }
}

const styles = StyleSheet.create((theme) => ({
  // The card, then an error under it.
  stack: {
    gap: theme.space(3),
  },
  // The cheap stand-in until the lock state is read.
  placeholder: {
    height: theme.space(14),
  },
}));
