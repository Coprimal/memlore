import type { ReactNode } from 'react';
import { View } from 'react-native';
import { StyleSheet } from 'react-native-unistyles';

import { Card } from './Card';

/** Longer than the card's corner radius plus its shadow, so neither shows at a joint. */
const JOINT = 64;

/**
 * One list cell's slice of a `Card`, with the screen gutter around it. Each
 * row stays its own cell (a list may hold hundreds), so the card of a row that
 * is not the first or last runs past the slice, which clips it: the slices
 * join into one card.
 */
export function CardSlice(props: { first: boolean; last: boolean; children: ReactNode }) {
  return (
    <View style={[styles.slice, props.first && styles.first, props.last && styles.last]}>
      <Card slice style={[!props.first && styles.joinAbove, !props.last && styles.joinBelow]}>
        {props.children}
      </Card>
    </View>
  );
}

const styles = StyleSheet.create((theme) => ({
  slice: {
    overflow: 'hidden',
    paddingHorizontal: theme.layout.gutter,
  },
  // Room for the card's shadow, above and below.
  first: {
    paddingTop: theme.space(3),
  },
  last: {
    paddingBottom: theme.space(7),
  },
  joinAbove: {
    marginTop: -JOINT,
    paddingTop: JOINT,
  },
  joinBelow: {
    marginBottom: -JOINT,
    paddingBottom: JOINT,
  },
}));
