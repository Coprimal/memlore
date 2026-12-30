import { useUnistyles } from 'react-native-unistyles';

/**
 * `useUnistyles`, always subscribed. It follows a change of theme only once a render has
 * read something off `theme`: a component that reads it behind a condition (a check mark,
 * a spinner) would otherwise show the old theme's colour the first time it does.
 */
export function useTheme() {
  // The compiler would drop a read whose value is not used.
  'use no memo';
  const live = useUnistyles();
  void live.theme.name;
  return live;
}
