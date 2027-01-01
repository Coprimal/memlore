import type { SFSymbol } from 'expo-symbols';
import { type ReactNode, useEffect, useRef, useState } from 'react';
import { Alert, Linking, Text, useWindowDimensions, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { DriveStatus, SyncBlocked, SyncProgressEvent } from '@/modules/memlore-core';
import { ActionButton } from '@/src/components/ActionButton';
import { ErrorText } from '@/src/components/ErrorText';
import { RePairSheet } from '@/src/components/RePairSheet';
import { Card } from '@/src/components/ui/Card';
import { CardSection } from '@/src/components/ui/CardSection';
import { ListRow } from '@/src/components/ui/ListRow';
import { NoticeBox } from '@/src/components/ui/NoticeBox';
import { SectionHeader } from '@/src/components/ui/SectionHeader';
import { Spinner } from '@/src/components/ui/Spinner';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useRotationResume } from '@/src/hooks/useRotationResume';
import { isDriveNotConfigured, isSyncBusy, useSync } from '@/src/hooks/useSync';
import { useTheme } from '@/src/hooks/useTheme';
import { errorCode } from '@/src/hooks/useVault';
import { type TKey, t } from '@/src/i18n';
import { success } from '@/src/lib/haptics';

/** Where a Google account removes an app's access (decision 3: never revoked from here). */
const GOOGLE_PERMISSIONS_URL = 'https://myaccount.google.com/permissions';

/** How often "Last sync: 5 minutes ago" is recomputed. */
const CLOCK_TICK_MS = 30_000;

/** The cloud services this phone can connect (one at a time). */
export type SyncProvider = 'gdrive' | 'icloud';

/** The product name, never translated. */
export function providerName(provider: SyncProvider): string {
  return provider === 'icloud' ? 'iCloud Drive' : 'Google Drive';
}

/** No brand marks here: SF Symbols has none, so Google Drive gets a plain drive. */
export const PROVIDER_SYMBOL: Record<SyncProvider, SFSymbol> = {
  gdrive: 'externaldrive',
  icloud: 'icloud',
};

/** The connected provider; anything but iCloud is Google Drive on this phone. */
function connectedProvider(drive: DriveStatus): SyncProvider {
  return drive.provider === 'icloud' ? 'icloud' : 'gdrive';
}

type Action = 'connect' | 'connect_icloud' | 'disconnect' | 'sync';

/**
 * The message for a failed connect (Google sign-in or iCloud folder, Settings
 * and onboarding). The refusal (ERR_VAULT_NOT_EMPTY) says what to do instead;
 * an iCloud folder that cannot be used says which folder to choose.
 * `onboarding`: there is no vault and no Settings yet, so the refusal is another text.
 */
export function connectErrorMessage(
  e: unknown,
  provider: SyncProvider,
  onboarding = false,
): string {
  switch (errorCode(e)) {
    case 'ERR_VAULT_NOT_EMPTY':
      if (onboarding) {
        return t('mobile.onboard.vault_not_empty', { provider: providerName(provider) });
      }
      return provider === 'icloud'
        ? t('mobile.sync.icloud_vault_not_empty')
        : t('mobile.sync.vault_not_empty');
    case 'ERR_NOT_ICLOUD_FOLDER':
      return t('mobile.sync.icloud_not_icloud_folder');
    case 'ERR_NOT_SYNC_FOLDER':
      return t('mobile.sync.icloud_not_sync_folder');
    case 'ERR_FOLDER_UNAVAILABLE':
      return t('mobile.sync.icloud_folder_unavailable');
  }
  if (provider === 'gdrive' && isDriveNotConfigured(e)) return t('mobile.sync.not_configured');
  if (isSyncBusy(e)) return t('nav:sync.busy');
  return t('onboarding.drive.error_generic', { provider: providerName(provider) });
}

