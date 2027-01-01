import { createContext, type ReactNode, useContext, useEffect, useRef } from 'react';
import {
  Keyboard,
  ScrollView,
  type ScrollViewInstance,
  type ScrollViewProps,
  TextInput,
  View,
  type ViewInstance,
} from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { ErrorText } from '@/src/components/ErrorText';
import { useReduceMotion } from '@/src/hooks/useReduceMotion';
import { useTheme } from '@/src/hooks/useTheme';

/** What a form asks of the scroll view it is in. */
type FormScroller = {
  /** By some points. */
  scrollUp: (by: number) => void;
  /** Of what shows of the form, in the window. */
  measureTop: (onTop: (y: number) => void) => void;
  /** iOS itself keeps the focused field above the keyboard. */
  followsKeyboard: boolean;
};

const Scroller = createContext<FormScroller>({
  scrollUp: () => {},
  measureTop: () => {},
  followsKeyboard: true,
});

/** Runs `reveal` now if the keyboard is up, and each time it has come up. */
function onKeyboardShown(reveal: () => void): () => void {
  reveal();
  const subscription = Keyboard.addListener('keyboardDidShow', reveal);
  return () => subscription.remove();
}

/**
 * A full screen with a form (vault, onboarding). The form hangs from the top
 * and the keyboard only adds room to scroll under it, so nothing moves when
 * the keyboard comes or goes: a button that re-centred with it slipped from
 * under the finger. What the user needs while typing must therefore fit above
 * the keyboard; on a small phone or with large text, `FormKeep` scrolls it there.
 * `centered` is for screens with no field.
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
  const { rt } = useTheme();
  const reduceMotion = useReduceMotion();
  const scroll = useRef<ScrollViewInstance>(null);
  const offset = useRef(0);

  const scroller: FormScroller = {
    scrollUp: (by) => scroll.current?.scrollTo({ y: offset.current + by, animated: !reduceMotion }),
    // A screen's form also runs under the status bar.
    measureTop: (onTop) =>
      scroll.current?.measureInWindow((_x, y) => onTop(Math.max(y, rt.insets.top))),
    followsKeyboard: props.automaticallyAdjustKeyboardInsets === true,
  };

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
      <Scroller.Provider value={scroller}>{children}</Scroller.Provider>
    </ScrollView>
  );
}

/**
 * For a sheet's form on a small phone, where the keyboard covers its lower fields and its
 * button: put what this returns on the form's view. A field that takes the focus
 * scrolls the form up until its end shows, or only until the field does when the form is too
 * high for both. `onScreen`: in a `FormScreen` instead, where iOS shows the field but not what is
 * under it.
 */
export function useFormReveal(onScreen = false) {
  const { theme } = useTheme();
  const { scrollUp, measureTop, followsKeyboard } = useContext(Scroller);
  const form = useRef<ViewInstance>(null);
  // The form's own field that last took the focus. A sheet over the form has fields of its own,
  // and their keyboard must not scroll what is behind it.
  const own = useRef<ReturnType<typeof TextInput.State.currentlyFocusedInput>>(null);

  function reveal() {
    const keyboard = Keyboard.metrics();
    const field = TextInput.State.currentlyFocusedInput();
    if (followsKeyboard !== onScreen || !keyboard || !field || field !== own.current) return;
    const room = theme.space(2);
    form.current?.measureInWindow((_x, y, _width, height) => {
      const hidden = y + height + room - keyboard.screenY;
      if (hidden <= 0) return;
      field.measureInWindow((_fieldX, fieldY, _fieldWidth, fieldHeight) => {
        measureTop((top) => {
          const fits = hidden <= fieldY - room - top;
          const by = fits ? hidden : fieldY + fieldHeight + room - keyboard.screenY;
          if (by > 0) scrollUp(by);
        });
      });
    });
  }
  const latest = useRef(reveal);
  latest.current = reveal;
  useEffect(() => onKeyboardShown(() => latest.current()), []);

  function onFocus() {
    own.current = TextInput.State.currentlyFocusedInput();
    reveal();
  }

  return { ref: form, onFocus };
}

/**
 * In a `FormCard` on a `FormScreen`: a field and the button it is for, which stay above the
 * keyboard together. Not the whole card: what comes under the button may be covered, and the form
 * must not move for it where the button already shows.
 */
export function FormKeep(props: { children: ReactNode }) {
  const reveal = useFormReveal(true);
  return (
    <View {...reveal} style={styles.keep}>
      {props.children}
    </View>
  );
}

/**
 * The form's error. Put it under the buttons, so that it comes and goes
 * without moving them. On a small phone that can be behind the keyboard: the
 * form then scrolls just enough to show it. `attempt` counts the form's submits: the same error
 * for another one is spoken again.
 */
export function FormError({ message, attempt }: { message: string | null; attempt?: number }) {
  const { theme } = useTheme();
  const { scrollUp } = useContext(Scroller);
  const box = useRef<ViewInstance>(null);

  useEffect(() => {
    if (!message) return;
    // The keyboard may also come up after the error.
    return onKeyboardShown(() => {
      const keyboard = Keyboard.metrics();
      if (!keyboard) return;
      box.current?.measureInWindow((_x, y, _width, height) => {
        const hidden = y + height + theme.space(2) - keyboard.screenY;
        if (hidden > 0) scrollUp(hidden);
      });
    });
  }, [message]);

  if (!message) return null;
  return (
    <View ref={box}>
      <ErrorText message={message} attempt={attempt} />
    </View>
  );
}

const styles = StyleSheet.create((theme, rt) => ({
  screen: {
    flex: 1,
    backgroundColor: theme.colors.page,
    // On the scroll view and not on its content: it stays put while the form scrolls.
    experimental_backgroundImage: theme.material.backdrop,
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
  // As `FormCard` spaces its own children.
  keep: {
    gap: theme.space(4),
  },
}));
