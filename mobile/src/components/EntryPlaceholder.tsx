import { Fragment } from 'react';
import { Pressable, type StyleProp, Text, View, type ViewStyle } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { mediaRatio } from '@/editor/mediaShape';
import type { InlineMedia } from '@/modules/memlore-core';
import { useTheme } from '@/src/hooks/useTheme';
import { t } from '@/src/i18n';
import { useEditorTheme } from '@/src/theme/editorTheme';
import { typeCap } from '@/src/theme/unistyles';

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
 * paragraphs), so the editor can replace it without a jump. Its inline media
 * are empty boxes of the shape the editor gives them (mediaNodeView.ts), so the
 * text under them stays where it is too. Not scrollable: the text is clipped. An empty
 * entry shows the editor's hint in the place of its first line.
 * `style` lets a screen lay it over the editor (`StyleSheet.absoluteFill`);
 * `onPress` gets a tap on it (the screen focuses the editor once it is ready).
 */
export function EntryPlaceholder(props: {
  body: string | null;
  /** Where they stand between the lines of `body`, in order. */
  media?: InlineMedia[];
  /** `body` is only the start of the entry's text (`placeholderBody` cut it). */
  cut?: boolean;
  /** The entry was read, has nothing in it and can be written in: the hint shows. */
  empty?: boolean;
  style?: StyleProp<ViewStyle>;
  onPress?: () => void;
}) {
  // A margin does not grow with the phone's text size by itself, as the texts here do.
  const { fontSize } = useEditorTheme();
  // The editor's text stops growing there (`useEditorTheme`): so does its stand-in.
  const cap = typeCap(useTheme().theme.type.prose.fontSize);
  return (
    // Not one accessibility element: its texts stay readable on their own.
    <Pressable
      testID="entry-placeholder"
      accessible={false}
      disabled={!props.onPress}
      onPress={props.onPress}
      style={[styles.root, props.style]}
    >
      <View style={styles.page}>
        {props.empty ? (
          <Text maxFontSizeMultiplier={cap} style={[styles.text, styles.hint]}>
            {t('editor:placeholder')}
          </Text>
        ) : null}
        {blocksOf(props.body ?? '', props.media ?? [], props.cut ?? false).map((block, index) => {
          const first = index === 0;
          if (typeof block === 'string') {
            return (
              <Text
                key={index}
                maxFontSizeMultiplier={cap}
                style={[styles.text, !first && { marginTop: fontSize }]}
              >
                {block.split('\n').map((line, row) => (
                  <Fragment key={row}>
                    {row > 0 ? (
                      <>
                        {'\n'}
                        <Text maxFontSizeMultiplier={cap} style={styles.gap}>
                          {'\n'}
                        </Text>
                      </>
                    ) : null}
                    {line}
                  </Fragment>
                ))}
              </Text>
            );
          }
          return block.node === 'audio' ? (
            <View key={index} style={[styles.audio, !first && styles.afterBlock]}>
              <Text maxFontSizeMultiplier={cap} style={styles.audioLabel}>
                {t('nav:media_gallery.badge.audio')}
              </Text>
            </View>
          ) : (
            <View
              key={index}
              style={[
                styles.picture,
                !first && styles.afterBlock,
                { aspectRatio: mediaRatio(block.node, block.width, block.height) },
              ]}
            />
          );
        })}
      </View>
    </Pressable>
  );
}

/**
 * The body cut at its media: each line of `content_text` is a paragraph, and
 * the lines between two media stay one text (a text of its own rounds its
 * height up, which adds up down the page). Media past the end of a cut body
 * are left out; past the end of a whole one, where `content_text` lost its last
 * empty paragraphs, they come after the text.
 */
function blocksOf(body: string, media: InlineMedia[], cut: boolean): (string | InlineMedia)[] {
  const lines = body === '' ? [] : body.split('\n');
  const blocks: (string | InlineMedia)[] = [];
  let from = 0;
  for (const item of media) {
    if (cut && item.line > lines.length) break;
    const line = Math.min(item.line, lines.length);
    if (line > from) blocks.push(lines.slice(from, line).join('\n'));
    blocks.push(item);
    from = Math.max(from, line);
  }
  if (from < lines.length) blocks.push(lines.slice(from).join('\n'));
  return blocks;
}

const styles = StyleSheet.create((theme) => ({
  root: {
    flex: 1,
    overflow: 'hidden',
    backgroundColor: theme.colors.paper,
  },
  // Absolute, so it can be taller than the box: laid out within it, the lines
  // at the cut lose the gaps between paragraphs.
  page: {
    position: 'absolute',
    top: 12,
    left: theme.space(5),
    right: theme.space(5),
  },
  text: {
    ...theme.type.prose,
    // The editor has them off (TipTap's base style).
    fontVariant: ['no-common-ligatures'],
    color: theme.colors.fg,
  },
  // `--editor-muted`.
  hint: {
    color: theme.colors.fgMuted,
  },
  // An empty line 1em high.
  gap: {
    lineHeight: theme.type.prose.fontSize,
  },
  // The editor's margins, collapsed: 1em above a paragraph (inline), 12 px above media.
  afterBlock: {
    marginTop: 12,
  },
  picture: {
    width: '100%',
    borderRadius: theme.radii.sm,
    backgroundColor: theme.colors.surfaceControl,
  },
  audio: {
    alignSelf: 'flex-start',
    paddingVertical: 8,
    paddingHorizontal: 16,
    borderRadius: theme.radii.sm,
    backgroundColor: theme.colors.surfaceControl,
  },
  audioLabel: {
    ...theme.type.preview,
    // The editor's own size (mediaNodeView.ts), not a list preview's.
    fontSize: 15,
    lineHeight: 22.5,
    color: theme.colors.fgSecondary,
  },
}));
