import { type SFSymbol, SymbolView } from 'expo-symbols';
import type { ReactNode } from 'react';
import {
  type AccessibilityActionEvent,
  type AccessibilityActionInfo,
  type AccessibilityValue,
  Pressable,
  Text,
  View,
} from 'react-native';
import Animated, { LayoutAnimationConfig } from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import { useLargeText } from '@/src/hooks/useLargeText';
import { useReduceMotion } from '@/src/hooks/useReduceMotion';
import { useTheme } from '@/src/hooks/useTheme';
import type { DiscHue } from '@/src/theme/discHues';
import { FADE_IN, MARK_IN } from '@/src/theme/motion';
import { typeCap } from '@/src/theme/unistyles';

import { Disc } from './Disc';

/**
 * A row inside a `Card`: a symbol in a disc, a label (with a hint under it), a
 * value and what ends the row. With `onPress` it is one button that ends in its
 * `trailing`, else in a chevron, or, as a picker's option (`checked`), in a check mark; with
 * `onLongPress` alone it ends in neither. A row with a control in `trailing`
 * stays a plain view, so the control keeps its own place in the accessibility
 * tree. With large text the value goes under the label, and nothing is cut but an entry's own text.
 */
export function ListRow(props: {
  testID?: string;
  label: string;
  hint?: string;
  value?: string;
  /** The value goes under a small label, with the row's whole width: an e-mail, a folder. */
  stacked?: boolean;
  symbol?: SFSymbol;
  /** Of the disc, when it is not the hue of the symbol's meaning. */
  hue?: DiscHue;
  /** The disc in a colour of the user's own (a journal's). */
  color?: string;
  /** The label is a name the user gave: in the face of the entries' titles. */
  named?: boolean;
  trailing?: ReactNode;
  /** Cuts a label the user typed to one line and its hint to two. */
  clamped?: boolean;
  /** The hint is an entry's own text: in the face of the entries' previews. */
  hintIsText?: boolean;
  /** An option of a picker: a check mark while true, and never a chevron. */
  checked?: boolean;
  /** `checkbox` for an option that others can be on with. */
  role?: 'button' | 'checkbox';
  accessibilityValue?: AccessibilityValue;
  disabled?: boolean;
  onPress?: () => void;
  onLongPress?: () => void;
  /** What a long press offers, for VoiceOver. */
  accessibilityActions?: readonly AccessibilityActionInfo[];
  onAccessibilityAction?: (event: AccessibilityActionEvent) => void;
}) {
  const { theme } = useTheme();
  const large = useLargeText();
  const valueUnder = props.value !== undefined && (props.stacked || large);
  const content = (
    <>
      {props.symbol ? <Disc symbol={props.symbol} hue={props.hue} color={props.color} /> : null}
      <View
        style={[
          styles.text,
          (props.value === undefined || props.stacked || large) && styles.textAlone,
          props.named && !props.hint && styles.textNamed,
        ]}
      >
        <Text
          numberOfLines={props.clamped && !large ? 1 : undefined}
          // A name is a title: no larger than the screen's own title.
          maxFontSizeMultiplier={
            props.named ? typeCap(theme.type.rowTitle.fontSize) : undefined
          }
          style={[
            styles.label,
            props.hint || props.symbol ? styles.labelStrong : null,
            props.stacked && styles.labelOverValue,
            props.named && styles.labelNamed,
          ]}
        >
          {props.label}
        </Text>
        {props.hint ? (
          <Text
            style={[styles.hint, props.hintIsText && styles.hintText]}
            numberOfLines={props.clamped && (!large || props.hintIsText) ? 2 : undefined}
          >
            {props.hint}
          </Text>
        ) : null}
        {valueUnder ? (
          <Text
            style={props.stacked ? styles.label : styles.labelOverValue}
            numberOfLines={large ? undefined : 1}
            ellipsizeMode="tail"
          >
            {props.value}
          </Text>
        ) : null}
      </View>
      {props.value !== undefined && !valueUnder ? (
        <Text style={styles.value} numberOfLines={1} ellipsizeMode="middle">
          {props.value}
        </Text>
      ) : null}
      {props.trailing ? <View style={styles.trailing}>{props.trailing}</View> : null}
      {/* It animates in a row that is there, not with the row: a list mounts its rows anew. */}
      <LayoutAnimationConfig skipEntering>{props.checked ? <Check /> : null}</LayoutAnimationConfig>
      {props.onPress && props.checked === undefined && !props.trailing ? (
        // Hidden, as `Disc`: the row's label would end with "Forward".
        <SymbolView
          accessibilityElementsHidden
          name="chevron.right"
          tintColor={theme.colors.fgMuted}
          size={14}
        />
      ) : null}
    </>
  );
  if (!props.onPress && !props.onLongPress) {
    return (
      <View testID={props.testID} accessible={props.trailing === undefined} style={styles.row}>
        {content}
      </View>
    );
  }
  return (
    <Pressable
      testID={props.testID}
      accessibilityRole={props.role ?? 'button'}
      accessibilityState={{
        disabled: props.disabled,
        ...(props.role === 'checkbox' ? { checked: props.checked } : { selected: props.checked }),
      }}
      accessibilityValue={props.accessibilityValue}
      disabled={props.disabled}
      accessibilityActions={props.accessibilityActions}
      onAccessibilityAction={props.onAccessibilityAction}
      onPress={props.onPress}
      onLongPress={props.onLongPress}
      style={({ pressed }) => [
        styles.row,
        pressed && styles.pressed,
        props.disabled && styles.disabled,
      ]}
    >
      {content}
    </Pressable>
  );
}

function Check() {
  const { theme } = useTheme();
  const reduceMotion = useReduceMotion();
  return (
    <Animated.View entering={reduceMotion ? FADE_IN : MARK_IN}>
      {/* Hidden: its name is "selected", which the row's state says. */}
      <SymbolView
        accessibilityElementsHidden
        name="checkmark"
        tintColor={theme.colors.accentText}
        size={theme.symbol.sm}
      />
    </Animated.View>
  );
}

const styles = StyleSheet.create((theme) => ({
  row: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(3),
    minHeight: theme.layout.row,
    paddingVertical: theme.space(2.5),
    paddingHorizontal: theme.layout.card,
  },
  pressed: {
    backgroundColor: theme.colors.rowPressed,
  },
  disabled: {
    opacity: 0.48,
  },
  text: {
    top: theme.textDrop.md,
  },
  // Fraunces sits in the middle of its line.
  textNamed: {
    top: 0,
  },
  // Without a value the label takes the row's room; with one, the value takes what is left.
  textAlone: {
    flex: 1,
  },
  label: {
    ...theme.type.body,
    color: theme.colors.fg,
  },
  // Stands out from its hint, like a `CardSection` title, or next to a disc.
  labelStrong: {
    ...theme.type.bodyStrong,
  },
  // Names the value under it, which is what the row is for.
  labelOverValue: {
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
  labelNamed: {
    ...theme.type.rowTitle,
  },
  hint: {
    ...theme.type.caption,
    color: theme.colors.fgSecondary,
  },
  hintText: {
    ...theme.type.preview,
  },
  // Its own box: React Native's `Switch` aligns itself to the top of its parent.
  trailing: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: theme.space(2),
  },
  value: {
    flex: 1,
    top: theme.textDrop.md,
    textAlign: 'right',
    ...theme.type.label,
    color: theme.colors.fgSecondary,
  },
}));
