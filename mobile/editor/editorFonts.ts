/**
 * The entry font's four faces. WKWebView does not see the fonts the app embeds
 * (`UIAppFonts`), so the page loads the same files from the DOM bundle, where
 * Metro copies them (`www.bundle/assets/`). The family name comes from the theme.
 */
const FACES: { style: 'normal' | 'italic'; weight: 400 | 700; file: string }[] = [
  {
    style: 'normal',
    weight: 400,
    file: require('@expo-google-fonts/nunito/400Regular/Nunito_400Regular.ttf'),
  },
  {
    style: 'italic',
    weight: 400,
    file: require('@expo-google-fonts/nunito/400Regular_Italic/Nunito_400Regular_Italic.ttf'),
  },
  {
    style: 'normal',
    weight: 700,
    file: require('@expo-google-fonts/nunito/700Bold/Nunito_700Bold.ttf'),
  },
  {
    style: 'italic',
    weight: 700,
    file: require('@expo-google-fonts/nunito/700Bold_Italic/Nunito_700Bold_Italic.ttf'),
  },
]

/** The editor never waits longer than this for its fonts. */
const LOAD_TIMEOUT_MS = 300

export function fontFaceCss(family: string): string {
  return FACES.map(
    ({ style, weight, file }) =>
      `@font-face { font-family: ${JSON.stringify(family)}; font-style: ${style}; font-weight: ${weight}; ` +
      `font-display: block; src: url(${JSON.stringify(file)}) format('truetype') }`,
  ).join('\n')
}

/** Resolves once the faces of `fontFaceCss` can paint, so no text shows blank; never rejects. */
export async function fontsLoaded(family: string): Promise<void> {
  const loads = FACES.map(({ style, weight }) =>
    document.fonts.load(`${style} ${weight} 17px ${JSON.stringify(family)}`),
  )
  await Promise.race([
    Promise.allSettled(loads),
    new Promise((resolve) => setTimeout(resolve, LOAD_TIMEOUT_MS)),
  ])
}
