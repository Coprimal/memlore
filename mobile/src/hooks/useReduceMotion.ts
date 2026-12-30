import { useSyncExternalStore } from 'react';
import { AccessibilityInfo } from 'react-native';

// One subscription for the app, made by the first component that asks.
let known = false;
let subscribed = false;
const listeners = new Set<() => void>();

function apply(on: boolean) {
  if (on === known) return;
  known = on;
  for (const listener of [...listeners]) listener();
}

function subscribe(listener: () => void) {
  if (!subscribed) {
    subscribed = true;
    void AccessibilityInfo.isReduceMotionEnabled().then(apply);
    AccessibilityInfo.addEventListener('reduceMotionChanged', apply);
  }
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

const read = () => known;

/** The OS "Reduce Motion" setting, live. */
export function useReduceMotion(): boolean {
  return useSyncExternalStore(subscribe, read, read);
}
