import { Linking } from 'react-native';

/** Opens Memlore's page in the Settings app, where a refused permission can be given back. */
export function openAppSettings(): void {
  void Linking.openSettings().catch(() => {});
}
