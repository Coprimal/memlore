import { SymbolView } from 'expo-symbols';
import { Text, useWindowDimensions, View } from 'react-native';
import Animated from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import { useAnnounce } from '@/src/hooks/useAnnounce';
import { useTheme } from '@/src/hooks/useTheme';
import { FADE_IN } from '@/src/theme/motion';

/** A message in a box of its tone, after a symbol; it fades in. `testID` is on the text. */
export function NoticeBox(props: {
  tone: 'warning' | 'danger';
  text: string;
  testID?: string;
  numberOfLines?: number;
  /** Spoken when it appears and when its text changes: an error, not a warning that is always there. */
  announce?: boolean;
  /** With `announce`: another number speaks the same text again (a form's count of its submits). */
  attempt?: number;
}) {
  const { theme } = useTheme();
  const { fontScale } = useWindowDimensions();
  const warning = props.tone === 'warning';
  // Here, above the view with the key: another skin does not say it again.
  useAnnounce(props.announce ? props.text : null, props.attempt);
  return (
    // A new one for another skin: what is under an animated view is not repainted.
    <Animated.View key={theme.name} entering={FADE_IN}>
      <View style={[styles.box, warning ? styles.warning : styles.danger]}>
        {/* Hidden: the text says it. In the middle of its first line. */}
        <View
          accessibilityElementsHidden
          style={[styles.symbol, { height: theme.type.label.lineHeight * fontScale }]}
        >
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
    </Animated.View>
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
  symbol: {
    justifyContent: 'center',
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
