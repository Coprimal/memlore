import { type SFSymbol, SymbolView } from 'expo-symbols';
import { useCallback, useEffect, useRef, useState } from 'react';
import {
  AppState,
  FlatList,
  Image,
  Pressable,
  StyleSheet as NativeStyleSheet,
  Text,
  View,
} from 'react-native';
import Animated from 'react-native-reanimated';
import { StyleSheet } from 'react-native-unistyles';

import type { MediaTheme } from '@/editor/EntryEditorDom';
import type { MediaLabels } from '@/editor/mediaNodeView';
import type { EntryMedia, MediaPreview } from '@/modules/memlore-core';
import { ErrorText } from '@/src/components/ErrorText';
import { Spinner } from '@/src/components/ui/Spinner';
import { useDelayed } from '@/src/hooks/useDelayed';
import type { useEntryMedia } from '@/src/hooks/useEntryMedia';
import { CONTROL_TEXT_CAP, useLargeText } from '@/src/hooks/useLargeText';
import { useTheme } from '@/src/hooks/useTheme';
import { activeLocale, t } from '@/src/i18n';
import { clockParts, formatClock, isVoiceMemoName } from '@/src/lib/voiceMemo';
import { FADE_IN, OPACITY_TRANSITION } from '@/src/theme/motion';

/** How long a node without a picture waits for the entry's list, for its shape. */
const LIST_WAIT_MS = 3000;

type LoadPreview = (mediaId: string) => Promise<MediaPreview>;

type Props = {
  /** In list order, inline and attached (the desktop's strip). */
  media: EntryMedia[];
  /** The item being opened, here or from the editor. */
  openingId: string | null;
  /** Shown above the tiles, even when there are none. */
  error: string | null;
  loadPreview: LoadPreview;
  onOpen: (mediaId: string) => void;
  /** A long press on a voice memo, or its VoiceOver action; `name` is its tile's. */
  onMemoMenu: (mediaId: string, name: string) => void;
  /** The strip is the screen's last row: keep it above the home indicator. */
  atBottom: boolean;
  /** Smaller tiles, to leave room to write while the keyboard is up. */
  compact?: boolean;
};

/**
 * The entry's media under its editor, a tray with one row of tiles; nothing when there is
 * no media. It fades in, as does each picture once it is decoded. A photo or a video shows its picture, anything else its name and
 * size, a voice memo what it is and its length. A tap dims its tile at once; the spinner comes only when the file
 * takes longer. A long press on a voice memo asks for its menu; nothing else has one. A fade
 * over what lies above it (the editor) ends its last line softly.
 */
export function AttachmentStrip(props: Props) {
  const compact = props.compact ?? false;
  if (props.media.length === 0 && !props.error) return null;
  return (
    <Animated.View entering={FADE_IN}>
      <View style={props.atBottom && styles.atBottom}>
        <View pointerEvents="none" style={styles.fade} />
        {props.error ? (
          <View style={styles.error}>
            <ErrorText message={props.error} />
          </View>
        ) : null}
        {props.media.length > 0 ? (
          <View style={styles.tray}>
            <FlatList
              testID="attachment-strip"
              horizontal
              showsHorizontalScrollIndicator={false}
              keyboardShouldPersistTaps="handled"
              // Only tiles near the screen are mounted, and so load a picture.
              initialNumToRender={6}
              windowSize={3}
              style={styles.list}
              contentContainerStyle={styles.content}
              data={props.media}
              extraData={`${props.openingId}|${compact}`}
              keyExtractor={(item) => item.id}
              renderItem={({ item, index }) => (
                <Tile
                  testID={`attachment-${index}`}
                  item={item}
                  opening={props.openingId === item.id}
                  compact={compact}
                  loadPreview={props.loadPreview}
                  onPress={() => props.onOpen(item.id)}
                  onMenu={
                    canDelete(item) ? (name) => props.onMemoMenu(item.id, name) : undefined
                  }
                />
              )}
            />
          </View>
        ) : null}
      </View>
    </Animated.View>
  );
}

