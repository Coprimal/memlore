import { useState } from 'react';
import { useWindowDimensions, View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { useTheme } from '@/src/hooks/useTheme';
import { tapLight } from '@/src/lib/haptics';

import { Pill } from './Pill';
import { type ChoiceOption, Segmented } from './Segmented';

/**
 * One choice out of a few: a segmented control when every label fits its
 * segment, chips in a wrapping line when one does not. The caller switches
 * `selected` at once, before the choice is stored.
 */
export function PillGroup<T extends number>(props: {
  options: readonly ChoiceOption<T>[];
  selected: T | null;
  /** What is chosen, as VoiceOver's hint on each option: iOS does not speak the name of a group. */
  label?: string;
  /** Ignores presses. It looks the same: callers set it for the moment a choice takes to store. */
  disabled?: boolean;
  /** Also called for the option that is already selected. */
  onSelect: (value: T) => void;
}) {
  const { theme } = useTheme();
  const { width, fontScale } = useWindowDimensions();
  // The labels that did not fit; other ones, another text size or another face are tried again.
  const [tooWide, setTooWide] = useState<string | null>(null);
  const labels = [
    width,
    fontScale,
    JSON.stringify(theme.type.buttonSmall),
    ...props.options.map(({ label }) => label),
  ].join('|');

  function select(value: T) {
    if (props.disabled) return;
    if (value !== props.selected) tapLight();
    props.onSelect(value);
  }

  if (tooWide !== labels) {
    return (
      <Segmented
        key={labels}
        options={props.options}
        selected={props.selected}
        label={props.label}
        disabled={props.disabled}
        onSelect={select}
        onTooWide={() => setTooWide(labels)}
      />
    );
  }
  return (
    <View style={styles.pills}>
      {props.options.map(({ value, label, spoken, testID }) => {
        const selected = props.selected === value;
        return (
          <Pill
            key={value}
            testID={testID}
            label={label}
            role="radio"
            accessibilityLabel={spoken}
            accessibilityHint={props.label}
            selected={selected}
            // As in `Segmented`.
            accessibilityState={{ selected, disabled: props.disabled }}
            onPress={() => select(value)}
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
    gap: theme.space(2.5),
  },
}));
