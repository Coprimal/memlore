import type { SpeechPackListWire } from '../lib/tauri'
import { createSettingHook } from './createSettingHook'

export type SpeechLanguage = SpeechPackListWire['languages'][number]

/** The language that the user speaks, as a code of the speech catalog, or null.
 *  Device-local: the language packs are on this device only. */
const setting = createSettingHook<string | null>({
  key: 'speech_language',
  defaultValue: null,
  parse: (raw) => raw?.trim() || null,
  serialize: (value) => value ?? '',
  logLabel: 'useSpeechLanguage',
  ignoreHydrateAfterUserWrite: true,
})

/** Read `speech_language` from SQLite. Called after DB unlock. */
export const hydrateSpeechLanguage = setting.hydrate

/** The stored code. Pass it through `findSpeechLanguage` before using it. */
export function useSpeechLanguage(): string | null {
  return setting.useValue()
}

/** Non-reactive read. */
export const getSpeechLanguage = setting.get

/** Applies at once; rejects, and reverts, when the value could not be stored. */
export const setSpeechLanguage = setting.setValue

/** The chosen language with the pack that serves it. A code that the catalog does
 *  not have reads as "not chosen". */
export function findSpeechLanguage(
  code: string | null,
  languages: SpeechLanguage[],
): SpeechLanguage | null {
  return languages.find((language) => language.code === code) ?? null
}
