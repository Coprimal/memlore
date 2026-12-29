import type { BoxShadowValue } from 'react-native';

/**
 * An `elevation` level without its hard-edged layers. Clay's levels start with
 * an unblurred light layer 1 pt down, which on iOS shows as a pale line under
 * cards and buttons.
 */
export function raised(layers: readonly BoxShadowValue[]): BoxShadowValue[] {
  return layers.filter((layer) => layer.blurRadius !== 0);
}
