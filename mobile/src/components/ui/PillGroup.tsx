import { Pressable, Text, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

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
          <Pressable
            key={value}
            testID={testID}
            accessibilityRole="button"
            accessibilityState={{ selected, disabled: props.disabled }}
            disabled={props.disabled}
            // 36 pt pills, 44 pt to touch.
            hitSlop={4}
            onPress={() => props.onSelect(value)}
            style={({ pressed }) => [
              styles.pill,
              selected && styles.selected,
              pressed && (selected ? styles.selectedPressed : styles.pillPressed),
            ]}
          >
            <Text style={[styles.label, selected && styles.selectedLabel]}>{label}</Text>
          </Pressable>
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
  pill: {
    alignItems: 'center',
    justifyContent: 'center',
    minWidth: theme.space(11),
    minHeight: theme.space(9),
    paddingVertical: theme.space(1.5),
    paddingHorizontal: theme.space(3),
    borderWidth: StyleSheet.hairlineWidth,
    borderColor: theme.colors.borderCard,
    borderRadius: theme.radii.button,
    backgroundColor: theme.colors.surfaceControl,
  },
  pillPressed: {
    backgroundColor: theme.colors.surfaceControlHover,
  },
  selected: {
    borderColor: theme.colors.accentFill,
    backgroundColor: theme.colors.accentFill,
  },
  // Not `accentHover`: on Clay dark it is a light blue that the white label vanishes on.
  selectedPressed: {
    opacity: 0.85,
  },
  label: {
    ...theme.type.label,
    // Baloo 2 sits about 2 pt high in its line.
    top: theme.space(0.5),
    color: theme.colors.fgSecondary,
  },
  selectedLabel: {
    color: theme.colors.fgInverse,
  },
}));
