import { type SFSymbol, SymbolView } from 'expo-symbols';
import { type ReactNode, useRef, useState } from 'react';
import {
  Pressable,
  type StyleProp,
  StyleSheet,
  useWindowDimensions,
  View,
  type ViewStyle,
} from 'react-native';
import Swipeable, {
  SwipeDirection,
  type SwipeableMethods,
} from 'react-native-gesture-handler/ReanimatedSwipeable';
import Animated, {
  type SharedValue,
  useAnimatedReaction,
  useAnimatedStyle,
  useSharedValue,
  withSpring,
} from 'react-native-reanimated';
import { scheduleOnRN } from 'react-native-worklets';

import { useTheme } from '@/src/hooks/useTheme';
import { t } from '@/src/i18n';
import { tapLight } from '@/src/lib/haptics';
import { POP_SPRING } from '@/src/theme/motion';

/** The part of the row a full swipe has to cross. */
const FULL_SWIPE = 0.5;
/** Sideways, before the row moves: past the list's own 10 pt, so a scroll that drifts stays a scroll. */
const DRAG_OFFSET = 16;

/**
 * A list card that slides off its two actions. To the right the favourite: open it and tap, or
 * swipe past half the row and let go. To the left the trash, which only a tap runs. The card
 * must have these as `accessibilityActions` too: a closed row's are hidden from VoiceOver.
 */
export function EntrySwipe(props: {
  favorite: boolean;
  onFavorite: () => void;
  onTrash: () => void;
  /** It opened; `close` shuts it, so that the list keeps one open. */
  onOpen: (close: () => void) => void;
  /** Margins: around the actions as well as the card. */
  style?: StyleProp<ViewStyle>;
  children: ReactNode;
}) {
  const { theme } = useTheme();
  const { width } = useWindowDimensions();
  const rowWidth = width - 2 * theme.layout.gutter;
  const row = useRef<SwipeableMethods>(null);
  const [open, setOpen] = useState<'favorite' | 'trash' | null>(null);
  // Past the full swipe now; and it was felt in this drag, however often it is crossed.
  const armed = useRef(false);
  const felt = useRef(false);
  // This drag began with the trash open: it can only close the row, however far it goes.
  const closing = useSharedValue(false);

  function arm(past: boolean) {
    armed.current = past;
    if (!past || felt.current) return;
    felt.current = true;
    tapLight();
  }

  function startDrag(fromTrash: boolean) {
    felt.current = false;
    closing.set(fromTrash);
  }

  function willOpen(direction: SwipeDirection) {
    const methods = row.current;
    if (!methods) return;
    if (direction === SwipeDirection.RIGHT && armed.current) {
      armed.current = false;
      props.onFavorite();
      methods.close();
      return;
    }
    setOpen(direction === SwipeDirection.RIGHT ? 'favorite' : 'trash');
    props.onOpen(methods.close);
  }

  return (
    <Swipeable
      ref={row}
      dragOffsetFromLeft={DRAG_OFFSET}
      dragOffsetFromRight={-DRAG_OFFSET}
      // There is nothing past the trash action.
      overshootRight={false}
      onSwipeableOpenStartDrag={() => startDrag(false)}
      // To the right, so off the trash.
      onSwipeableCloseStartDrag={(direction) => startDrag(direction === SwipeDirection.RIGHT)}
      onSwipeableWillOpen={willOpen}
      onSwipeableWillClose={() => setOpen(null)}
      containerStyle={[layers.row, props.style]}
      renderLeftActions={(_, translation) => (
        <Action
          testID="entry-swipe-favorite"
          side="left"
          symbol={props.favorite ? 'star.slash.fill' : 'star.fill'}
          label={t(props.favorite ? 'editor:pills.fav_remove' : 'editor:pills.fav_add')}
          material={theme.material.swipe.favorite}
          translation={translation}
          rowWidth={rowWidth}
          open={open === 'favorite'}
          closing={closing}
          onArm={arm}
          onPress={() => {
            tapLight();
            props.onFavorite();
            row.current?.close();
          }}
        />
      )}
      renderRightActions={(_, translation) => (
        <Action
          testID="entry-swipe-trash"
          side="right"
          symbol="trash.fill"
          label={t('mobile.entries.swipe_trash')}
          material={theme.material.swipe.trash}
          translation={translation}
          rowWidth={rowWidth}
          open={open === 'trash'}
          closing={closing}
          onPress={props.onTrash}
        />
      )}
    >
      {props.children}
    </Swipeable>
  );
}

