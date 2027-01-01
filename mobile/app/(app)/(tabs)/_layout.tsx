import { Tabs } from 'expo-router/js-tabs';

import { TabBar, type TabSymbols } from '@/src/components/ui/TabBar';
import { useReduceMotion } from '@/src/hooks/useReduceMotion';
import { useTheme } from '@/src/hooks/useTheme';
import { t } from '@/src/i18n';

const SYMBOLS: Record<string, TabSymbols> = {
  index: { rest: 'book', selected: 'book.fill' },
  journals: { rest: 'books.vertical', selected: 'books.vertical.fill' },
  settings: { rest: 'gearshape', selected: 'gearshape.fill' },
};

/**
 * Entries, Journals and Settings, over which `TabBar` floats. Each tab draws its own `ScreenHeader`.
 * They cross-fade (150 ms, the navigator's own) and never slide: tabs are peers.
 */
export default function TabsLayout() {
  const { theme } = useTheme();
  const reduceMotion = useReduceMotion();
  return (
    <Tabs
      tabBar={(props) => <TabBar {...props} symbols={SYMBOLS} />}
      screenOptions={{
        headerShown: false,
        animation: reduceMotion ? 'none' : 'fade',
        sceneStyle: { backgroundColor: theme.colors.page },
      }}
    >
      <Tabs.Screen
        name="index"
        options={{ title: t('nav:entries'), tabBarButtonTestID: 'entries-tab' }}
      />
      <Tabs.Screen
        name="journals"
        options={{ title: t('mobile.tab_journals'), tabBarButtonTestID: 'journals-tab' }}
      />
      <Tabs.Screen
        name="settings"
        options={{ title: t('nav:settings'), tabBarButtonTestID: 'settings-tab' }}
      />
    </Tabs>
  );
}
