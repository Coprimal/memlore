import { useEffect, useState } from 'react';
import { AccessibilityInfo } from 'react-native';

// The last answer, so a component mounted later starts from it.
let known = false;

/** The OS "Reduce Motion" setting, live. */
export function useReduceMotion(): boolean {
  const [reduce, setReduce] = useState(known);
  useEffect(() => {
    let active = true;
    const apply = (on: boolean) => {
      known = on;
      if (active) setReduce(on);
    };
    void AccessibilityInfo.isReduceMotionEnabled().then(apply);
    const subscription = AccessibilityInfo.addEventListener('reduceMotionChanged', apply);
    return () => {
      active = false;
      subscription.remove();
    };
  }, []);
  return reduce;
}