/**
 * What the card uncovers: a plate that grows with the drag, always a gap away from the card, with
 * a round button in its middle. The plate is as wide as the row and slides out of a rounded
 * window, so only transforms move.
 */
function Action(props: {
  testID: string;
  side: 'left' | 'right';
  symbol: SFSymbol;
  label: string;
  material: { plate: ViewStyle; button: ViewStyle; ink: string };
  translation: SharedValue<number>;
  rowWidth: number;
  open: boolean;
  /** This drag cannot arm. */
  closing: SharedValue<boolean>;
  /** Called when the drag goes past the full swipe, and when it comes back. */
  onArm?: (past: boolean) => void;
  onPress: () => void;
}) {
  const { theme } = useTheme();
  const { translation, rowWidth, closing, onArm } = props;
  const { gap, swipe: size } = theme.layout;
  const sign = props.side === 'left' ? 1 : -1;
  const full = rowWidth * FULL_SWIPE;
  const pop = useSharedValue(1);

  useAnimatedReaction(
    () => onArm !== undefined && !closing.get() && translation.get() >= full,
    (past, before) => {
      if (onArm === undefined || past === (before ?? false)) return;
      pop.set(withSpring(past ? 1.3 : 1, POP_SPRING));
      scheduleOnRN(onArm, past);
    },
  );

  // Nothing at rest: a rounded card's edge would let it through.
  const shown = useAnimatedStyle(() => ({ opacity: sign * translation.get() > gap ? 1 : 0 }));
  const plate = useAnimatedStyle(() => ({
    transform: [{ translateX: translation.get() - sign * (gap + rowWidth) }],
  }));
  const button = useAnimatedStyle(() => {
    const visible = sign * translation.get() - gap;
    return {
      opacity: Math.min(1, Math.max(0, (visible - size * 0.3) / (size * 0.4))),
      transform: [{ translateX: (sign * (visible - size)) / 2 }, { scale: pop.get() }],
    };
  });

  const edge = props.side === 'left' ? { left: 0 } : { right: 0 };
  const { icon } = theme.control;
  const circle = { width: icon, height: icon, borderRadius: theme.shape.control };
  return (
    // Its width is how far the card opens.
    <View
      accessibilityElementsHidden={!props.open}
      style={[layers.action, props.side === 'left' ? { paddingRight: gap } : { paddingLeft: gap }]}
    >
      <Pressable
        testID={props.testID}
        accessibilityRole="button"
        accessibilityLabel={props.label}
        onPress={props.onPress}
        style={[layers.target, { width: size }]}
      >
        <Animated.View
          pointerEvents="none"
          style={[layers.window, edge, { width: rowWidth, borderRadius: theme.shape.panel }, shown]}
        >
          <Animated.View style={[layers.plate, plate]}>
            <View
              style={[layers.plate, { borderRadius: theme.shape.panel }, props.material.plate]}
            />
          </Animated.View>
          <Animated.View style={[layers.button, edge, { width: size }, button]}>
            <View style={[layers.circle, circle, props.material.button]}>
              <SymbolView
                name={props.symbol}
                tintColor={props.material.ink}
                size={theme.symbol.md}
              />
            </View>
          </Animated.View>
        </Animated.View>
      </Pressable>
    </View>
  );
}

// The colours and corners come from the live theme, not from a themed stylesheet: see `ui/Slab.tsx`.
const layers = StyleSheet.create({
  // The card's shadow, and the card as it leaves.
  row: { overflow: 'visible' },
  action: { alignSelf: 'stretch' },
  target: { flex: 1 },
  window: { position: 'absolute', top: 0, bottom: 0, overflow: 'hidden' },
  plate: { ...StyleSheet.absoluteFill },
  button: {
    position: 'absolute',
    top: 0,
    bottom: 0,
    alignItems: 'center',
    justifyContent: 'center',
  },
  circle: { alignItems: 'center', justifyContent: 'center' },
});
