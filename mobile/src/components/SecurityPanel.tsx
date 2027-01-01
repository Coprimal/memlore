import { useRef, useState } from 'react';
import { Alert, Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { AutoLockSeconds, BiometricKind } from '@/modules/memlore-core';
import { ActionButton } from '@/src/components/ActionButton';
import { ErrorText, errorMessage } from '@/src/components/ErrorText';
import { PasswordSheet } from '@/src/components/PasswordSheet';
import { ResetPhraseSheet } from '@/src/components/ResetPhraseSheet';
import { RotateKeysSheet } from '@/src/components/RotateKeysSheet';
import { Card } from '@/src/components/ui/Card';
import { CardSection } from '@/src/components/ui/CardSection';
import { ClaySwitch } from '@/src/components/ui/ClaySwitch';
import { Disc } from '@/src/components/ui/Disc';
import { ListRow } from '@/src/components/ui/ListRow';
import { PillGroup } from '@/src/components/ui/PillGroup';
import { SectionHeader } from '@/src/components/ui/SectionHeader';
import { Spinner } from '@/src/components/ui/Spinner';
import { useAccount } from '@/src/hooks/useAccount';
import { useCloudConnected } from '@/src/hooks/useCloudConnected';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useRotationResume } from '@/src/hooks/useRotationResume';
import { useSync } from '@/src/hooks/useSync';
import { errorCode, type useVault } from '@/src/hooks/useVault';
import { type AuthKey, t } from '@/src/i18n';
import { offerBiometricAgain } from '@/src/lib/biometricOffer';
import { MIN_PASSWORD_LEN } from '@/src/lib/password';

type Vault = ReturnType<typeof useVault>;

/** In full, for VoiceOver: the control shows "Now", "5m". */
const AUTO_LOCK_OPTIONS: readonly { seconds: AutoLockSeconds; spoken: AuthKey }[] = [
  { seconds: 0, spoken: 'mobile.auto_lock_0' },
  { seconds: 60, spoken: 'mobile.auto_lock_60' },
  { seconds: 300, spoken: 'mobile.auto_lock_300' },
  { seconds: 900, spoken: 'mobile.auto_lock_900' },
];

/** The product name, never translated. */
export function biometricName(kind: BiometricKind): string {
  return kind === 'touchID' ? 'Touch ID' : 'Face ID';
}

/**
 * Face ID/Touch ID, the auto-lock interval, the password change and, with a cloud connected, new
 * keys and a new recovery phrase. Rendered in the Settings tab, behind the unlocked guard, so a
 * lock unmounts it.
 */
