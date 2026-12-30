import { type ReactNode, useEffect, useRef } from 'react';
import {
  Animated,
  Easing,
  KeyboardAvoidingView,
  Modal,
  Pressable,
  StyleSheet as NativeStyleSheet,
  useWindowDimensions,
  View,
} from 'react-native';
import { GestureDetector, usePanGesture } from 'react-native-gesture-handler';
import Reanimated, { useAnimatedStyle, useSharedValue, withSpring } from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';
import { scheduleOnRN } from 'react-native-worklets';

import { FormScroll } from '@/src/components/FormScreen';
import { noteActivity } from '@/src/hooks/useLockSession';
import { useReduceMotion } from '@/src/hooks/useReduceMotion';
import { useTheme } from '@/src/hooks/useTheme';

import { type SheetButton, SheetHeader } from './SheetHeader';

const SLIDE_MS = 200;
/** How far a flick carries on, in seconds of its speed (iOS's own deceleration). */
const THROW = 0.5;
const SETTLE = { duration: 350, dampingRatio: 1 };

type Props = {
  visible: boolean;
  title: string;
  left?: SheetButton;
  right?: SheetButton;
  /** In the title row, where the right button would be. */
  spinner?: boolean;
  /** On the card. */
  testID?: string;
  /**
   * Leaves the sheet: a tap on the backdrop or a swipe down, unless `locked` (and Android's
   * back). It must close it: the swipe has already moved the card away.
   */
  onClose: () => void;
  /** A tap on the backdrop and a swipe down do nothing (a password being typed). */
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
 * The frame of the app's bottom sheets: a panel over the dimmed screen, with a
 * title row, and a grabber unless it is `locked`: it can then be dragged down and away by its top
 * (never by its content, which scrolls). The children mount while it is open. It opens with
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
  const { theme, rt } = useTheme();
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

  // How far the finger has dragged the card down; under the slide, which is not the finger's.
  const drag = useSharedValue(0);
  const cardHeight = useSharedValue(height);
  // Opened again while it was leaving.
  useEffect(() => {
    if (props.visible) drag.set(0);
  }, [props.visible]);
  const { onClose, slides } = props;
  const pan = usePanGesture({
    enabled: !props.locked,
    activeOffsetY: 10,
    failOffsetX: [-20, 20],
    onUpdate: (event) => {
      'worklet';
      drag.set(Math.max(0, event.translationY));
    },
    onDeactivate: (event) => {
      'worklet';
      const velocity = event.velocityY;
      // Canceled: the system took the touch (a call, Notification Centre), nobody let go.
      if (!event.canceled && event.translationY + velocity * THROW > cardHeight.get() / 2) {
        // On down with the finger's speed, while the system fades the rest.
        if (slides) drag.set(withSpring(height, { ...SETTLE, velocity }));
        scheduleOnRN(onClose);
      } else {
        drag.set(withSpring(0, { ...SETTLE, velocity }));
      }
    },
  });
  const dragged = useAnimatedStyle(() => ({ transform: [{ translateY: drag.get() }] }));

  return (
    <View style={styles.root} onTouchStartCapture={noteActivity}>
      {/* Not for VoiceOver: the title row has the button that closes the sheet. */}
      <Pressable
        accessible={false}
        disabled={props.locked}
        onPress={props.onClose}
        style={[StyleSheet.absoluteFill, styles.backdrop]}
      />
      <Reanimated.View pointerEvents="box-none" style={[layers.over, dragged]}>
        <Animated.View
          testID={props.testID}
          onLayout={(event) => cardHeight.set(event.nativeEvent.layout.height)}
          accessibilityViewIsModal
          style={[styles.card, props.tall && styles.tall, { transform: [{ translateY: offset }] }]}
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
            <GestureDetector gesture={pan}>
              <View collapsable={false}>
                {props.locked ? null : <View style={styles.grabber} />}
                <SheetHeader
                  title={props.title}
                  left={props.left}
                  right={props.right}
                  spinner={props.spinner}
                />
              </View>
            </GestureDetector>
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
      </Reanimated.View>
    </View>
  );
}

// Unistyles does not mix with an animated style in one array.
const layers = NativeStyleSheet.create({
  over: { flex: 1, justifyContent: 'flex-end' },
});

const styles = StyleSheet.create((theme, rt) => ({
  root: {
    flex: 1,
  },
  backdrop: {
    backgroundColor: theme.material.scrim,
  },
  card: {
    flexShrink: 1,
    marginTop: rt.insets.top + theme.space(2),
    overflow: 'hidden',
    ...theme.material.sheet,
    borderTopLeftRadius: theme.shape.sheet,
    borderTopRightRadius: theme.shape.sheet,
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
    gap: theme.space(4),
    // Above, room for a card's shadow; below, for a button's.
    paddingTop: theme.space(3),
    paddingBottom: rt.insets.bottom + theme.space(6),
    paddingHorizontal: theme.layout.gutter,
  },
}));
