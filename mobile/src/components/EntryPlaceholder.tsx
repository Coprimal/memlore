import { Fragment } from 'react';
import { Pressable, type StyleProp, Text, type ViewStyle } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

/** About how much `content_text` the placeholder shows: a screenful and then some. */
const BODY_LIMIT = 4000;
/** How far back from the limit a word or line boundary is looked for. */
const BOUNDARY_WINDOW = 200;

/** `text` cut near `BODY_LIMIT`, at the last line break or space before it when one is close. */
export function placeholderBody(text: string): string {
  if (text.length <= BODY_LIMIT) return text;
  const head = text.slice(0, BODY_LIMIT);
  const lineEnd = head.lastIndexOf('\n');
  if (lineEnd >= BODY_LIMIT - BOUNDARY_WINDOW) return head.slice(0, lineEnd);
  const wordEnd = head.search(/\s\S*$/);
  if (wordEnd >= BODY_LIMIT - BOUNDARY_WINDOW) return head.slice(0, wordEnd);
  return head;
}

/**
 * The native stand-in for an entry's body: its plain text with the editor's
 * metrics (mobile/editor/editorCss.ts: its padding, its font, 1em between
 * paragraphs), so the editor can replace it without a jump. Not scrollable:
 * the text is clipped. `style` lets a screen lay it over the editor
 * (`StyleSheet.absoluteFill`); `onPress` gets a tap on it (the screen focuses
 * the editor once it is ready).
 */
export function EntryPlaceholder(props: {
  body: string | null;
  style?: StyleProp<ViewStyle>;
  onPress?: () => void;
}) {
  return (
    // Not one accessibility element: its texts stay readable on their own.
    <Pressable
      testID="entry-placeholder"
      accessible={false}
      disabled={!props.onPress}
      onPress={props.onPress}
      style={[styles.root, props.style]}
    >
      {props.body ? (
        // Each line of `content_text` is a paragraph. One text for them all: a
        // text of its own rounds its height up, which adds up down the page.
        <Text style={styles.text}>
          {props.body.split('\n').map((line, index) => (
            <Fragment key={index}>
              {index > 0 ? (
                <>
                  {'\n'}
                  <Text style={styles.gap}>{'\n'}</Text>
                </>
              ) : null}
              {line}
            </Fragment>
          ))}
        </Text>
      ) : null}
    </Pressable>
  );
}

const styles = StyleSheet.create((theme) => ({
  root: {
    flex: 1,
    overflow: 'hidden',
    backgroundColor: theme.colors.panel1,
  },
  // Absolute, so it can be taller than the box: laid out within it, the lines
  // at the cut lose the gaps between paragraphs.
  text: {
    position: 'absolute',
    top: 12,
    left: theme.space(5),
    right: theme.space(5),
    ...theme.type.prose,
    // The editor has them off (TipTap's base style).
    fontVariant: ['no-common-ligatures'],
    color: theme.colors.fg,
  },
  // An empty line 1em high.
  gap: {
    lineHeight: theme.type.prose.fontSize,
  },
}));
