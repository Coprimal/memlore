import { type ReactNode, useEffect, useLayoutEffect, useRef } from 'react';
import {
  KeyboardAvoidingView,
  Modal,
  Pressable,
  StyleSheet as NativeStyleSheet,
  useWindowDimensions,
  View,
  type ViewInstance,
} from 'react-native';
import { GestureDetector, usePanGesture } from 'react-native-gesture-handler';
import Animated, { useAnimatedStyle, useSharedValue, withSpring } from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';
import { scheduleOnRN } from 'react-native-worklets';

import { FormScroll } from '@/src/components/FormScreen';
import { noteActivity, useSessionEnding } from '@/src/hooks/useLockSession';
import { useReduceMotion } from '@/src/hooks/useReduceMotion';
import { useTheme } from '@/src/hooks/useTheme';
import { SHEET } from '@/src/theme/motion';

import { type SheetButton, SheetHeader } from './SheetHeader';

/** How far a flick carries on, in seconds of its speed (iOS's own deceleration). */
const THROW = 0.5;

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
   * Leaves the sheet: a tap on the backdrop, a swipe down or VoiceOver's escape gesture, unless
   * `locked` (and Android's back). It must close it: the swipe has already moved the card away.
   */
  onClose: () => void;
  /**
   * A tap on the backdrop and a swipe down do nothing (a password being typed). The escape gesture
   * then presses `left` (Cancel, Close) while it is enabled, or VoiceOver could not scrub out.
   */
  locked?: boolean;
  /** With `locked`: the escape gesture does nothing, as `left` does more than leave. */
  noEscape?: boolean;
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
 * (never by its content, which scrolls), also while it is still coming up. The children mount
 * while it is open. The card slides in and out while the system fades the whole; with Reduce
 * Motion it only fades.
 */
export function Sheet(props: Props) {
  // Read here, where it is known before the sheet opens.
  const reduceMotion = useReduceMotion();
  // A sheet whose screen a re-lock takes away goes with it, without a fade.
  const ending = useSessionEnding();
  return (
    <Modal
      visible={props.visible}
      transparent
      animationType={ending ? 'none' : 'fade'}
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
  const { onClose, slides, visible } = props;
  const card = useRef<ViewInstance>(null);
  const cardHeight = useSharedValue(height);
  // How far down the card is, whoever moves it: 0 in its place, its own height when it is away.
  const y = useSharedValue(slides ? height : 0);
  const grabbedAt = useSharedValue(0);

  // From just under the edge: from a whole screen down, a low sheet would be late.
  useLayoutEffect(() => {
    const measured = card.current?.getBoundingClientRect().height ?? 0;
    if (measured === 0) return;
    cardHeight.set(measured);
    if (slides) y.set(measured);
  }, []);
  // Also when it is opened again while it leaves: it turns round where it is.
  useEffect(() => {
    if (slides) y.set(withSpring(visible ? 0 : cardHeight.get(), SHEET));
    else if (visible) y.set(0);
  }, [visible]);

  const pan = usePanGesture({
    enabled: !props.locked && visible,
    activeOffsetY: 10,
    failOffsetX: [-20, 20],
    onActivate: () => {
      'worklet';
      grabbedAt.set(y.get());
    },
    onUpdate: (event) => {
      'worklet';
      y.set(Math.max(0, grabbedAt.get() + event.translationY));
    },
    onDeactivate: (event) => {
      'worklet';
      const velocity = event.velocityY;
      // Canceled: the system took the touch (a call, Notification Centre), nobody let go.
      if (!event.canceled && y.get() + velocity * THROW > cardHeight.get() / 2) {
        // On down with the finger's speed; the close that follows carries the same spring on.
        if (slides) y.set(withSpring(cardHeight.get(), { ...SHEET, velocity }));
        scheduleOnRN(onClose);
      } else {
        y.set(withSpring(0, { ...SHEET, velocity }));
      }
    },
  });
  const slide = useAnimatedStyle(() => ({ transform: [{ translateY: y.get() }] }));

  // The screen behind lights up as the card goes down.
  const shade = useAnimatedStyle(() => ({ opacity: Math.max(0, 1 - y.get() / cardHeight.get()) }));

  return (
    // A sheet that is leaving takes no second tap.
    <View
      pointerEvents={visible ? 'auto' : 'none'}
      style={styles.root}
      onTouchStartCapture={noteActivity}
    >
      {/* Not for VoiceOver: the title row has the button that closes the sheet. */}
      <Animated.View style={[layers.fill, shade]}>
        <Pressable
          accessible={false}
          disabled={props.locked}
          onPress={props.onClose}
          style={[layers.fill, { backgroundColor: theme.material.scrim }]}
        />
      </Animated.View>
      <Animated.View pointerEvents="box-none" style={[layers.over, slide]}>
        <View
          ref={card}
          testID={props.testID}
          onLayout={(event) => cardHeight.set(event.nativeEvent.layout.height)}
          accessibilityViewIsModal
          // Taken when it does nothing too, so that it never reaches the screen behind.
          onAccessibilityEscape={() => {
            if (!visible) return;
            if (!props.locked) onClose();
            else if (!props.noEscape && !props.left?.disabled) props.left?.onPress();
          }}
          style={[styles.card, props.tall && styles.tall]}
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
        </View>
      </Animated.View>
    </View>
  );
}

// Unistyles does not mix with an animated style in one array.
const layers = NativeStyleSheet.create({
  fill: { ...NativeStyleSheet.absoluteFill },
  over: { flex: 1, justifyContent: 'flex-end' },
});

const styles = StyleSheet.create((theme, rt) => ({
  root: {
    flex: 1,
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
