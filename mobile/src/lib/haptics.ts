import * as Haptics from 'expo-haptics';

// One per user action, in the frame of what it is about, and never the only sign of it.
// Each does nothing where there is no haptic engine (the calls reject).
const quietly = (played: Promise<void>) => void played.catch(() => {});

/** A choice was taken: a favourite, a mood, a chip, a new entry. */
export function tapLight(): void {
  quietly(Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light));
}

/** Something the user waited for is done. */
export function success(): void {
  quietly(Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success));
}

/** Refused: a wrong password. */
export function warning(): void {
  quietly(Haptics.notificationAsync(Haptics.NotificationFeedbackType.Warning));
}
