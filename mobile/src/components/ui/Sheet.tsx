import { type ReactNode, useEffect, useRef } from 'react';
import {
  Animated,
  Easing,
  KeyboardAvoidingView,
  Modal,
  Pressable,
  useWindowDimensions,
  View,
} from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

import { FormScroll } from '@/src/components/FormScreen';
import { noteActivity } from '@/src/hooks/useLockSession';
import { useReduceMotion } from '@/src/hooks/useReduceMotion';

import { type SheetButton, SheetHeader } from './SheetHeader';

const SLIDE_MS = 200;

type Props = {
  visible: boolean;
  title: string;
  left?: SheetButton;
  right?: SheetButton;
  /** In the title row, where the right button would be. */
  spinner?: boolean;
  /** On the card. */
  testID?: string;
  /** Leaves the sheet: a tap on the backdrop, unless `locked` (and Android's back). */
  onClose: () => void;
  /** A tap on the backdrop does nothing (a password being typed). */
  locked?: boolean;
  /** iOS: the sheet is gone. What shows another modal, or hides an outer one, waits for this. */
  onDismissed?: () => void;
  /**
   * Full height, with its top edge fixed. For every sheet with a text field:
   * one as tall as its content would move under the finger with the keyboard.
   */
  tall?: boolean;
  /**
   * The children bring their own list. It needs `keyboardShouldPersistTaps="handled"`
   * and the home indicator's room under its rows.
   */
  ownScroll?: boolean;
  children: ReactNode;
};

/**
 * The frame of the app's bottom sheets: a card over the dimmed screen, with a
 * grabber and a title row. The children mount while it is open. It opens with
 * a short slide and closes with the system's fade; with Reduce Motion both fade.
 */
export function Sheet(props: Props) {
  // Read here, where it is known before the sheet opens.
  const reduceMotion = useReduceMotion();
  return (
    <Modal
      visible={props.visible}
      transparent
      animationType="fade"
      onRequestClose={props.onClose}
      onDismiss={props.onDismissed}
    >
      <SheetFrame {...props} slides={!reduceMotion} />
    </Modal>
  );
}

function SheetFrame(props: Props & { slides: boolean }) {
  const { theme, rt } = useUnistyles();
  const { height } = useWindowDimensions();
  const offset = useRef(new Animated.Value(props.slides ? height : 0)).current;

  useEffect(() => {
    const slide = Animated.timing(offset, {
      toValue: 0,
      duration: SLIDE_MS,
      easing: Easing.out(Easing.cubic),
      // With the native driver, the card of a sheet opened from another sheet never showed.
      useNativeDriver: false,
    });
    slide.start();
    return () => slide.stop();
  }, [offset]);

  return (
    <View style={styles.root} onTouchStartCapture={noteActivity}>
      {/* Not for VoiceOver: the title row has the button that closes the sheet. */}
      <Pressable
        accessible={false}
        disabled={props.locked}
        onPress={props.onClose}
        style={[StyleSheet.absoluteFill, styles.backdrop]}
      />
      <Animated.View
        testID={props.testID}
        accessibilityViewIsModal
        style={[
          styles.card,
          props.tall && styles.tall,
          { transform: [{ translateY: offset }] },
        ]}
      >
        {/*
          Inside the card, which stays put and reaches under the keyboard. The
          list's own keyboard insets are no use here: they are worked out while
          the card slides in, and the form then opens scrolled.
        */}
        <KeyboardAvoidingView
          behavior="padding"
          // Without a field, a keyboard is another sheet's over this one.
          enabled={props.tall === true}
          // It measures itself from the card's top edge.
          keyboardVerticalOffset={rt.insets.top + theme.space(2)}
          style={props.tall ? styles.fill : styles.fit}
        >
          <View style={styles.grabber} />
          <SheetHeader
            title={props.title}
            left={props.left}
            right={props.right}
            spinner={props.spinner}
          />
          {props.ownScroll ? (
            props.children
          ) : (
            <FormScroll
              style={props.tall ? styles.fill : styles.fit}
              contentContainerStyle={styles.content}
            >
              {props.children}
            </FormScroll>
          )}
        </KeyboardAvoidingView>
      </Animated.View>
    </View>
  );
}

const styles = StyleSheet.create((theme, rt) => ({
  root: {
    flex: 1,
    justifyContent: 'flex-end',
  },
  // The darkest colour of each theme.
  backdrop: {
    backgroundColor: rt.colorScheme === 'dark' ? theme.colors.app : theme.colors.fg,
    opacity: rt.colorScheme === 'dark' ? 0.7 : 0.4,
  },
  card: {
    flexShrink: 1,
    marginTop: rt.insets.top + theme.space(2),
    overflow: 'hidden',
    // As on `Card`: what sets it off on a dark page.
    borderWidth: StyleSheet.hairlineWidth,
    borderBottomWidth: 0,
    borderColor: theme.colors.borderCard,
    borderTopLeftRadius: theme.radii['2xl'],
    borderTopRightRadius: theme.radii['2xl'],
    backgroundColor: theme.colors.elevated,
  },
  tall: {
    flex: 1,
  },
  grabber: {
    alignSelf: 'center',
    width: theme.space(9),
    height: theme.space(1.25),
    marginTop: theme.space(2),
    borderRadius: theme.space(1),
    backgroundColor: theme.colors.borderStrong,
  },
  // Fills the card, or is as high as its content up to the card's room.
  fill: {
    flex: 1,
  },
  fit: {
    flexGrow: 0,
    flexShrink: 1,
  },
  content: {
    gap: theme.space(3),
    paddingBottom: rt.insets.bottom + theme.space(4),
    paddingHorizontal: theme.space(5),
  },
}));
