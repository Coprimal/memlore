import { Stack } from 'expo-router';
import { useEffect, useRef, useState } from 'react';
import { ActivityIndicator, Alert, FlatList, RefreshControl, Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import type { Device } from '@/modules/memlore-core';
import { ActionButton } from '@/src/components/ActionButton';
import { ErrorText } from '@/src/components/ErrorText';
import { NameSheet } from '@/src/components/NameSheet';
import {
  deviceIdentity,
  lastSeenLabel,
  RevokeDeviceSheet,
} from '@/src/components/RevokeDeviceSheet';
import { CardSlice } from '@/src/components/ui/CardSlice';
import { FadeIn } from '@/src/components/ui/FadeIn';
import { IconButton } from '@/src/components/ui/IconButton';
import { ListRow } from '@/src/components/ui/ListRow';
import { type Menu, MenuSheet } from '@/src/components/ui/MenuSheet';
import { NoticeBox } from '@/src/components/ui/NoticeBox';
import { useAccount } from '@/src/hooks/useAccount';
import { useDelayed } from '@/src/hooks/useDelayed';
import { useRotationResume } from '@/src/hooks/useRotationResume';
import { useTheme } from '@/src/hooks/useTheme';
import { activeLocale, t } from '@/src/i18n';

/** At the least, or iOS leaves the native spinner stuck (see `useSyncRefresh`). */
const MIN_PULL_MS = 800;

const dateFormat = new Intl.DateTimeFormat(activeLocale, {
  year: 'numeric',
  month: 'short',
  day: 'numeric',
});

/**
 * The devices of this vault, this phone first: the list this phone saw last at once, then the
 * cloud's (when the screen opens and on a pull, never on a render: it ends a running sync).
 * This phone can be renamed; a tap on another one opens its menu. Remove only takes it off the
 * list, after a confirmation; Revoke cuts it off (`RevokeDeviceSheet`), or first finishes the key
 * change that is still open.
 */
export default function DevicesScreen() {
  const { theme } = useTheme();
  const account = useAccount();
  const resume = useRotationResume();
  // The menu's actions are made when it opens: what they read is the live one.
  const accountRef = useRef(account);
  accountRef.current = account;
  const [pulling, setPulling] = useState(false);
  // The cloud's list was asked for once and answered or failed.
  const [answered, setAnswered] = useState(false);
  const [offline, setOffline] = useState(false);
  const [removeError, setRemoveError] = useState<string | null>(null);
  // Of removals: one refused at once sets the same text again in one render.
  const [removeAttempt, setRemoveAttempt] = useState(0);
  const [removingId, setRemovingId] = useState<string | null>(null);
  const [menu, setMenu] = useState<Menu | null>(null);
  const [naming, setNaming] = useState(false);
  const [revoking, setRevoking] = useState<Device | null>(null);

  const loading = account.devices === null && !answered;
  const showSpinner = useDelayed(loading);
  const showRemoving = useDelayed(removingId !== null);
  const known = account.devices ?? [];
  const peers = known.filter((device) => !device.isCurrent);
  const devices = [...known.filter((device) => device.isCurrent), ...peers];
  const thisPhone = known.find((device) => device.isCurrent);
  const now = Date.now();

  const reading = useRef<Promise<void> | null>(null);

  /** One read at a time: a pull during the first one waits for that. */
  function refresh(): Promise<void> {
    reading.current ??= read().finally(() => {
      reading.current = null;
    });
    return reading.current;
  }

  async function read() {
    const result = await account.refreshDevices();
    // Busy: another call or a sync runs and the cloud was not asked, which says nothing about it.
    const asked = result.ok || (result.error !== 'busy' && result.error !== 'sync_busy');
    if (asked) setOffline(!result.ok && result.error !== 'locked');
    setAnswered(true);
  }

  useEffect(() => {
    void refresh();
  }, []);

  async function pull() {
    if (pulling) return;
    setPulling(true);
    setRemoveError(null);
    await Promise.all([refresh(), new Promise((resolve) => setTimeout(resolve, MIN_PULL_MS))]);
    setPulling(false);
  }

  /** Null once stored (or locked: the lock screen covers it), else why not. */
  async function saveName(name: string): Promise<string | null> {
    const result = await account.rename(name);
    if (result.ok || result.error === 'locked') return null;
    if (result.error === 'busy' || result.error === 'sync_busy') {
      return t('mobile.account.sync_busy');
    }
    // The engine's only refusal of a name that is not empty: its length.
    if (result.error === 'invalid_input') return t('mobile.account.device_name_too_long');
    return t('mobile.error');
  }

  async function remove(device: Device) {
    setRemoveAttempt((n) => n + 1);
    setRemoveError(null);
    // Refused at once while another call runs: the row that one works on keeps its spinner.
    if (accountRef.current.working === null) setRemovingId(device.id);
    const result = await accountRef.current.remove(device.id);
    setRemovingId((id) => (id === device.id ? null : id));
    if (result.ok || result.error === 'locked') return;
    setRemoveError(
      result.error === 'busy' || result.error === 'sync_busy'
        ? t('mobile.account.sync_busy')
        : t('settings:security.devices.remove_outcome_error'),
    );
  }

  function confirmRemove(device: Device) {
    Alert.alert(
      t('mobile.account.device_remove_title', { name: device.name }),
      `${deviceIdentity(device, Date.now())}\n\n${t('mobile.account.remove_body')}`,
      [
        { text: t('common:confirm_dialog.cancel'), style: 'cancel' },
        {
          text: t('mobile.account.device_remove'),
          style: 'destructive',
          onPress: () => void remove(device),
        },
      ],
    );
  }

  function revoke(device: Device) {
    if (accountRef.current.pendingRotation !== null) resume.show();
    else setRevoking(device);
  }

  function openMenu(device: Device) {
    setMenu({
      title: device.name,
      items: [
        {
          symbol: 'minus.circle',
          label: t('mobile.account.device_remove'),
          onPress: () => confirmRemove(device),
        },
        ...(device.isRevoked
          ? []
          : [
              {
                symbol: 'xmark.shield',
                hue: 'danger',
                label: t('settings:security.devices.revoke'),
                onPress: () => revoke(device),
              } as const,
            ]),
      ],
    });
  }

  function hint(device: Device): string {
    const lines = [lastSeenLabel(device, now)];
    // A peer writes this time itself: one that is no date (`format` would throw) is left out.
    const added = new Date(device.createdAtMs);
    if (!Number.isNaN(added.getTime())) {
      lines.unshift(
        t('settings:security.devices.created_at', { date: dateFormat.format(added) }),
      );
    }
    if (device.isCurrent) lines.unshift(t('settings:security.devices.this_device'));
    if (device.isRevoked) lines.unshift(t('mobile.account.device_revoked'));
    return lines.join('\n');
  }

  return (
    <View testID="devices-screen" style={styles.screen}>
      <Stack.Screen options={{ title: t('settings:security.devices.title') }} />
      {offline || removeError !== null ? (
        <View style={styles.notices}>
          {offline ? (
            <NoticeBox
              testID="devices-offline"
              tone="warning"
              text={t('mobile.account.devices_offline')}
            />
          ) : null}
          <ErrorText message={removeError} attempt={removeAttempt} />
        </View>
      ) : null}
      <FlatList
        data={devices}
        keyExtractor={(device) => device.id}
        contentContainerStyle={styles.list}
        refreshControl={
          <RefreshControl
            refreshing={pulling}
            onRefresh={() => void pull()}
            tintColor={theme.colors.fgMuted}
          />
        }
        renderItem={({ item, index }) => (
          <CardSlice first={index === 0} last={index === devices.length - 1}>
            {item.isCurrent ? (
              <ListRow
                testID={`device-row-${index}`}
                symbol="iphone"
                named
                label={item.name}
                hint={hint(item)}
                trailing={
                  <ActionButton
                    testID="device-rename"
                    variant="secondary"
                    size="sm"
                    label={t('settings:security.devices.rename')}
                    onPress={() => setNaming(true)}
                  />
                }
              />
            ) : (
              <ListRow
                testID={`device-row-${index}`}
                symbol="laptopcomputer.and.iphone"
                named
                label={item.name}
                hint={hint(item)}
                disabled={removingId === item.id}
                trailing={
                  removingId === item.id && showRemoving ? (
                    // Not `ui/Spinner`: nothing fades in on a row of a list.
                    <ActivityIndicator color={theme.colors.fgMuted} />
                  ) : (
                    <IconButton
                      symbol="ellipsis"
                      size={40}
                      accessibilityLabel={t('editor:pills.more_aria')}
                      disabled={removingId === item.id}
                      onPress={() => openMenu(item)}
                    />
                  )
                }
                onPress={() => openMenu(item)}
              />
            )}
          </CardSlice>
        )}
        ListEmptyComponent={
          loading ? (
            <CardSlice first last>
              <View style={styles.placeholder}>
                <FadeIn visible={showSpinner} />
              </View>
            </CardSlice>
          ) : undefined
        }
        ListFooterComponent={
          known.length > 0 && peers.length === 0 ? (
            <Text style={styles.empty}>{t('mobile.account.devices_empty')}</Text>
          ) : undefined
        }
      />
      {/* Outside the list: a list ancestor would take a sheet's first tap. */}
      <MenuSheet testID="device-menu" menu={menu} onClose={() => setMenu(null)} />
      <NameSheet
        visible={naming}
        title={t('settings:security.devices.rename_modal_title')}
        symbol="iphone"
        initialName={thisPhone?.name ?? ''}
        placeholder={t('settings:security.devices.rename_label')}
        accessibilityLabel={t('settings:security.devices.rename_label')}
        requiredMessage={t('mobile.account.device_name_required')}
        submitLabel={t('settings:security.devices.rename_save')}
        onSubmit={saveName}
        onClose={() => setNaming(false)}
      />
      <RevokeDeviceSheet device={revoking} onClose={() => setRevoking(null)} />
    </View>
  );
}

const styles = StyleSheet.create((theme, rt) => ({
  screen: {
    flex: 1,
  },
  notices: {
    gap: theme.space(3),
    paddingTop: theme.space(1),
    paddingBottom: theme.space(2),
    paddingHorizontal: theme.layout.gutter,
  },
  list: {
    paddingBottom: rt.insets.bottom,
  },
  // About the height of this phone's row, which takes its place.
  placeholder: {
    justifyContent: 'center',
    minHeight: theme.layout.row * 1.5,
  },
  empty: {
    ...theme.type.label,
    textAlign: 'center',
    paddingHorizontal: theme.layout.gutter,
    color: theme.colors.fgSecondary,
  },
}));
