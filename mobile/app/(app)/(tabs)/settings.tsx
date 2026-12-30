import { useRouter } from 'expo-router';
import { ScrollView, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { ActionButton } from '@/src/components/ActionButton';
import { AppearancePanel } from '@/src/components/AppearancePanel';
import { InvisibleVaultPanel } from '@/src/components/InvisibleVaultPanel';
import { SecondLockPanel } from '@/src/components/SecondLockPanel';
import { DeleteVaultButton, SecurityPanel } from '@/src/components/SecurityPanel';
import { SyncPanel } from '@/src/components/SyncPanel';
import { Card } from '@/src/components/ui/Card';
import { ListRow } from '@/src/components/ui/ListRow';
import { ScreenHeader } from '@/src/components/ui/ScreenHeader';
import { SectionHeader } from '@/src/components/ui/SectionHeader';
import { useVault } from '@/src/hooks/useVault';
import { t } from '@/src/i18n';

/**
 * Appearance, Security (Face ID, auto-lock), Sync (Google Drive or iCloud Drive), Second lock, Invisible lock,
 * the library (Tags, Templates, Recently deleted), About, the manual Lock and, last, deleting the vault.
 */
export default function SettingsScreen() {
  const vault = useVault();
  const router = useRouter();
  return (
    <View style={styles.screen}>
      <ScreenHeader title={t('nav:settings')} />
      {/* "handled": the lock panels' password sheets and the sync panel's re-pair sheet are Modals,
          but still React children of this ScrollView, so with "never" its first tap on Submit/Cancel
          only dismissed the keyboard. */}
      <ScrollView contentContainerStyle={styles.content} keyboardShouldPersistTaps="handled">
        <AppearancePanel />
        <SecurityPanel vault={vault} />
        <SyncPanel />
        <SecondLockPanel />
        <InvisibleVaultPanel />
        <View>
          <SectionHeader title={t('mobile.library')} symbol="books.vertical.fill" />
          <Card>
            <ListRow
              testID="tags-row"
              symbol="tag"
              label={t('nav:tags')}
              onPress={() => router.push('/tags')}
            />
            <ListRow
              testID="templates-row"
              symbol="doc.text"
              label={t('settings:categories.templates.label')}
              onPress={() => router.push('/templates')}
            />
            <ListRow
              testID="trash-row"
              symbol="trash"
              label={t('settings:data_section.tabs.trash')}
              onPress={() => router.push('/trash')}
            />
          </Card>
        </View>
        <Card style={styles.about}>
          <ListRow
            testID="about-row"
            symbol="info.circle"
            label={t('nav:about')}
            onPress={() => router.push('/about')}
          />
        </Card>
        <View style={styles.lock}>
          <ActionButton
            testID="lock-button"
            variant="secondary"
            size="lg"
            onPage
            symbol="lock.fill"
            label={t('mobile.lock')}
            disabled={vault.busy}
            onPress={vault.lock}
          />
        </View>
        {/* Last on purpose: nothing below it to reach for. */}
        <View>
          <SectionHeader
            title={t('settings:general.groups.danger')}
            symbol="exclamationmark.triangle.fill"
          />
          <DeleteVaultButton />
        </View>
      </ScrollView>
    </View>
  );
}

const styles = StyleSheet.create((theme, rt) => ({
  screen: {
    flex: 1,
  },
  // `SectionHeader` brings the space between the sections.
  content: {
    paddingBottom: theme.tabBarRoom(rt.insets.bottom),
    paddingHorizontal: theme.layout.gutter,
  },
  about: {
    marginTop: theme.space(7),
  },
  lock: {
    marginTop: theme.space(6),
  },
}));