/**
 * Settings > Sync: connect Google Drive or iCloud Drive, then the account
 * (or the iCloud folder), last sync, pending entries and progress, "Sync
 * now", Disconnect and, for Google, the link to remove Memlore's access; a
 * blocked sync says why (re-pair with the phrase, restored elsewhere,
 * reconnect, choose the iCloud folder again, finish a key change). Rendered in the Settings tab,
 * behind the unlocked guard.
 */
export function SyncPanel() {
  const { theme } = useTheme();
  const { fontScale } = useWindowDimensions();
  const sync = useSync();
  const rotationResume = useRotationResume();
  const [drive, setDrive] = useState<DriveStatus | null>(null);
  const [loadFailed, setLoadFailed] = useState(false);
  const [action, setAction] = useState<Action | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [rePairOpen, setRePairOpen] = useState(false);
  const spinner = useDelayed(action !== null && action !== 'sync');
  const now = useNow(CLOCK_TICK_MS);
  const running = sync.status?.running ?? false;

  /** Connected and the account; never rejects (ERR_LOCKED shows the lock screen). */
  async function readDrive() {
    try {
      setDrive(await sync.driveStatus());
      setLoadFailed(false);
    } catch {
      setLoadFailed(true);
    }
  }

  // On mount (even while the first sync after onboarding runs), and with each new
  // status: a sync's end (it may have found the sign-in gone), and the return to the
  // app, which counts what waits also while sync is blocked or offline.
  useEffect(() => {
    void readDrive();
  }, [sync.status]);

  // "Sync now" was tapped: the status it started from, until that sync ends.
  const syncedFrom = useRef<typeof sync.status | undefined>(undefined);
  // The status that sync failed with: its reason is spoken. Every other status is a
  // sync that runs by itself (or the same failure read again), which stays silent.
  const [failedWith, setFailedWith] = useState<typeof sync.status>(null);
  useEffect(() => {
    const { status } = sync;
    if (syncedFrom.current === undefined || status === syncedFrom.current) return;
    if (status === null || status.running) return;
    syncedFrom.current = undefined;
    if (status.phase !== 'error' && status.blocked === null) success();
    else if (status.phase === 'error') setFailedWith(status);
  }, [sync.status]);

  async function connect(provider: SyncProvider) {
    if (action !== null) return;
    setAction(provider === 'icloud' ? 'connect_icloud' : 'connect');
    setError(null);
    try {
      // iCloud: the folder picker first; null when it was closed.
      const outcome = provider === 'icloud' ? await sync.connectICloud() : await sync.connect();
      if (outcome?.kind === 'connected') {
        void sync.syncNow().catch(() => {});
      } else if (outcome?.kind === 'join_with_phrase') {
        setRePairOpen(true);
      } else if (outcome?.kind === 'needs_onboarding') {
        // First launch only; never with an unlocked vault. Drop its token.
        void sync.cancelOnboarding(outcome.sessionId);
        setError(t('mobile.error'));
      } else if (outcome?.kind === 'no_cloud_vault') {
        setError(t('mobile.error'));
      }
    } catch (e) {
      if (errorCode(e) !== 'ERR_LOCKED') setError(connectErrorMessage(e, provider));
    } finally {
      setAction(null);
      void readDrive();
    }
  }

  function confirmDisconnect(provider: SyncProvider) {
    Alert.alert(
      t('settings:gdrive.disconnect_modal.title', { provider: providerName(provider) }),
      provider === 'icloud'
        ? t('mobile.sync.icloud_disconnect_body')
        : t('mobile.sync.disconnect_body'),
      [
        { text: t('common:confirm_dialog.cancel'), style: 'cancel' },
        {
          text: t('settings:gdrive.disconnect_modal.confirm'),
          style: 'destructive',
          onPress: () => void disconnect(),
        },
      ],
    );
  }

  async function disconnect() {
    if (action !== null) return;
    setAction('disconnect');
    setError(null);
    try {
      await sync.disconnect();
    } catch (e) {
      if (errorCode(e) !== 'ERR_LOCKED') setError(t('mobile.error'));
    } finally {
      setAction(null);
      void readDrive();
    }
  }

  async function syncNow() {
    if (action !== null || running) return;
    setAction('sync');
    setError(null);
    // Before the call: a sync with nothing to do may report its end before `syncNow` resolves.
    syncedFrom.current = sync.status;
    try {
      if (!(await sync.syncNow())) syncedFrom.current = undefined;
    } catch (e) {
      syncedFrom.current = undefined;
      if (errorCode(e) !== 'ERR_LOCKED') setError(t('mobile.error'));
    } finally {
      setAction(null);
    }
  }

  function confirmRemoveAccess() {
    Alert.alert(t('mobile.sync.remove_access_title'), t('mobile.sync.remove_access_body'), [
      { text: t('common:confirm_dialog.cancel'), style: 'cancel' },
      {
        text: t('mobile.sync.remove_access_confirm'),
        style: 'destructive',
        onPress: () => void Linking.openURL(GOOGLE_PERMISSIONS_URL).catch(() => {}),
      },
    ]);
  }

  function closeRePair() {
    setRePairOpen(false);
    void readDrive();
  }

  const header = (
    <SectionHeader
      title={t('settings:categories.sync.label')}
      symbol="arrow.triangle.2.circlepath"
      right={spinner ? <Spinner /> : null}
    />
  );

  if (drive === null) {
    return (
      <View testID="sync-panel">
        {header}
        <Card>
          <CardSection first body={t('settings:cloud.hint')}>
            {loadFailed ? (
              <ErrorText message={t('settings:gdrive.errors.load_status')} />
            ) : (
              // The cheap stand-in until the Drive state is read.
              <View style={styles.placeholder} />
            )}
          </CardSection>
        </Card>
      </View>
    );
  }

  const blocked = sync.status?.blocked ?? null;
  const lastSyncMs = sync.status?.lastSyncMs ?? drive.lastSyncMs;
  const pendingCount = drive.pendingCount;
  const failed = !running && sync.status?.phase === 'error';
  const announce = failedWith !== null && sync.status === failedWith;
  // A reconnect or choose-the-folder notice brings its own button.
  const showConnect =
    !drive.connected && blocked?.kind !== 'needs_reconnect' && blocked?.kind !== 'needs_folder';
  const provider = connectedProvider(drive);

  return (
    <View testID="sync-panel">
      {header}
      <View style={styles.stack}>
        <Card>
          <CardSection first body={t('settings:cloud.hint')}>
            {showConnect ? (
              <>
                <ActionButton
                  testID="sync-connect"
                  symbol={PROVIDER_SYMBOL.gdrive}
                  label={
                    action === 'connect'
                      ? t('settings:gdrive.connecting')
                      : t('settings:cloud.connect_with', { provider: providerName('gdrive') })
                  }
                  disabled={action !== null}
                  onPress={() => void connect('gdrive')}
                />
                <ActionButton
                  testID="sync-connect-icloud"
                  variant="secondary"
                  symbol={PROVIDER_SYMBOL.icloud}
                  label={
                    action === 'connect_icloud'
                      ? t('settings:gdrive.connecting')
                      : t('settings:cloud.connect_with', { provider: providerName('icloud') })
                  }
                  disabled={action !== null}
                  onPress={() => void connect('icloud')}
                />
              </>
            ) : null}
          </CardSection>
          {blocked !== null ? (
            <BlockedNotice
              blocked={blocked}
              announce={announce}
              busy={action !== null}
              onRePair={() => setRePairOpen(true)}
              onReconnect={() => void connect('gdrive')}
              // Picking the same vault again reconnects and clears the notice.
              onChooseFolder={() => void connect('icloud')}
              onFinishRotation={rotationResume.show}
            />
          ) : null}
          {drive.connected ? (
            <>
              <ListRow
                testID="sync-account"
                stacked
                symbol={PROVIDER_SYMBOL[provider]}
                label={
                  provider === 'icloud'
                    ? t('settings:cloud.folder_path_label')
                    : t('settings:gdrive.signed_in_as')
                }
                value={
                  provider === 'icloud'
                    ? drive.folderName === null
                      ? providerName('icloud')
                      : `${providerName('icloud')} › ${drive.folderName}`
                    : (drive.email ?? providerName('gdrive'))
                }
              />
              <CardSection afterRow>
                <View testID="sync-status" style={styles.stack}>
                  <View style={styles.status}>
                    <View
                      style={[styles.dotBox, { height: theme.type.body.lineHeight * fontScale }]}
                    >
                      {/* Beside the words below, never instead of them. */}
                      <View
                        style={[
                          styles.dot,
                          failed
                            ? styles.dotError
                            : blocked !== null || pendingCount > 0
                              ? styles.dotWarning
                              : styles.dotOk,
                        ]}
                      />
                    </View>
                    <View style={styles.statusText}>
                      {failed ? <Text style={styles.errorLine}>{t('nav:sync.error')}</Text> : null}
                      {pendingCount > 0 || !failed ? (
                        <Text style={styles.statusLine}>
                          {pendingCount > 0
                            ? t('nav:sync.pending', { count: pendingCount })
                            : t('nav:sync.up_to_date')}
                        </Text>
                      ) : null}
                      {running ? (
                        <Text style={styles.detailLine}>{progressLabel(sync.progress)}</Text>
                      ) : null}
                      <Text style={styles.detailLine}>
                        {`${t('settings:gdrive.last_sync')} ${lastSyncLabel(lastSyncMs, now)}`}
                      </Text>
                    </View>
                  </View>
                  {/* The backend's reason, as the desktop status tooltip shows it. */}
                  {failed && sync.status?.error ? (
                    <NoticeBox
                      testID="sync-error-reason"
                      tone="danger"
                      text={sync.status.error}
                      numberOfLines={3}
                      // A blocked sync has its notice spoken: what to do, not why.
                      announce={announce && blocked === null}
                    />
                  ) : null}
                </View>
                <ActionButton
                  testID="sync-now"
                  // A notice brings the primary button: this one would not get past it.
                  variant={blocked === null ? 'primary' : 'secondary'}
                  label={running ? t('nav:sync.syncing') : t('nav:sync.sync_now')}
                  disabled={running || action !== null}
                  onPress={() => void syncNow()}
                />
              </CardSection>
              <CardSection>
                <ActionButton
                  testID="sync-disconnect"
                  variant="caution"
                  symbol="xmark.circle"
                  label={
                    action === 'disconnect'
                      ? t('settings:gdrive.disconnecting')
                      : t('settings:gdrive.disconnect')
                  }
                  disabled={action !== null}
                  onPress={() => confirmDisconnect(provider)}
                />
                {/* Google only: an iCloud folder has no app access to remove. */}
                {provider === 'gdrive' ? (
                  <ActionButton
                    testID="sync-remove-access"
                    variant="caution"
                    symbol="person.crop.circle.badge.xmark"
                    label={t('mobile.sync.remove_access')}
                    onPress={confirmRemoveAccess}
                  />
                ) : null}
              </CardSection>
            </>
          ) : null}
        </Card>
        <ErrorText message={error} />
      </View>
      <RePairSheet visible={rePairOpen} onClose={closeRePair} />
    </View>
  );
}

