/**
 * Where the time of an entry's open goes: marks from the screen and from the editor's page in
 * one table, which the screen shows as the label of a tiny view (`open-timing`). Only in a build
 * bundled with the switch below; names and milliseconds only, nothing of the entry. Both bundles
 * load this file (the app's and the editor page's), so it imports nothing.
 */

// The whole expression, as written: the bundler replaces it with the value at build time.
export const OPEN_TIMING = process.env.EXPO_PUBLIC_MEMLORE_OPEN_TIMING === '1';

/** Milliseconds since 1970 by name: the two sides' own clocks start at different moments. */
export type OpenMarks = Record<string, number>;

export interface OpenTiming {
  marks: OpenMarks;
  /** Keeps the first time of a name. */
  mark: (name: string) => void;
  /** Marks taken elsewhere: the page's (`web.`) and the `touch`; anything else is left out. */
  add: (marks: OpenMarks | undefined) => void;
  /** "name=ms; name=ms; ...", oldest first and counted from it. */
  table: () => string;
}

/** `first` is marked now. */
export function startOpenTiming(first: string): OpenTiming {
  // Anchored once per open, so only the steady clock counts within it.
  const origin = Date.now() - performance.now();
  const marks: OpenMarks = { [first]: origin + performance.now() };
  return {
    marks,
    mark: (name) => {
      marks[name] ??= origin + performance.now();
    },
    add: (more) => {
      for (const [name, at] of Object.entries(more ?? {})) {
        if (!name.startsWith('web.') && name !== 'touch') continue;
        if (Number.isFinite(at)) marks[name] ??= at;
      }
    },
    table: () => {
      const start = Math.min(...Object.values(marks));
      return Object.entries(marks)
        .sort(([, a], [, b]) => a - b)
        .map(([name, at]) => `${name}=${Math.round(at - start)}`)
        .join('; ');
    },
  };
}
