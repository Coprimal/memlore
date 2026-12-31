const displayNames = new Map<string, Intl.DisplayNames>()

/** Intl's name of a language tag, or null when it has none or rejects the tag. */
function intlName(tag: string, locale: string): string | null {
  try {
    let names = displayNames.get(locale)
    if (!names) {
      names = new Intl.DisplayNames([locale], { type: 'language', languageDisplay: 'standard' })
      displayNames.set(locale, names)
    }
    const name = names.of(tag)
    return name && name !== tag ? name : null
  } catch {
    return null
  }
}

/** Name of a speech catalog language in `locale`. Some codes are not language tags
 *  (`sr_latn`, `ar-Levantine`, `no-Bokmål`): these read "Arabic (Levantine)". */
export function speechLanguageName(code: string, locale: string): string {
  const [language, ...variant] = code.split(/[-_]/)
  const name = intlName(language, locale)
  if (!name) return code
  if (variant.length === 0) return name
  // Only a script or a region: Intl prints other subtags in capitals.
  const full =
    variant.length === 1 && /^([a-z]{4}|[a-z]{2})$/i.test(variant[0])
      ? intlName(`${language}-${variant[0]}`, locale)
      : null
  return full ?? `${name} (${variant.join(', ')})`
}

/** The names of a pack's languages, e.g. "English, Russian, Ukrainian". */
export function speechLanguageList(codes: string[], locale: string): string {
  return codes.map((code) => speechLanguageName(code, locale)).join(', ')
}