function BlockedNotice(props: {
  blocked: SyncBlocked;
  /** The sync the user started ended here. */
  announce: boolean;
  busy: boolean;
  onRePair: () => void;
  onReconnect: () => void;
  onChooseFolder: () => void;
  onFinishRotation: () => void;
}) {
  const { blocked, announce } = props;
  switch (blocked.kind) {
    case 'needs_re_pair':
      return (
        <Notice
          announce={announce}
          text={
            blocked.reason === 'inconclusive'
              ? t('nav:sync.force_re_pair_inconclusive')
              : t('nav:sync.force_re_pair_rotated')
          }
        >
          <ActionButton
            testID="sync-re-pair"
            label={t('force_re_pair.submit')}
            disabled={props.busy}
            onPress={props.onRePair}
          />
        </Notice>
      );
    case 'fenced':
      return <Notice announce={announce} text={t('mobile.sync.fenced')} />;
    case 'needs_reconnect':
      return (
        <Notice announce={announce} text={t('settings:gdrive.token_revoked.body')}>
          <ActionButton
            testID="sync-reconnect"
            label={t('settings:gdrive.token_revoked.cta')}
            disabled={props.busy}
            onPress={props.onReconnect}
          />
        </Notice>
      );
    case 'needs_folder':
      return (
        <Notice announce={announce} text={t('mobile.sync.icloud_folder_gone')}>
          <ActionButton
            testID="sync-choose-folder"
            label={t('mobile.sync.icloud_choose_folder')}
            disabled={props.busy}
            onPress={props.onChooseFolder}
          />
        </Notice>
      );
    case 'rotation_pending':
      return (
        <Notice announce={announce} text={t('mobile.account.rotation_interrupted')}>
          <ActionButton
            testID="sync-finish-rotation"
            label={t('mobile.account.finish_now')}
            disabled={props.busy}
            onPress={props.onFinishRotation}
          />
        </Notice>
      );
  }
}

