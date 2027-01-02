import { router, Stack } from 'expo-router';
import { useEffect } from 'react';
import { AppState } from 'react-native';
import Animated from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import { RotationResumeSheet } from '@/src/components/RotationResumeSheet';
import { IconButton } from '@/src/components/ui/IconButton';
import { LockSessionProvider, noteActivity } from '@/src/hooks/useLockSession';
import { RotationResumeProvider } from '@/src/hooks/useRotationResume';
import { useTheme } from '@/src/hooks/useTheme';
import { useVault } from '@/src/hooks/useVault';
import { tellLostMemo } from '@/src/hooks/useVoiceMemo';
import { t } from '@/src/i18n';
import { offerBiometricAgain } from '@/src/lib/biometricOffer';
import { UNLOCK_IN } from '@/src/theme/motion';

// Deep links to a pushed route (entry, trash) still get the tabs below them.
export const unstable_settings = { anchor: '(tabs)' };

function goBack() {
  if (router.canGoBack()) router.back();
  else router.replace('/');
}

/**
 * Everything behind the unlocked guard: the tabs, and the routes pushed over
 * them, which share one native header: a round back button and a centred title.
 * The lock session lives here, so a vault lock ends it with the tree; every
 * touch (capture phase, never claiming it) counts as activity for its re-lock.
 */
export default function AppLayout() {
  const { theme } = useTheme();
  const vault = useVault();

  // After a recovery, which mounts this tree with its sheet already gone. Only then: an offer
  // that comes later is a password change's, and its sheet is still up (`SecurityPanel`).
  useEffect(() => offerBiometricAgain(vault), []);

  // A voice memo that a lock or the app's end came before. This tree is there only while the vault
  // is unlocked; a return that finds it locked keeps the notice for the mount after the unlock.
  useEffect(() => {
    void tellLostMemo();
    const appState = AppState.addEventListener('change', (next) => {
      if (next === 'active') void tellLostMemo();
    });
    return () => appState.remove();
  }, []);

  // UIKit draws the title: it takes these three, not a line height.
  const { fontFamily, fontSize, fontWeight } = theme.type.section;
  const headerTitle = { fontFamily, fontSize, fontWeight, color: theme.colors.fg };
  return (
    <LockSessionProvider>
      <RotationResumeProvider>
        {/* The unlock: the app fades in. Its own fade, not the Stack's: see the root layout. */}
        <Animated.View style={styles.root} entering={UNLOCK_IN} onTouchStartCapture={noteActivity}>
          <Stack
            screenOptions={{
              contentStyle: { backgroundColor: theme.colors.page },
              // The same header as the tabs' (tabs/_layout.tsx).
              headerStyle: { backgroundColor: theme.colors.page },
              headerTintColor: theme.colors.fg,
              headerTitleStyle: headerTitle,
              headerShadowVisible: false,
              // Here and not in the screens, so a push's first frame has its back button.
              unstable_headerLeftItems: () => [
                {
                  type: 'custom',
                  // iOS 26 would draw its glass disc behind the button.
                  hidesSharedBackground: true,
                  element: (
                    <IconButton
                      symbol="chevron.left"
                      accessibilityLabel={t('onboard.back')}
                      onPress={goBack}
                    />
                  ),
                },
              ],
            }}
          >
            <Stack.Screen name="(tabs)" options={{ headerShown: false }} />
            {/* One sheet of paper, header included: its colour is the editor's own page. */}
            <Stack.Screen
              name="entry/[id]"
              options={{
                headerTitle: '',
                contentStyle: { backgroundColor: theme.colors.paper },
                headerStyle: { backgroundColor: theme.colors.paper },
              }}
            />
            <Stack.Screen name="about" options={{ title: t('nav:about') }} />
          </Stack>
        </Animated.View>
        <RotationResumeSheet />
      </RotationResumeProvider>
    </LockSessionProvider>
  );
}

const styles = StyleSheet.create({
  root: { flex: 1 },
});
