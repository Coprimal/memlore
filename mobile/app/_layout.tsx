// Registers the Unistyles themes. First import: configure must run before any
// route module is evaluated, and the root layout loads first.
import '@/src/theme/unistyles';

import { Stack } from 'expo-router';
import { useEffect } from 'react';
import { StyleSheet } from 'react-native';
import { GestureHandlerRootView } from 'react-native-gesture-handler';
import { UnistylesRuntime } from 'react-native-unistyles';

import { SkinCover } from '@/src/components/ui/SkinCover';
import { AccountProvider } from '@/src/hooks/useAccount';
import { SyncProvider } from '@/src/hooks/useSync';
import { useTheme } from '@/src/hooks/useTheme';
import { TransferProvider } from '@/src/hooks/useTransfer';
import { useVault, VaultProvider } from '@/src/hooks/useVault';

export default function RootLayout() {
  return (
    // For the press of the slabs (`usePressDepth`); without it their gestures do nothing.
    <GestureHandlerRootView style={styles.root}>
      <VaultProvider>
        {/* Outside the unlocked guard: onboarding signs in to Drive at first launch. */}
        <SyncProvider>
          {/* Here too: a lock must not take it away from a key change that is still running. */}
          <AccountProvider>
            {/* Here for the same reason: an export or import outlives its screen. */}
            <TransferProvider>
              <RootStack />
            </TransferProvider>
          </AccountProvider>
        </SyncProvider>
      </VaultProvider>
      <SkinCover />
    </GestureHandlerRootView>
  );
}

/**
 * Only `vault` (and `onboard`) exists while the vault is not unlocked, and only the app
 * while it is: a lock removes every protected screen, so the swipe back cannot return to
 * them. The explicit redirects keep the fallback
 * off the route sort order, which puts groups before `vault`.
 *
 * Neither swap animates natively. A guard swap is a native replace that runs as a
 * push, so the arriving screen's `animation` decides (never set
 * `animationTypeForReplace: 'pop'`: the leaving one's would). With a slide or a fade on
 * `vault`, it would come in over the protected screen after the lock screen mounted and
 * the privacy shield came off, and the journal would show through it. And a native fade
 * on `(app)` makes a lock that lands inside it wait for its end, with the same result.
 * So the unlock's fade is the app's own (`(app)/_layout.tsx`): it goes with the tree.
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