export function SecurityPanel({ vault }: { vault: Vault }) {
  const account = useAccount();
  const rotationResume = useRotationResume();
  const connected = useCloudConnected();
  const [changing, setChanging] = useState(false);
  const [keySheet, setKeySheet] = useState<'rotate' | 'reset' | null>(null);

  /** An unfinished key change comes first: its sheet opens instead. */
  function openKeySheet(sheet: 'rotate' | 'reset') {
    if (account.pendingRotation !== null) rotationResume.show();
    else setKeySheet(sheet);
  }

  /** Undefined closes the sheet; a string stays in it as the error. */
  async function changePassword(next: string, current: string): Promise<string | undefined> {
    const result = await vault.changePassword(current, next);
    if (result.ok) return undefined;
    // Not run (another call was) or the vault locked, which takes this panel away: the sheet
    // must not close as it does after a change.
    if (result.error === null) return t('mobile.error');
    // The hook gave the haptic: a string, not `false`, so the sheet adds none.
    if (result.error === 'wrong_password') return t('editor:second_lock_prompt.error_incorrect');
    return errorMessage(result.error) ?? undefined;
  }

  function closeSheet() {
    setChanging(false);
    // The panel under the sheet shows the same error state.
    vault.clearError();
  }

  return (
    <View>
      <SectionHeader title={t('mobile.security')} symbol="lock.fill" />
      <View style={styles.stack}>
        <Card>
          <BiometricRow vault={vault} />
          <CardSection
            afterRow
            title={t('mobile.auto_lock_title')}
            body={t('mobile.auto_lock_description')}
          >
            <PillGroup
              label={t('mobile.auto_lock_title')}
              options={AUTO_LOCK_OPTIONS.map(({ seconds, spoken }) => ({
                value: seconds,
                label:
                  seconds === 0
                    ? t('mobile.auto_lock_now')
                    : t('settings:security.second_lock.auto_lock_minutes', { count: seconds / 60 }),
                spoken: t(spoken),
                testID: `auto-lock-${seconds}`,
              }))}
              selected={vault.autoLockSeconds}
              disabled={vault.busy}
              onSelect={(seconds) => void vault.setAutoLockSeconds(seconds)}
            />
          </CardSection>
          <ListRow
            testID="change-password"
            symbol="lock"
            label={t('settings:security.password.title')}
            hint={t('settings:security.password.hint')}
            onPress={() => setChanging(true)}
          />
          <ListRow
            testID="rotate-keys"
            symbol="key"
            // The hue of this card's other rows.
            hue="blue"
            label={t('settings:security.rotate.modal_title')}
            hint={t('mobile.account.rotate_row_hint')}
            disabled={connected !== true}
            onPress={() => openKeySheet('rotate')}
          />
          <ListRow
            testID="reset-phrase"
            symbol="list.number"
            hue="blue"
            label={t('settings:security.reset.confirm')}
            hint={t('mobile.account.reset_row_hint')}
            disabled={connected !== true}
            onPress={() => openKeySheet('reset')}
          />
          {connected === false ? (
            <CardSection
              testID="account-needs-sync"
              afterRow
              body={t('mobile.account.needs_sync')}
            />
          ) : null}
        </Card>
        {/* While the sheet is open, it shows the error. */}
        <ErrorText message={changing ? null : errorMessage(vault.error)} />
      </View>
      <PasswordSheet
        visible={changing}
        title={t('settings:security.password.title')}
        description={t('settings:security.password.sync_note')}
        currentPlaceholder={t('settings:security.password.current_placeholder')}
        placeholder={t('settings:security.password.new_placeholder', { count: MIN_PASSWORD_LEN })}
        confirmPlaceholder={t('settings:security.password.confirm_placeholder')}
        submitLabel={t('settings:security.password.update')}
        minLength={MIN_PASSWORD_LEN}
        tooShortMessage={t('settings:security.password.min_length', { count: MIN_PASSWORD_LEN })}
        mismatchMessage={t('settings:security.password.mismatch')}
        currentRequiredMessage={t('mobile.account.current_required')}
        onSubmit={changePassword}
        onClose={closeSheet}
        // Once the sheet has gone: an alert raised over it would leave with it.
        onDismissed={() => offerBiometricAgain(vault)}
      />
      <RotateKeysSheet visible={keySheet === 'rotate'} onClose={() => setKeySheet(null)} />
      <ResetPhraseSheet visible={keySheet === 'reset'} onClose={() => setKeySheet(null)} />
    </View>
  );
}

/**
 * Deletes this phone's vault: a confirmation that says everything on this
 * phone goes, with the entries Drive does not hold yet (or that nothing is
 * synced), then the password. On success the app shows the first-launch
 * screen (`useSync().deleteVault`). The last thing on the Settings tab.
 */
