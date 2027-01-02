import { View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { ActionButton } from '@/src/components/ActionButton';
import { NoticeBox } from '@/src/components/ui/NoticeBox';
import { t } from '@/src/i18n';
import { openAppSettings } from '@/src/lib/appSettings';

/** What the phone does not let Memlore use, and the way to the Settings app. Spoken as it appears. */
export function AccessNotice(props: { text: string }) {
  return (
    <View style={styles.stack}>
      <NoticeBox tone="warning" text={props.text} announce />
      <ActionButton
        testID="open-app-settings"
        size="lg"
        label={t('mobile.voice.open_settings')}
        onPress={openAppSettings}
      />
    </View>
  );
}

const styles = StyleSheet.create((theme) => ({
  // As `Sheet` spaces its own content.
  stack: {
    gap: theme.space(4),
  },
}));
