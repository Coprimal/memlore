import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'
import { speechLanguageName } from './speechLanguageNames'

const CATALOG = '../../src-tauri/crates/memlore-engine/src/ai/speech/catalog.json'

describe('speechLanguageName', () => {
  it('names every language of the catalog, each one differently', () => {
    const catalog = JSON.parse(readFileSync(resolve(__dirname, CATALOG), 'utf8')) as {
      packs: { languages: string[] }[]
    }
    const codes = [...new Set(catalog.packs.flatMap((pack) => pack.languages))]
    expect(codes.length).toBeGreaterThan(0)
    for (const locale of ['en', 'vi']) {
      const names = codes.map((code) => speechLanguageName(code, locale))
      expect(new Set(names).size).toBe(codes.length)
      expect(names.filter((name) => codes.includes(name))).toEqual([])
    }
  })

  it.each([
    ['vi', 'Vietnamese'],
    ['ar-Levantine', 'Arabic (Levantine)'],
    ['no-Bokmål', 'Norwegian (Bokmål)'],
    ['ku-Sorani', 'Kurdish (Sorani)'],
    ['sr_latn', 'Serbian (Latin)'],
    ['not a language', 'not a language'],
  ])('%s reads as %s', (code, name) => {
    expect(speechLanguageName(code, 'en')).toBe(name)
  })
})