/** Why sync is stopped, in a warning box, then the button that gets it going again. */
function Notice(props: { text: string; announce: boolean; children?: ReactNode }) {
  return (
    <CardSection testID="sync-blocked">
      <NoticeBox tone="warning" text={props.text} announce={props.announce} />
      {props.children}
    </CardSection>
  );
}

/** "just now", "5 minutes ago", …; "Never" before the first sync. */
function lastSyncLabel(ms: number | null, now: number): string {
  if (ms === null) return t('mobile.sync.never');
  const minutes = Math.floor((now - ms) / 60_000);
  if (minutes < 1) return t('settings:security.devices.relative.just_now');
  if (minutes < 60) return t('settings:security.devices.relative.minutes_ago', { count: minutes });
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return t('settings:security.devices.relative.hours_ago', { count: hours });
  return t('settings:security.devices.relative.days_ago', { count: Math.floor(hours / 24) });
}

/** The desktop's words for the running step, with its count; "Syncing…" for an unknown step. */
function progressLabel(progress: SyncProgressEvent | null): string {
  if (progress === null) return t('nav:sync.syncing');
  // The step is a desktop progress key; `t` hands back the key it cannot find.
  const key = `nav:sync.progress.${progress.step}` as TKey;
  const found = t(key);
  const step = found === key ? t('nav:sync.syncing') : found;
  if (progress.total <= 0) return step;
  return t('mobile.sync.progress', { step, done: progress.done, total: progress.total });
}

