import { router, Stack } from 'expo-router';
import { View } from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

import { IconButton } from '@/src/components/ui/IconButton';
import { LockSessionProvider, noteActivity } from '@/src/hooks/useLockSession';
import { t } from '@/src/i18n';

// Deep links to a pushed route (entry, trash) still get the tabs below them.
export const unstable_settings = { anchor: '(tabs)' };

function goBack() {
  if (router.canGoBack()) router.back();
  else router.replace('/');
}

/**
 * Everything behind the unlocked guard: the tabs, and the routes pushed over
 * them, which keep the native header (an entry's has clay buttons).
 * The lock session lives here, so a vault lock ends it with the tree; every
 * touch (capture phase, never claiming it) counts as activity for its re-lock.
 */
export default function AppLayout() {
  const { theme } = useUnistyles();
  return (
    <LockSessionProvider>
      <View style={styles.root} onTouchStartCapture={noteActivity}>
        <Stack
          screenOptions={{
            contentStyle: { backgroundColor: theme.colors.panel1 },
            // The same header as the tabs' (tabs/_layout.tsx).
            headerStyle: { backgroundColor: theme.colors.panel1 },
            headerTintColor: theme.colors.fg,
            headerShadowVisible: false,
            // A bare chevron: the tabs' group name would otherwise show as "(tabs)".
            headerBackButtonDisplayMode: 'minimal',
          }}
        >
          <Stack.Screen name="(tabs)" options={{ headerShown: false }} />
          {/* Here and not in the screen, so the push's first frame has its back button. */}
          <Stack.Screen
            name="entry/[id]"
            options={{
              headerTitle: '',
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
          />
        </Stack>
      </View>
    </LockSessionProvider>
  );
}

const styles = StyleSheet.create({
  root: { flex: 1 },
});
