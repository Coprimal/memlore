/** The app's three looks, as the desktop's design systems (src/lib/designSystem.ts). */
export type Skin = 'clay' | 'clean' | 'signature';

/** In the order the picker shows them, the desktop's. */
export const SKINS = ['clay', 'clean', 'signature'] as const satisfies readonly Skin[];

/** A stored value that is missing, unknown or of another type is Clay, as on the desktop. */
export function coerceSkin(value: unknown): Skin {
  return SKINS.find((skin) => skin === value) ?? 'clay';
}