function Tile(props: {
  testID: string;
  item: EntryMedia;
  opening: boolean;
  compact: boolean;
  loadPreview: LoadPreview;
  onPress: () => void;
  onMenu?: (name: string) => void;
}) {
  const { theme } = useTheme();
  const large = useLargeText();
  const { item, opening, compact, onMenu } = props;
  const kind = kindOf(item.fileType);
  const pictured = kind === 'image' || kind === 'video';
  const url = usePicture(item, pictured, props.loadPreview);
  const [decoded, setDecoded] = useState(false);
  const spinner = useDelayed(opening);
  // Its file name is an id, which says nothing.
  const memo = isVoiceMemoName(item.fileName);
  const name = memo ? t('editor:voice_memo.title') : item.fileName;
  // As in `formatSize`: it may be missing, and it comes from another device.
  const known = item.durationSeconds != null && item.durationSeconds >= 0;
  const length = memo && known ? item.durationSeconds : null;
  const size = length === null ? formatSize(item.fileSize) : formatClock(length);
  const spoken = length === null ? size : t('mobile.voice.time_spoken', clockParts(length));
  const detail = pictured ? t(`nav:media_gallery.badge.${kind}`) : spoken;

  return (
    <Pressable
      testID={props.testID}
      accessibilityRole="button"
      accessibilityLabel={detail ? `${name}, ${detail}` : name}
      accessibilityState={{ busy: opening }}
      accessibilityActions={onMenu && MEMO_ACTIONS}
      onAccessibilityAction={onMenu && (() => onMenu(name))}
      onPress={props.onPress}
      onLongPress={onMenu && (() => onMenu(name))}
      style={({ pressed }) => [
        styles.tile,
        pictured ? styles.pictureTile : styles.fileTile,
        compact && (pictured ? styles.pictureTileCompact : styles.fileTileCompact),
        large && !pictured && styles.fileTileLarge,
        (pressed || opening) && styles.tilePressed,
      ]}
    >
      {pictured ? (
        <>
          {url ? (
            // Not expo-image, which would keep the decrypted picture in a disk cache.
            <Animated.View style={[layers.fill, OPACITY_TRANSITION, { opacity: decoded ? 1 : 0 }]}>
              <Image
                source={{ uri: url }}
                resizeMode="cover"
                style={layers.fill}
                onLoad={() => setDecoded(true)}
              />
            </Animated.View>
          ) : null}
          {spinner ? (
            <View style={styles.badge}>
              <Spinner testID="media-loading" color={theme.colors.fgSecondary} />
            </View>
          ) : kind === 'video' ? (
            <View style={styles.badge}>
              <SymbolView name={SYMBOLS.video} tintColor={theme.colors.fg} size={12} />
            </View>
          ) : decoded ? null : (
            <SymbolView name={SYMBOLS.image} tintColor={theme.colors.fgSecondary} size={22} />
          )}
        </>
      ) : (
        <>
          <View style={styles.fileIcon}>
            {spinner ? (
              <Spinner testID="media-loading" color={theme.colors.fgSecondary} />
            ) : (
              <SymbolView name={SYMBOLS[kind]} tintColor={theme.colors.fgSecondary} size={22} />
            )}
          </View>
          <View style={styles.fileText}>
            <Text
              style={[styles.fileName, compact && styles.fileNameCompact]}
              // The tile is a control over the text: it grows, but not to half the screen.
              maxFontSizeMultiplier={CONTROL_TEXT_CAP}
              numberOfLines={large && !compact ? 3 : 1}
              ellipsizeMode="middle"
            >
              {name}
            </Text>
            {size && !compact ? (
              <Text
                style={styles.fileSize}
                maxFontSizeMultiplier={CONTROL_TEXT_CAP}
                numberOfLines={1}
              >
                {size}
              </Text>
            ) : null}
          </View>
        </>
      )}
    </Pressable>
  );
}

/**
 * The tile's picture, or null while there is none. Asked for again when the
 * file arrives on the phone, and after each return from the background (which
 * aborts a fetch: that reads as "no picture", not as an error).
 */
