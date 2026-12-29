import { Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

/** A message sunk into the page, with a coloured bar before it. `testID` is on the text. */
export function NoticeBox(props: {
  tone: 'warning' | 'danger';
  text: string;
  testID?: string;
  numberOfLines?: number;
}) {
  const warning = props.tone === 'warning';
  return (
    <View style={styles.box}>
      <View style={[styles.bar, warning ? styles.warningBar : styles.dangerBar]} />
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
    ...theme.clay.well.rest,
    flexDirection: 'row',
    gap: theme.space(3),
    padding: theme.space(3.5),
    borderRadius: theme.shape.control,
  },
  // As tall as the text.
  bar: {
    width: theme.space(1),
    borderRadius: theme.space(0.5),
  },
  warningBar: {
    backgroundColor: theme.colors.warningText,
  },
  dangerBar: {
    backgroundColor: theme.colors.dangerText,
  },
  text: {
    flex: 1,
    ...theme.type.label,
    // Baloo 2 sits about 2 pt high in its line.
    top: theme.space(0.5),
  },
  warningText: {
    color: theme.colors.warningText,
  },
  dangerText: {
    color: theme.colors.dangerText,
  },
}));
