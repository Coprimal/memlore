import { createContext, type ReactNode, useContext, useEffect, useRef } from 'react';
import {
  Keyboard,
  ScrollView,
  type ScrollViewInstance,
  type ScrollViewProps,
  View,
  type ViewInstance,
} from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { ErrorText } from '@/src/components/ErrorText';
import { useReduceMotion } from '@/src/hooks/useReduceMotion';
import { useTheme } from '@/src/hooks/useTheme';

/** Scrolls the form up by some points. */
const ScrollUp = createContext<(by: number) => void>(() => {});

/**
 * A full screen with a form (vault, onboarding). The form hangs from the top
 * and the keyboard only adds room to scroll under it, so nothing moves when
 * the keyboard comes or goes: a button that re-centred with it slipped from
 * under the finger. What the user needs while typing must therefore fit above
 * the keyboard. `centered` is for screens with no field.
 */
export function FormScreen(props: { centered?: boolean; children: ReactNode }) {
  return (
    <FormScroll
      style={styles.screen}
      contentContainerStyle={[styles.content, props.centered && styles.centered]}
      automaticallyAdjustKeyboardInsets
    >
      {props.children}
    </FormScroll>
  );
}

/**
 * The scroll view of a form: a tap acts at once with the keyboard up, and a
 * `FormError` in it scrolls into view.
 */
export function FormScroll({
  children,
  ...props
}: Pick<
  ScrollViewProps,
  'style' | 'contentContainerStyle' | 'automaticallyAdjustKeyboardInsets' | 'children'
>) {
  const reduceMotion = useReduceMotion();
  const scroll = useRef<ScrollViewInstance>(null);
  const offset = useRef(0);

  function scrollUp(by: number) {
    scroll.current?.scrollTo({ y: offset.current + by, animated: !reduceMotion });
  }

  return (
    <ScrollView
      {...props}
      ref={scroll}
      keyboardShouldPersistTaps="handled"
      scrollEventThrottle={16}
      onScroll={(event) => {
        offset.current = event.nativeEvent.contentOffset.y;
      }}
    >
      <ScrollUp.Provider value={scrollUp}>{children}</ScrollUp.Provider>
    </ScrollView>
  );
}

/**
 * The form's error. Put it under the buttons, so that it comes and goes
 * without moving them. On a small phone that can be behind the keyboard: the
 * form then scrolls just enough to show it.
 */
export function FormError({ message }: { message: string | null }) {
  const { theme } = useTheme();
  const scrollUp = useContext(ScrollUp);
  const box = useRef<ViewInstance>(null);

  useEffect(() => {
    if (!message) return;
    function reveal() {
      const keyboard = Keyboard.metrics();
      if (!keyboard) return;
      box.current?.measureInWindow((_x, y, _width, height) => {
        const hidden = y + height + theme.space(2) - keyboard.screenY;
        if (hidden > 0) scrollUp(hidden);
      });
    }
    reveal();
    // The keyboard may also come up after the error.
    const subscription = Keyboard.addListener('keyboardDidShow', reveal);
    return () => subscription.remove();
  }, [message]);

  if (!message) return null;
  return (
    <View ref={box}>
      <ErrorText message={message} />
    </View>
  );
}

const styles = StyleSheet.create((theme, rt) => ({
  screen: {
    flex: 1,
    backgroundColor: theme.colors.page,
  },
  content: {
    flexGrow: 1,
    gap: theme.space(4),
    paddingTop: rt.insets.top + theme.space(3),
    paddingBottom: rt.insets.bottom + theme.space(6),
    paddingHorizontal: theme.layout.gutter,
  },
  centered: {
    justifyContent: 'center',
  },
}));