function usePicture(item: EntryMedia, enabled: boolean, loadPreview: LoadPreview): string | null {
  const [url, setUrl] = useState<string | null>(null);
  const { id, hasLocalFile } = item;
  useEffect(() => {
    if (!enabled || url !== null) return;
    let active = true;
    let loading = false;
    // The app went to the background since the last load started.
    let away = false;
    const load = async () => {
      loading = true;
      away = false;
      let next: string | null = null;
      try {
        next = (await loadPreview(id)).dataUrl ?? null;
      } catch {
        // The tile keeps its icon; a tap says why.
      }
      loading = false;
      if (!active) return;
      if (next?.startsWith('data:image/')) setUrl(next);
      // The abort can arrive after the return.
      else if (away && AppState.currentState === 'active') void load();
    };
    void load();
    const appState = AppState.addEventListener('change', (state) => {
      if (state === 'background') away = true;
      else if (state === 'active' && away && !loading) void load();
    });
    return () => {
      active = false;
      appState.remove();
    };
  }, [id, hasLocalFile, enabled, url, loadPreview]);
  return url;
}

/**
 * What a screen gives `EntryEditorDom` to draw the entry's media:
 * `useEntryMedia`'s pictures, the labels and the theme's colours. A node with
 * no picture gets its shape from the entry's list (native sends no size then),
 * waiting for the list when it is not read yet. A reveal, a lock or a refusal
 * after a sync drops the pictures and asks for them again (`mediaEpoch`): an
 * entry can show an item of another entry, which may be hidden now.
 */
export function useEditorMedia(
  entryMedia: Pick<
    ReturnType<typeof useEntryMedia>,
    'media' | 'error' | 'loadPreview' | 'pictureEpoch'
  >,
): {
  loadMedia: LoadPreview;
  mediaLabels: MediaLabels;
  mediaTheme: MediaTheme;
  mediaEpoch: number;
} {
  const { theme } = useTheme();
  const { media, error, loadPreview } = entryMedia;
  const list = useRef(media);
  // The list was read, or its read failed.
  const settled = useRef(false);
  const waiters = useRef(new Set<() => void>());

  // A node that has an answer has a row, so an empty list is one not read yet.
  useEffect(() => {
    list.current = media;
    settled.current = media.length > 0 || error;
    if (!settled.current) return;
    for (const done of [...waiters.current]) done();
  }, [media, error]);

  const loadMedia = useCallback(
    async (mediaId: string): Promise<MediaPreview> => {
      const preview = await loadPreview(mediaId);
      if (preview.source !== 'none') return preview;
      if (!settled.current) {
        await new Promise<void>((resolve) => {
          const done = () => {
            clearTimeout(timer);
            waiters.current.delete(done);
            resolve();
          };
          const timer = setTimeout(done, LIST_WAIT_MS);
          waiters.current.add(done);
        });
      }
      const row = list.current.find((item) => item.id === mediaId);
      return { ...preview, width: row?.width ?? null, height: row?.height ?? null };
    },
    [loadPreview],
  );

  return {
    loadMedia,
    mediaLabels: MEDIA_LABELS,
    mediaTheme: {
      surface: theme.colors.surfaceControl,
      text: theme.colors.fgSecondary,
      badge: theme.colors.card,
      badgeIcon: theme.colors.fg,
      radius: theme.radii.sm,
    },
    mediaEpoch: entryMedia.pictureEpoch,
  };
}

const MEDIA_LABELS: MediaLabels = {
  tapToLoad: t('mobile.media.tap_to_load'),
  error: t('mobile.media.load_failed'),
  missing: t('editor:media_attachment.not_found'),
  audio: t('nav:media_gallery.badge.audio'),
  photo: t('nav:media_gallery.badge.image'),
  video: t('nav:media_gallery.badge.video'),
};

/** The only one: it opens the menu, as the long press does. */
const MEMO_ACTIONS = [{ name: 'delete', label: t('mobile.voice.delete') }];

/** The engine's rule for `deleteAudioMemo`: a recording that no text shows. */
function canDelete(item: EntryMedia): boolean {
  return item.insertionMode === 'attached' && item.fileType === 'audio/wav';
}

