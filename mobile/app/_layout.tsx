// Registers the Unistyles themes. First import: configure must run before any
// route module is evaluated, and the root layout loads first.
import '@/src/theme/unistyles';

import { Stack } from 'expo-router';
import { useEffect } from 'react';
import { StyleSheet } from 'react-native';
import { GestureHandlerRootView } from 'react-native-gesture-handler';
import { UnistylesRuntime } from 'react-native-unistyles';

import { SyncProvider } from '@/src/hooks/useSync';
import { useTheme } from '@/src/hooks/useTheme';
import { useVault, VaultProvider } from '@/src/hooks/useVault';

export default function RootLayout() {
  return (
    // For the press of the slabs (`usePressDepth`); without it their gestures do nothing.
    <GestureHandlerRootView style={styles.root}>
      <VaultProvider>
        {/* Outside the unlocked guard: onboarding signs in to Drive at first launch. */}
        <SyncProvider>
          <RootStack />
        </SyncProvider>
      </VaultProvider>
    </GestureHandlerRootView>
  );
}

/**
 * Only `vault` (and `onboard`) exists while the vault is not unlocked, and only the app
 * while it is: a lock removes every protected screen, so the swipe back cannot return to
 * them. The explicit redirects keep the fallback
 * off the route sort order, which puts groups before `vault`.
 *
 * The lock and unlock swaps never animate. A guard swap is a native replace
 * that runs as a push, so the arriving screen's `animation` decides: with the
 * default slide, `vault` would move in over the protected screen for ~300 ms
 * after the lock screen mounted and the privacy shield came off.
 */
function RootStack() {
  const { theme } = useTheme();
  const unlocked = useVault().status === 'unlocked';
  const { page } = theme.colors;
  // What shows behind the screens while one moves over the other.
  useEffect(() => UnistylesRuntime.setRootViewBackgroundColor(page), [page]);
  return (
    <Stack
      screenOptions={{
        headerShown: false,
        contentStyle: { backgroundColor: theme.colors.page },
      }}
    >
      {/* Declare every new route file in one of these groups: Expo Router registers an
          undeclared one outside both, where it stays reachable while locked. */}
      <Stack.Protected guard={unlocked} redirectTo="/vault">
        <Stack.Screen name="(app)" options={{ animation: 'none' }} />
      </Stack.Protected>
      <Stack.Protected guard={!unlocked} redirectTo="/">
        <Stack.Screen name="vault" options={{ animation: 'none' }} />
        {/* First launch, "I already use Memlore": joins the cloud vault. No swipe back: a
            sign-in in flight must land on this screen, which drops an unused session. */}
        <Stack.Screen name="onboard" options={{ gestureEnabled: false }} />
      </Stack.Protected>
    </Stack>
  );
}

const styles = StyleSheet.create({
  root: { flex: 1 },
});
