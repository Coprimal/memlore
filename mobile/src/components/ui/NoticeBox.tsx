import { Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

/** A message in a tinted box. `testID` is on the text. */
export function NoticeBox(props: {
  tone: 'warning' | 'danger';
  text: string;
  testID?: string;
  numberOfLines?: number;
}) {
  const warning = props.tone === 'warning';
  return (
    <View style={[styles.box, warning ? styles.warning : styles.danger]}>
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
    // Uneven: Baloo 2 sits about 2 pt high in its line.
    paddingTop: theme.space(3.5),
    paddingBottom: theme.space(2.5),
    paddingHorizontal: theme.space(3.5),
    borderWidth: StyleSheet.hairlineWidth,
    borderRadius: theme.radii.sm,
  },
  warning: {
    borderColor: theme.colors.warningBorder,
    backgroundColor: theme.colors.warningBg,
  },
  danger: {
    borderColor: theme.colors.dangerBorder,
    backgroundColor: theme.colors.dangerBg,
  },
  text: {
    ...theme.type.label,
  },
  warningText: {
    color: theme.colors.warningFg,
  },
  dangerText: {
    color: theme.colors.dangerFg,
  },
}));