/** `Date.now()`, refreshed every `ms` while mounted. */
function useNow(ms: number): number {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), ms);
    return () => clearInterval(timer);
  }, [ms]);
  return now;
}

const styles = StyleSheet.create((theme) => ({
  // The card, then an error; also the state and its reason.
  stack: {
    gap: theme.space(3),
  },
  placeholder: {
    height: theme.space(14),
  },
  status: {
    flexDirection: 'row',
    gap: theme.space(3),
  },
  // As wide as `ListRow`'s disc, and as tall as the first line (set where it is used): the texts line up.
  dotBox: {
    alignItems: 'center',
    justifyContent: 'center',
    width: theme.disc.md,
  },
  dot: {
    width: theme.space(2.5),
    height: theme.space(2.5),
    borderRadius: theme.space(1.25),
  },
  dotOk: {
    backgroundColor: theme.colors.success,
  },
  dotWarning: {
    backgroundColor: theme.colors.warning,
  },
  dotError: {
    backgroundColor: theme.colors.danger,
  },
  statusText: {
    flex: 1,
    top: theme.textDrop.md,
  },
  statusLine: {
    ...theme.type.body,
    color: theme.colors.fg,
  },
  errorLine: {
    ...theme.type.body,
    color: theme.colors.dangerText,
  },
  detailLine: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
}));
