import { SymbolView } from 'expo-symbols';
import { Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { useTheme } from '@/src/hooks/useTheme';

/** A message in a box of its tone, after a symbol. `testID` is on the text. */
export function NoticeBox(props: {
  tone: 'warning' | 'danger';
  text: string;
  testID?: string;
  numberOfLines?: number;
}) {
  const { theme } = useTheme();
  const warning = props.tone === 'warning';
  return (
    <View style={[styles.box, warning ? styles.warning : styles.danger]}>
      {/* Hidden: the text says it. */}
      <View accessibilityElementsHidden style={styles.symbol}>
        <SymbolView
          name={warning ? 'exclamationmark.triangle.fill' : 'exclamationmark.circle.fill'}
          tintColor={warning ? theme.colors.warningText : theme.colors.dangerText}
          size={theme.symbol.sm}
        />
      </View>
      <Text
        testID={props.testID}
        numberOfLines={props.numberOfLines}
        style={[styles.text, warning ? styles.warningText : styles.dangerText]}
      >
        {props.text}
      </Text>
    </View>
  );
}

const styles = StyleSheet.create((theme) => ({
  box: {
    flexDirection: 'row',
    gap: theme.space(2.5),
    padding: theme.space(3.5),
    borderRadius: theme.shape.area,
  },
  warning: theme.material.notice.warning,
  danger: theme.material.notice.danger,
  // In the middle of the first line.
  symbol: {
    justifyContent: 'center',
    height: theme.type.label.lineHeight,
  },
  text: {
    flex: 1,
    ...theme.type.label,
    top: theme.textDrop.md,
  },
  warningText: {
    color: theme.colors.warningText,
  },
  dangerText: {
    color: theme.colors.dangerText,
  },
}));
