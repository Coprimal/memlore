import { UnistylesRuntime } from 'react-native-unistyles';

import { useTheme } from '@/src/hooks/useTheme';
import type { Skin } from '@/src/lib/skin';
import { writeSkin } from '@/src/lib/skinStorage';
import { SKIN_THEMES } from '@/src/theme/unistyles';

/** Runs `swap` while the app is covered. */
type SkinFade = (swap: () => void) => void;

/** `ui/SkinCover`'s, while it is mounted. */
let fade: SkinFade | null = null;

export function registerSkinFade(next: SkinFade): () => void {
  fade = next;
  return () => {
    if (fade === next) fade = null;
  };
}

/**
 * Stores the choice, then turns the whole app over, under a short fade. `dark` stays the
 * only theme: what changes is what it holds.
 */
export function setSkin(skin: Skin): void {
  writeSkin(skin);
  const swap = () => UnistylesRuntime.updateTheme('dark', () => SKIN_THEMES[skin]);
  if (fade) fade(swap);
  else swap();
}

/** The skin on screen. For the picker alone: anything else draws what the theme says. */
export function useSkin(): Skin {
  return useTheme().theme.name;
}
