import { DatePicker, Host } from '@expo/ui/swift-ui';
import { datePickerStyle } from '@expo/ui/swift-ui/modifiers';
import { useEffect, useState } from 'react';
import { StyleSheet } from 'react-native-unistyles';

import { ActionButton } from '@/src/components/ActionButton';
import { Card } from '@/src/components/ui/Card';
import { Sheet } from '@/src/components/ui/Sheet';
import { useTheme } from '@/src/hooks/useTheme';
import { t } from '@/src/i18n';

export type DateSheetProps = {
  visible: boolean;
  /** The entry's date, Unix seconds; the picker starts there each time it opens. */
  value: number;
  /** Apply: the picked date, Unix seconds (the sheet stays open until the caller hides it). */
  onApply: (unixSeconds: number) => void;
  /** Cancel, or a tap beside the sheet. */
  onClose: () => void;
};

/**
 * A sheet with SwiftUI's calendar and time picker (`@expo/ui`). Nothing
 * changes until Apply.
 */
export function DateSheet(props: DateSheetProps) {
  const { theme } = useTheme();
  const [draft, setDraft] = useState(() => new Date(props.value * 1000));

  useEffect(() => {
    if (props.visible) setDraft(new Date(props.value * 1000));
  }, [props.visible, props.value]);

  return (
    <Sheet
      testID="date-sheet"
      visible={props.visible}
      title={t('editor:pills.date_aria')}
      left={{
        label: t('common:mini_date_picker.cancel'),
        onPress: props.onClose,
        testID: 'date-sheet-cancel',
      }}
      onClose={props.onClose}
    >
      <Card style={styles.card}>
        <Host
          matchContents={{ vertical: true }}
          seedColor={theme.colors.accent}
          style={styles.host}
        >
          <DatePicker
            title={t('editor:pills.date_aria')}
            selection={draft}
            displayedComponents={['date', 'hourAndMinute']}
            onDateChange={setDraft}
            modifiers={[datePickerStyle('graphical')]}
          />
        </Host>
      </Card>
      <ActionButton
        testID="date-sheet-apply"
        size="lg"
        label={t('common:mini_date_picker.apply')}
        onPress={() => props.onApply(Math.floor(draft.getTime() / 1000))}
      />
    </Sheet>
  );
}

const styles = StyleSheet.create((theme) => ({
  card: {
    paddingVertical: theme.space(2),
    paddingHorizontal: theme.space(3),
  },
  host: {
    alignSelf: 'stretch',
  },
}));