export function DeleteVaultButton() {
  const sync = useSync();
  const [sheetOpen, setSheetOpen] = useState(false);
  // The confirmation's text, also the password sheet's warning.
  const [warning, setWarning] = useState(() => t('mobile.delete_vault.body'));
  // A second tap while Drive is read must not stack a second confirmation.
  const confirming = useRef(false);

  /**
   * The body, plus what sync has not saved; the body alone if Drive cannot be read. Null when
   * the vault has locked meanwhile: the lock screen shows, and nothing may open over it.
   */
  async function readWarning(): Promise<string | null> {
    const body = t('mobile.delete_vault.body');
    try {
      const drive = await sync.driveStatus();
      if (!drive.connected) return `${body}\n\n${t('mobile.delete_vault.not_synced')}`;
      const count = drive.pendingCount;
      return count > 0 ? `${body}\n\n${t('mobile.delete_vault.pending', { count })}` : body;
    } catch (e) {
      return errorCode(e) === 'ERR_LOCKED' ? null : body;
    }
  }

  async function confirm() {
    if (confirming.current) return;
    confirming.current = true;
    const text = await readWarning();
    confirming.current = false;
    if (text === null) return;
    setWarning(text);
    Alert.alert(t('mobile.delete_vault.title'), text, [
      { text: t('common:confirm_dialog.cancel'), style: 'cancel' },
      {
        text: t('mobile.delete_vault.confirm'),
        style: 'destructive',
        onPress: () => setSheetOpen(true),
      },
    ]);
  }

  return (
    <>
      <ActionButton
        testID="delete-vault"
        label={t('mobile.delete_vault.row')}
        variant="danger"
        size="lg"
        symbol="trash"
        onPress={() => void confirm()}
      />
      <PasswordSheet
        visible={sheetOpen}
        title={t('mobile.delete_vault.sheet_title')}
        description={t('mobile.delete_vault.sheet_description')}
        warning={warning}
        destructive
        placeholder={t('lock.password_placeholder')}
        submitLabel={t('mobile.delete_vault.submit')}
        onSubmit={(password) => sync.deleteVault(password)}
        onClose={() => setSheetOpen(false)}
      />
    </>
  );
}

function BiometricRow({ vault }: { vault: Vault }) {
  // The switch moves at once; it settles on the stored state once the call
  // ends, so a cancel or a failure flips it back.
  const [optimistic, setOptimistic] = useState<boolean | null>(null);
  const { available, kind, enabled } = vault.biometric;
  const name = biometricName(kind);
  const spinner = useDelayed(vault.busy && optimistic !== null);

  async function toggle(next: boolean) {
    if (vault.busy) return;
    setOptimistic(next);
    try {
      await (next ? vault.enableBiometric() : vault.disableBiometric());
    } finally {
      setOptimistic(null);
    }
  }

  if (!available) {
    return (
      <View testID="biometric-row" accessible style={styles.note}>
        <Disc symbol="faceid" />
        <Text style={styles.reason}>
          {kind === 'none'
            ? t('mobile.biometric_unavailable')
            : t('mobile.biometric_not_enrolled', { kind: name })}
        </Text>
      </View>
    );
  }

  return (
    <ListRow
      testID="biometric-row"
      symbol={kind === 'touchID' ? 'touchid' : 'faceid'}
      label={t('mobile.unlock_with_biometric', { kind: name })}
      trailing={
        <>
          {spinner ? <Spinner /> : null}
          <ClaySwitch
            testID="biometric-switch"
            accessibilityLabel={t('mobile.unlock_with_biometric', { kind: name })}
            value={optimistic ?? enabled}
            disabled={vault.busy}
            onValueChange={(next) => void toggle(next)}
          />
        </>
      }
    />
  );
}

const styles = StyleSheet.create((theme) => ({
  // The card, then an error under it.
  stack: {
    gap: theme.space(3),
  },
  // The card's first row when there is no Face ID to switch (`ListRow`'s height).
  note: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(3),
    minHeight: theme.layout.row,
    paddingVertical: theme.space(2.5),
    paddingHorizontal: theme.layout.card,
  },
  reason: {
    flex: 1,
    ...theme.type.label,
    top: theme.textDrop.md,
    color: theme.colors.fgSecondary,
  },
}));
