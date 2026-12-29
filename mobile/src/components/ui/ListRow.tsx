import { type SFSymbol, SymbolView } from 'expo-symbols';
import type { ReactNode } from 'react';
import { Pressable, Text, View } from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

/**
 * A row inside a `Card`: a tinted symbol, a label (with a hint under it), a
 * value and what ends the row. With `onPress` it is one button that ends in a
 * chevron. A row with a control in `trailing` stays a plain view, so the
 * control keeps its own place in the accessibility tree.
 */
export function ListRow(props: {
  testID?: string;
  label: string;
  hint?: string;
  value?: string;
  /** The value goes under a small label, with the row's whole width: an e-mail, a folder. */
  stacked?: boolean;
  symbol?: SFSymbol;
  trailing?: ReactNode;
  /** The card's first row: no separator above it. */
  first?: boolean;
  onPress?: () => void;
}) {
  const { theme } = useUnistyles();
  const content = (
    <>
      {props.symbol ? (
        <View style={styles.mark}>
          <View style={[StyleSheet.absoluteFill, styles.markTint]} />
          <SymbolView name={props.symbol} tintColor={theme.colors.accentText} size={18} />
        </View>
      ) : null}
      <View style={[styles.text, (props.value === undefined || props.stacked) && styles.textAlone]}>
        <Text
          style={[
            styles.label,
            props.hint ? styles.labelOverHint : null,
            props.stacked && styles.labelOverValue,
          ]}
        >
          {props.label}
        </Text>
        {props.hint ? <Text style={styles.hint}>{props.hint}</Text> : null}
        {props.stacked && props.value !== undefined ? (
          <Text style={styles.label} numberOfLines={1} ellipsizeMode="tail">
            {props.value}
          </Text>
        ) : null}
      </View>
      {props.value !== undefined && !props.stacked ? (
        <Text style={styles.value} numberOfLines={1} ellipsizeMode="middle">
          {props.value}
        </Text>
      ) : null}
      {props.trailing ? <View style={styles.trailing}>{props.trailing}</View> : null}
      {props.onPress ? (
        <SymbolView name="chevron.right" tintColor={theme.colors.fgMuted} size={14} />
      ) : null}
    </>
  );
  if (!props.onPress) {
    return (
      <View
        testID={props.testID}
        accessible={props.trailing === undefined}
        style={[styles.row, !props.first && styles.separated]}
      >
        {content}
      </View>
    );
  }
  return (
    <Pressable
      testID={props.testID}
      accessibilityRole="button"
      onPress={props.onPress}
      style={({ pressed }) => [
        styles.row,
        !props.first && styles.separated,
        pressed && styles.pressed,
      ]}
    >
      {content}
    </Pressable>
  );
}

const styles = StyleSheet.create((theme) => ({
  row: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(3),
    minHeight: theme.space(13),
    paddingVertical: theme.space(2.5),
    paddingHorizontal: theme.space(4),
  },
  separated: {
    borderTopWidth: StyleSheet.hairlineWidth,
    borderTopColor: theme.colors.borderSubtle,
  },
  pressed: {
    backgroundColor: theme.colors.surfaceRowHover,
  },
  mark: {
    width: theme.space(7.5),
    height: theme.space(7.5),
    alignItems: 'center',
    justifyContent: 'center',
    overflow: 'hidden',
    borderRadius: theme.radii.xs,
  },
  markTint: {
    backgroundColor: theme.colors.accentText,
    opacity: 0.16,
  },
  text: {
    // Baloo 2 sits about 2 pt high in its line: level with the symbols.
    top: theme.space(0.5),
  },
  // Without a value the label takes the row's room; with one, the value takes what is left.
  textAlone: {
    flex: 1,
  },
  label: {
    ...theme.type.body,
    color: theme.colors.fg,
  },
  // Stands out from its hint, like a `CardSection` title.
  labelOverHint: {
    ...theme.type.bodyStrong,
  },
  // Names the value under it, which is what the row is for.
  labelOverValue: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
  hint: {
    ...theme.type.caption,
    color: theme.colors.fgSecondary,
  },
  // Its own box: React Native's `Switch` aligns itself to the top of its parent.
  trailing: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(2),
  },
  value: {
    flex: 1,
    top: theme.space(0.5),
    textAlign: 'right',
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
}));
