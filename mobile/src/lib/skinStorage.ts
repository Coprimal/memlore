import { Platform, Settings } from 'react-native';

import { coerceSkin, type Skin } from './skin';

/**
 * The choice is this phone's, not the vault's: it is read before the first
 * frame and before the unlock, never synced, and outlives a deleted vault.
 */
const KEY = 'memlore.designSystem';

// iOS only: NSUserDefaults, whose values React Native has in memory from launch.
// The Release build's server pass evaluates this module too, and has no Settings.
// TODO(later): Android needs its own synchronous storage (docs/LATER.md, M10).
export function readSkin(): Skin {
  return coerceSkin(Platform.OS === 'ios' ? Settings.get(KEY) : undefined);
}

export function writeSkin(skin: Skin): void {
  if (Platform.OS === 'ios') Settings.set({ [KEY]: skin });
}
