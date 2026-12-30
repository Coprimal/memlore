import { describe, expect, it } from 'vitest'
import en from '../locales/en/editor.json'
import vi from '../locales/vi/editor.json'
import type { Template } from '../types/template'
import { titleForTemplate } from './templateTitle'

const template = (over: Partial<Template>): Template => ({
  id: 'b7c3',
  name: 'daily-reflection',
  description: null,
  content: null,
  is_predefined: true,
  sort_order: 1,
  created_at: 0,
  ...over,
})

/** Resolves a key from a real locale file, falling back like i18next does. */
const tFrom = (locale: object) => (key: string, options: { defaultValue: string }) => {
  const value = key
    .split('.')
    .reduce<unknown>((node, part) => (node as Record<string, unknown> | undefined)?.[part], locale)
  return typeof value === 'string' ? value : options.defaultValue
}

describe('titleForTemplate', () => {
  it('never replaces a title the user typed', () => {
    expect(titleForTemplate('My day', template({}), tFrom(en))).toBeNull()
    expect(
      titleForTemplate('My day', template({ name: 'Trip', is_predefined: false }), tFrom(en)),
    ).toBeNull()
  })

  it('names an untitled entry as the picker names the template', () => {
    expect(titleForTemplate('', template({}), tFrom(en))).toBe('Daily reflection')
    expect(titleForTemplate('  ', template({}), tFrom(vi))).toBe('Nhật ký hàng ngày')
    expect(titleForTemplate('', template({ name: 'Trip', is_predefined: false }), tFrom(en))).toBe(
      'Trip',
    )
  })

  it('leaves an untitled entry untitled for the blank template', () => {
    expect(titleForTemplate('', template({ name: 'blank' }), tFrom(en))).toBeNull()
  })

  it('leaves the title empty rather than showing the slug of an unknown built-in', () => {
    expect(titleForTemplate('', template({ name: 'travel-log' }), tFrom(en))).toBeNull()
  })
})
