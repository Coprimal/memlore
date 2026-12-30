import type { Emotion } from '@/modules/memlore-core';

/** Worst to best, the order every picker shows. */
export const EMOTIONS: readonly Emotion[] = ['bad', 'neutral', 'good'];

/** The desktop's faces (src/components/common/emotions.ts). */
export const EMOTION_EMOJI: Record<Emotion, string> = {
  bad: '😞',
  neutral: '😐',
  good: '😊',
};
