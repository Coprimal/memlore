// Pure helpers for resolving the current download URLs. No I/O, so the
// version-string guard below is unit-testable — see releases.test.ts.

export const REPO = 'Coprimal/memlore'
export const RELEASES_URL = `https://github.com/${REPO}/releases`

/** Served through the GitHub CDN, no API rate limit. Safe to hit per request. */
export const LATEST_JSON_URL = `${RELEASES_URL}/latest/download/latest.json`

/** Where /mac goes when resolution fails. The Download button must never die. */
export const FALLBACK_URL = `${RELEASES_URL}/latest`

const VERSION_RE = /^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/

/**
 * The guard that stops an unexpected `latest.json` value being interpolated
 * into a URL.
 */
export function isValidVersion(v: unknown): v is string {
  return typeof v === 'string' && VERSION_RE.test(v)
}

export function dmgUrl(version: string): string {
  return `${RELEASES_URL}/download/v${version}/Memlore_${version}_universal.dmg`
}

/** The desktop OSes whose update feed is served from memlore.app, not GitHub. */
export type FeedOs = 'linux' | 'windows'

/**
 * Linux and Windows read their update feed from the website
 * (`website/updates/<os>-latest.json`, emitted by the site build). The OS plans
 * add the routes that read it.
 */
export function feedUrl(os: FeedOs): string {
  return `https://memlore.app/updates/${os}/latest.json`
}

/** The version of any Tauri update feed, or null when it is not safe to put in a URL. */
export function versionFromFeed(json: unknown): string | null {
  const version = (json as { version?: unknown } | null)?.version
  return isValidVersion(version) ? version : null
}

/**
 * The download URL of a Windows installer, or null when `version` is not safe to
 * put in a URL. The names equal `FEED_KEYS.windows` in `scripts/update-feed.ts`.
 */
export function windowsExeUrl(version: unknown, arch: 'x64' | 'arm64'): string | null {
  if (!isValidVersion(version)) return null
  return `${RELEASES_URL}/download/v${version}/Memlore_${version}_${arch}-setup.exe`
}
