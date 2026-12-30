import { UnistylesRuntime } from 'react-native-unistyles';

import { useTheme } from '@/src/hooks/useTheme';
import type { Skin } from '@/src/lib/skin';
import { writeSkin } from '@/src/lib/skinStorage';
import { SKIN_THEMES } from '@/src/theme/unistyles';

/**
 * Turns the whole app over at once, then stores the choice. The
 * adaptive `light` and `dark` stay the only two themes, so light and dark go on
 * following the phone: what changes is what they hold.
 */
export function setSkin(skin: Skin): void {
  UnistylesRuntime.updateTheme('light', () => SKIN_THEMES[skin].light);
  UnistylesRuntime.updateTheme('dark', () => SKIN_THEMES[skin].dark);
  writeSkin(skin);
}

/** The skin on screen. For the picker alone: anything else draws what the theme says. */
export function useSkin(): Skin {
  return useTheme().theme.name;
}
