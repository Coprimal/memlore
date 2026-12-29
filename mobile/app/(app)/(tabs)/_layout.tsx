import { Tabs } from 'expo-router/js-tabs';
import { useUnistyles } from 'react-native-unistyles';

import { TabBar, type TabSymbols } from '@/src/components/ui/TabBar';
import { t } from '@/src/i18n';

const SYMBOLS: Record<string, TabSymbols> = {
  index: { rest: 'book', selected: 'book.fill' },
  journals: { rest: 'books.vertical', selected: 'books.vertical.fill' },
  settings: { rest: 'gearshape', selected: 'gearshape.fill' },
};

/** Entries, Journals and Settings, over which `TabBar` floats. Each tab draws its own `ScreenHeader`. */
export default function TabsLayout() {
  const { theme } = useUnistyles();
  return (
    <Tabs
      tabBar={(props) => <TabBar {...props} symbols={SYMBOLS} />}
      screenOptions={{
        headerShown: false,
        sceneStyle: { backgroundColor: theme.colors.panel1 },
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
