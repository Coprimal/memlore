import { useState } from 'react';
import { Alert, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { RelockMinutes } from '@/modules/memlore-core';
import { ActionButton } from '@/src/components/ActionButton';
import { ErrorText } from '@/src/components/ErrorText';
import {
  MIN_LOCK_PASSWORD_LEN,
  PasswordSheet,
  type PasswordSheetProps,
} from '@/src/components/PasswordSheet';
import { SPOKEN_MINUTES } from '@/src/components/SecondLockPanel';
import { Card } from '@/src/components/ui/Card';
import { CardSection } from '@/src/components/ui/CardSection';
import { PillGroup } from '@/src/components/ui/PillGroup';
import { SectionHeader } from '@/src/components/ui/SectionHeader';
import { type LockSession, useLockSession } from '@/src/hooks/useLockSession';
import { errorCode } from '@/src/hooks/useVault';
import { t } from '@/src/i18n';

/** 1 / 5 / 15 / 30 minutes, then never (0); the stored default is 5. */
const CLOSE_OPTIONS: readonly RelockMinutes[] = [1, 5, 15, 30, 0];

type SheetMode = 'open' | 'change';

/**
 * Settings > Invisible lock: open (or silently create) a vault, close it,
 * change its password, remove empty vaults and the auto-close interval. Every
 * refusal shows the same generic text: the UI never tells whether a vault
 * existed. Rendered in the Settings tab, under the lock session provider.
 */
export function InvisibleVaultPanel() {
  const session = useLockSession();
  const [sheet, setSheet] = useState<SheetMode | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  /** Runs a call; any refusal shows only the generic text (ERR_LOCKED: the lock screen). */
  async function run(action: () => Promise<void>) {
    setError(null);
    try {
      await action();
    } catch (e) {
      if (errorCode(e) !== 'ERR_LOCKED') {
        setError(t('editor:entry_context.invisible_mark_error'));
      }
    }
  }

  async function closeVault() {
    if (busy) return;
    setBusy(true);
    try {
      await session.closeVault();
    } finally {
      setBusy(false);
    }
  }

  function confirmRemoveEmpty() {
    Alert.alert(
      t('settings:security.invisible_lock.remove_empty_confirm_title'),
      t('settings:security.invisible_lock.remove_empty_confirm_body'),
      [
        { text: t('settings:security.invisible_lock.cancel'), style: 'cancel' },
        {
          text: t('settings:security.invisible_lock.remove_empty_confirm'),
          style: 'destructive',
          onPress: () => void removeEmpty(),
        },
      ],
    );
  }

  async function removeEmpty() {
    if (busy) return;
    setBusy(true);
    try {
      await run(() => session.removeEmptyVaults());
    } finally {
      setBusy(false);
    }
  }

  if (!session.loaded) {
    return (
      <View testID="invisible-vault-panel">
        <SectionHeader
          title={t('settings:security.invisible_lock.title')}
          symbol="eye.slash.fill"
        />
        <Card>
          <View style={styles.placeholder} />
        </Card>
      </View>
    );
  }

  return (
    <View testID="invisible-vault-panel">
      <SectionHeader title={t('settings:security.invisible_lock.title')} symbol="eye.slash.fill" />
      <View style={styles.stack}>
        <Card>
          <CardSection
            first
            body={t('settings:security.invisible_lock.description')}
            warning={t('settings:security.invisible_lock.no_recovery_warning')}
          >
            {session.vaultOpen ? (
              <ActionButton
                testID="invisible-vault-close"
                variant="secondary"
                label={t('nav:sidebar.lock_invisible')}
                disabled={busy}
                onPress={() => void closeVault()}
              />
            ) : null}
          </CardSection>
          {session.vaultOpen ? (
            <CardSection
              title={t('settings:security.invisible_lock.change_title')}
              body={t('settings:security.invisible_lock.change_description')}
            >
              <ActionButton
                testID="invisible-vault-change"
                variant="secondary"
                label={t('settings:security.invisible_lock.change_button')}
                onPress={() => setSheet('change')}
              />
            </CardSection>
          ) : (
            <CardSection body={t('settings:security.invisible_lock.open_description')}>
              <ActionButton
                testID="invisible-vault-open"
                variant="secondary"
                label={t('settings:security.invisible_lock.open_title')}
                onPress={() => setSheet('open')}
              />
            </CardSection>
          )}
          <CardSection
            title={t('settings:security.invisible_lock.auto_lock_title')}
            body={t('settings:security.invisible_lock.auto_lock_description')}
          >
            <PillGroup
              label={t('settings:security.invisible_lock.auto_lock_title')}
              options={CLOSE_OPTIONS.map((minutes) => {
                const spoken = SPOKEN_MINUTES[minutes];
                return {
                  value: minutes,
                  label:
                    minutes === 0
                      ? t('settings:security.second_lock.auto_lock_never')
                      : t('settings:security.second_lock.auto_lock_minutes', { count: minutes }),
                  spoken: spoken && t(spoken),
                  testID: `invisible-vault-minutes-${minutes}`,
                };
              })}
              selected={session.invisibleAutoLockMinutes}
              onSelect={(minutes) => {
                if (minutes === session.invisibleAutoLockMinutes) return;
                void run(() => session.setInvisibleAutoLockMinutes(minutes));
              }}
            />
          </CardSection>
          <CardSection
            title={t('settings:security.invisible_lock.remove_empty_title')}
            body={t('settings:security.invisible_lock.remove_empty_description')}
          >
            <ActionButton
              testID="invisible-vault-remove-empty"
              variant="caution"
              symbol="trash"
              label={t('settings:security.invisible_lock.remove_empty_button')}
              disabled={busy}
              onPress={confirmRemoveEmpty}
            />
          </CardSection>
        </Card>
        <ErrorText message={error} />
      </View>
      <PasswordSheet
        visible={sheet !== null}
        onClose={() => setSheet(null)}
        {...sheetProps(sheet, session)}
      />
    </View>
  );
}

/**
 * The sheet's text and call for each flow (visible and onClose come from the
 * panel). Both show the generic text for any refusal: a wrong current
 * password is ERR_IO, never ERR_WRONG_PASSWORD.
 */
function sheetProps(
  mode: SheetMode | null,
  session: LockSession,
): Omit<PasswordSheetProps, 'visible' | 'onClose'> {
  const failedMessage = t('editor:entry_context.invisible_mark_error');
  switch (mode) {
    case 'change':
      return {
        title: t('settings:security.invisible_lock.change_modal_title'),
        description: t('settings:security.invisible_lock.change_modal_description'),
        warning: t('settings:security.invisible_lock.change_description'),
        currentPlaceholder: t('settings:security.invisible_lock.current_placeholder'),
        placeholder: t('settings:security.invisible_lock.new_placeholder', {
          count: MIN_LOCK_PASSWORD_LEN,
        }),
        confirmPlaceholder: t('settings:security.invisible_lock.confirm_placeholder'),
        submitLabel: t('settings:security.invisible_lock.password_save'),
        failedMessage,
        onSubmit: (password, current) => session.changeVaultPassword(current, password),
      };
    case 'open':
    case null:
      // null: the sheet is hidden; any text keeps the props complete. Open
      // and create are one call with one answer: nothing here tells them apart.
      return {
        title: t('settings:security.invisible_lock.open_title'),
        description: t('settings:security.invisible_lock.open_description'),
        placeholder: t('settings:security.invisible_lock.open_placeholder'),
        submitLabel: t('settings:security.invisible_lock.open_button'),
        failedMessage,
        onSubmit: (password) => session.openVault(password),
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
