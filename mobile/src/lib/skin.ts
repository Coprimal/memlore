/** The app's four looks: the desktop's design systems (src/lib/designSystem.ts) and Onyx, the phone's own. */
export type Skin = 'clay' | 'clean' | 'signature' | 'onyx';

/** In the order the picker shows them: the desktop's, then the phone's own. */
export const SKINS = ['clay', 'clean', 'signature', 'onyx'] as const satisfies readonly Skin[];

/** A stored value that is missing, unknown (a newer version's skin) or of another type is Clay, as on the desktop. */
export function coerceSkin(value: unknown): Skin {
  return SKINS.find((skin) => skin === value) ?? 'clay';
}