type Kind = 'image' | 'video' | 'audio' | 'file';

const SYMBOLS: Record<Kind, SFSymbol> = {
  image: 'photo',
  video: 'play.fill',
  audio: 'waveform',
  file: 'doc',
};

/** The same rule as native (`MediaBridge.swift`): an SVG is a plain file, never drawn. */
function kindOf(fileType: string): Kind {
  const type = fileType.toLowerCase();
  if (type.startsWith('image/svg')) return 'file';
  if (type.startsWith('image/')) return 'image';
  if (type.startsWith('video/')) return 'video';
  if (type.startsWith('audio/')) return 'audio';
  return 'file';
}

const sizeFormat = new Intl.NumberFormat(activeLocale, { maximumFractionDigits: 1 });
const SIZE_UNITS = ['B', 'KB', 'MB', 'GB'];

/** Desktop `formatBytes` (src/lib/numbers.ts); null when the size is not known. */
function formatSize(bytes: number | null): string | null {
  // `== null`: a nil field may arrive missing. The number comes from another device.
  if (bytes == null || !(bytes >= 0)) return null;
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < SIZE_UNITS.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${sizeFormat.format(value)} ${SIZE_UNITS[unit]}`;
}

// Unistyles does not mix with an animated style in one array.
const layers = NativeStyleSheet.create({
  fill: { ...NativeStyleSheet.absoluteFill },
});

const styles = StyleSheet.create((theme, rt) => ({
  atBottom: {
    paddingBottom: rt.insets.bottom,
  },
  fade: {
    position: 'absolute',
    bottom: '100%',
    left: 0,
    right: 0,
    height: theme.space(4),
    experimental_backgroundImage: `linear-gradient(0deg, ${theme.colors.paper} 0%, ${theme.colors.paper}00 100%)`,
  },
  error: {
    paddingVertical: theme.space(2),
    paddingHorizontal: theme.space(5),
  },
  // As wide as its tiles, up to the screen's margins: they then scroll in it.
  tray: {
    alignSelf: 'flex-start',
    maxWidth: '100%',
    paddingTop: theme.space(1),
    paddingBottom: theme.space(2),
    paddingHorizontal: theme.layout.gutter,
  },
  list: {
    flexGrow: 0,
    borderRadius: theme.shape.tile + theme.space(2),
    ...theme.material.panel,
  },
  content: {
    alignItems: 'center',
    gap: theme.space(2),
    padding: theme.space(2),
  },
  tile: {
    alignItems: 'center',
    justifyContent: 'center',
    overflow: 'hidden',
    borderRadius: theme.shape.tile,
    ...theme.material.well.rest,
  },
  pictureTile: {
    width: theme.space(18),
    height: theme.space(18),
  },
  pictureTileCompact: {
    width: theme.space(12),
    height: theme.space(12),
  },
  // It grows with larger text.
  fileTile: {
    width: theme.space(48),
    minHeight: theme.space(18),
    flexDirection: 'row',
    gap: theme.space(2),
    paddingVertical: theme.space(1),
    paddingHorizontal: theme.space(3),
  },
  fileTileCompact: {
    width: theme.space(36),
    minHeight: theme.space(12),
  },
  // Room for a word of a name on each line; a part of the next tile still shows.
  fileTileLarge: {
    width: theme.space(68),
  },
  tilePressed: {
    opacity: 0.6,
  },
  badge: {
    width: theme.space(7),
    height: theme.space(7),
    alignItems: 'center',
    justifyContent: 'center',
    borderRadius: theme.space(3.5),
    backgroundColor: theme.colors.card,
  },
  fileIcon: {
    width: theme.space(6),
    alignItems: 'center',
  },
  fileText: {
    flex: 1,
    top: theme.textDrop.md,
  },
  fileName: {
    ...theme.type.label,
    color: theme.colors.fg,
  },
  fileNameCompact: {
    ...theme.type.caption,
  },
  fileSize: {
    ...theme.type.caption,
    color: theme.colors.fgSecondary,
  },
}));
