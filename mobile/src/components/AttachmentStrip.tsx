import { type SFSymbol, SymbolView } from 'expo-symbols';
import { useCallback, useEffect, useRef, useState } from 'react';
import {
  ActivityIndicator,
  Animated,
  AppState,
  FlatList,
  Image,
  Pressable,
  Text,
  View,
} from 'react-native';
import { StyleSheet, useUnistyles } from 'react-native-unistyles';

import type { MediaTheme } from '@/editor/EntryEditorDom';
import type { MediaLabels } from '@/editor/mediaNodeView';
import type { EntryMedia, MediaPreview } from '@/modules/memlore-core';
import { ErrorText } from '@/src/components/ErrorText';
import { useDelayed } from '@/src/hooks/useDelayed';
import type { useEntryMedia } from '@/src/hooks/useEntryMedia';
import { activeLocale, t } from '@/src/i18n';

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
  /** The strip is the screen's last row: keep it above the home indicator. */
  atBottom: boolean;
  /** Smaller tiles, to leave room to write while the keyboard is up. */
  compact?: boolean;
};

/**
 * The entry's media under its editor, a tray with one row of tiles; nothing when there is
 * no media. A photo or a video shows its picture, anything else its name and
 * size. A tap dims its tile at once; the spinner comes only when the file
 * takes longer. A fade over what lies above it (the editor) ends its last line
 * softly.
 */
export function AttachmentStrip(props: Props) {
  const compact = props.compact ?? false;
  if (props.media.length === 0 && !props.error) return null;
  return (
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
              />
            )}
          />
        </View>
      ) : null}
    </View>
  );
}

function Tile(props: {
  testID: string;
  item: EntryMedia;
  opening: boolean;
  compact: boolean;
  loadPreview: LoadPreview;
  onPress: () => void;
}) {
  const { theme } = useUnistyles();
  const { item, opening, compact } = props;
  const kind = kindOf(item.fileType);
  const pictured = kind === 'image' || kind === 'video';
  const url = usePicture(item, pictured, props.loadPreview);
  const spinner = useDelayed(opening);
  const size = formatSize(item.fileSize);
  const detail = pictured ? t(`nav:media_gallery.badge.${kind}`) : size;

  return (
    <Pressable
      testID={props.testID}
      accessibilityRole="button"
      accessibilityLabel={detail ? `${item.fileName}, ${detail}` : item.fileName}
      accessibilityState={{ busy: opening }}
      onPress={props.onPress}
      style={({ pressed }) => [
        styles.tile,
        pictured ? styles.pictureTile : styles.fileTile,
        compact && (pictured ? styles.pictureTileCompact : styles.fileTileCompact),
        (pressed || opening) && styles.tilePressed,
      ]}
    >
      {pictured ? (
        <>
          {url ? (
            // Not expo-image, which would keep the decrypted picture in a disk cache.
            <Image source={{ uri: url }} resizeMode="cover" style={StyleSheet.absoluteFill} />
          ) : null}
          {spinner ? (
            <View style={styles.badge}>
              <Spinner />
            </View>
          ) : kind === 'video' ? (
            <View style={styles.badge}>
              <SymbolView name={SYMBOLS.video} tintColor={theme.colors.fg} size={12} />
            </View>
          ) : url ? null : (
            <SymbolView name={SYMBOLS.image} tintColor={theme.colors.fgSecondary} size={22} />
          )}
        </>
      ) : (
        <>
          <View style={styles.fileIcon}>
            {spinner ? (
              <Spinner />
            ) : (
              <SymbolView name={SYMBOLS[kind]} tintColor={theme.colors.fgSecondary} size={22} />
            )}
          </View>
          <View style={styles.fileText}>
            <Text
              style={[styles.fileName, compact && styles.fileNameCompact]}
              numberOfLines={1}
              ellipsizeMode="middle"
            >
              {item.fileName}
            </Text>
            {size && !compact ? (
              <Text style={styles.fileSize} numberOfLines={1}>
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
 * waiting for the list when it is not read yet. A reveal or re-lock drops the
 * pictures and asks for them again (`mediaEpoch`): an entry can show an item of
 * another entry, which may be hidden now.
 */
export function useEditorMedia(
  entryMedia: Pick<
    ReturnType<typeof useEntryMedia>,
    'media' | 'error' | 'loadPreview' | 'lockGeneration'
  >,
): {
  loadMedia: LoadPreview;
  mediaLabels: MediaLabels;
  mediaTheme: MediaTheme;
  mediaEpoch: number;
} {
  const { theme } = useUnistyles();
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
      badge: theme.colors.elevated,
      badgeIcon: theme.colors.fg,
      radius: theme.radii.sm,
    },
    mediaEpoch: entryMedia.lockGeneration,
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

/** Mounted once the delay has passed; it fades in. */
function Spinner() {
  const { theme } = useUnistyles();
  const opacity = useRef(new Animated.Value(0)).current;
  useEffect(() => {
    const fade = Animated.timing(opacity, { toValue: 1, duration: 200, useNativeDriver: true });
    fade.start();
    return () => fade.stop();
  }, [opacity]);
  return (
    <Animated.View testID="media-loading" style={{ opacity }}>
      <ActivityIndicator color={theme.colors.fgSecondary} />
    </Animated.View>
  );
}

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
    experimental_backgroundImage: `linear-gradient(0deg, ${theme.colors.panel1} 0%, ${theme.colors.panel1}00 100%)`,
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
    ...theme.clay.panel,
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
    ...theme.clay.well.rest,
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
  tilePressed: {
    opacity: 0.6,
  },
  badge: {
    width: theme.space(7),
    height: theme.space(7),
    alignItems: 'center',
    justifyContent: 'center',
    borderRadius: theme.space(3.5),
    backgroundColor: theme.colors.elevated,
  },
  fileIcon: {
    width: theme.space(6),
    alignItems: 'center',
  },
  fileText: {
    flex: 1,
    // Baloo 2 sits about 2 pt high in its line.
    top: theme.space(0.5),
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
