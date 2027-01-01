import { useEffect, useRef } from 'react';
import { AccessibilityInfo } from 'react-native';

type Announcement = { message: string | null; attempt?: number };

/** Whether `next` is news after `last`: another text, or the same one for another attempt. */
export function shouldSpeak(last: Announcement, next: Announcement): boolean {
  if (!next.message) return false;
  return next.message !== last.message || next.attempt !== last.attempt;
}

/**
 * Speaks `message` with VoiceOver when it appears or changes to another text. Null is silent, and
 * forgets what was said: the same text after it is spoken again. So is the same text with another
 * `attempt`: a form that refuses the same thing twice sets the same text, which changes nothing
 * on its own. Call it above any view that is mounted anew for another skin, or the switch speaks.
 */
export function useAnnounce(message: string | null, attempt?: number): void {
  // An effect can run twice for one message.
  const last = useRef<Announcement>({ message: null });
  useEffect(() => {
    const next = { message, attempt };
    const speak = shouldSpeak(last.current, next);
    last.current = next;
    if (message && speak) AccessibilityInfo.announceForAccessibility(message);
  }, [message, attempt]);
}
