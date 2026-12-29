import { View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { Pill } from './Pill';

/** One choice out of a few, as pills in a wrapping line. */
export function PillGroup<T extends number>(props: {
  options: readonly { value: T; label: string; testID: string }[];
  selected: T | null;
  disabled?: boolean;
  /** Also called for the pill that is already selected. */
  onSelect: (value: T) => void;
}) {
  return (
    <View style={styles.pills}>
      {props.options.map(({ value, label, testID }) => {
        const selected = props.selected === value;
        return (
          <Pill
            key={value}
            testID={testID}
            label={label}
            selected={selected}
            accessibilityState={{ selected, disabled: props.disabled }}
            disabled={props.disabled}
            onPress={() => props.onSelect(value)}
          />
        );
      })}
    </View>
  );
}

const styles = StyleSheet.create((theme) => ({
  pills: {
    flexDirection: 'row',
    flexWrap: 'wrap',
    gap: theme.space(2),
  },
}));
