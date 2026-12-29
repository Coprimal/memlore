import type { BoxShadowValue } from 'react-native';

/**
 * An `elevation` level without its hard-edged layers. Clay's levels start with
 * an unblurred light layer 1 pt down, which on iOS shows as a pale line under
 * cards and buttons.
 */
export function raised(layers: readonly BoxShadowValue[]): readonly BoxShadowValue[] {
  // The web pass that bundles the DOM editor turns theme arrays into plain objects.
  if (!Array.isArray(layers)) return layers;
  return layers.filter((layer) => layer.blurRadius !== 0);
}
