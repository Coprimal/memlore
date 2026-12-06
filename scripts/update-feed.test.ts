/// <reference types="node" />
// Installed Linux/Windows builds trust whatever this feed names: a wrong key
// set, host, version or signing key would push a broken or foreign update.
import { describe, it, expect } from 'vitest'
import { FEED_KEYS, assetName, assetUrl, generateFeed, validateFeed } from './update-feed'

const b64 = (bytes: Buffer | string) => Buffer.from(bytes).toString('base64')

const KEY_ID = Buffer.from('0123456789abcdef', 'hex')
const OTHER_KEY_ID = Buffer.from('fedcba9876543210', 'hex')

/** `plugins.updater.pubkey` shape: base64 of the whole minisign `.pub` file. */
function pubkey(keyId: Buffer): string {
  const payload = Buffer.concat([Buffer.from('Ed'), keyId, Buffer.alloc(32, 7)])
  return b64(`untrusted comment: minisign public key: X\n${b64(payload)}\n`)
}

/** Tauri `.sig` shape: base64 of the whole minisign signature file. */
function signature(keyId: Buffer): string {
  const payload = Buffer.concat([Buffer.from('ED'), keyId, Buffer.alloc(64, 9)])
  return b64(
    `untrusted comment: signature from tauri secret key\n${b64(payload)}\ntrusted comment: t\n${b64(Buffer.alloc(64, 1))}\n`,
  )
}

const PUBKEY = pubkey(KEY_ID)
const SIG = signature(KEY_ID)

function linuxFeed(version = '1.2.3'): Record<string, unknown> {
  const platforms: Record<string, { signature: string; url: string }> = {}
  for (const key of FEED_KEYS.linux) {
    platforms[key] = { signature: SIG, url: assetUrl(version, assetName(key, version) ?? '') }
  }
  return { version, notes: 'Notes', pub_date: '2026-12-06T10:00:00Z', platforms }
}

function withPlatform(
  feed: Record<string, unknown>,
  key: string,
  entry: Record<string, unknown> | undefined,
): Record<string, unknown> {
  const platforms = { ...(feed.platforms as Record<string, unknown>) }
  if (entry === undefined) delete platforms[key]
  else platforms[key] = entry
  return { ...feed, platforms }
}

const appimageUrl = assetUrl('1.2.3', 'Memlore_1.2.3_amd64.AppImage')

describe('validateFeed refuses a feed installed builds must not trust', () => {
  it.each<[string, unknown]>([
    [
      'a bare linux-x86_64 key',
      withPlatform(linuxFeed(), 'linux-x86_64', { signature: SIG, url: appimageUrl }),
    ],
    ['a missing key', withPlatform(linuxFeed(), 'linux-aarch64-deb', undefined)],
    [
      'another host',
      withPlatform(linuxFeed(), 'linux-x86_64-appimage', {
        signature: SIG,
        url: appimageUrl.replace('github.com', 'evil.example'),
      }),
    ],
    [
      'another path',
      withPlatform(linuxFeed(), 'linux-x86_64-appimage', {
        signature: SIG,
        url: appimageUrl.replace('Coprimal/memlore', 'someone/memlore'),
      }),
    ],
    ['a version that differs from the URL tag', { ...linuxFeed(), version: '1.2.4' }],
    ['a prerelease version', linuxFeed('1.2.3-beta.1')],
    ['a non-semver version', linuxFeed('1.2')],
    [
      'an empty signature',
      withPlatform(linuxFeed(), 'linux-x86_64-deb', {
        signature: ' ',
        url: assetUrl('1.2.3', 'Memlore_1.2.3_amd64.deb'),
      }),
    ],
    [
      'a signature from another key',
      withPlatform(linuxFeed(), 'linux-x86_64-deb', {
        signature: signature(OTHER_KEY_ID),
        url: assetUrl('1.2.3', 'Memlore_1.2.3_amd64.deb'),
      }),
    ],
    [
      'a signature that is not minisign',
      withPlatform(linuxFeed(), 'linux-x86_64-deb', {
        signature: b64('not a signature'),
        url: assetUrl('1.2.3', 'Memlore_1.2.3_amd64.deb'),
      }),
    ],
    ['the linux feed served as windows', { ...linuxFeed(), __os: 'windows' }],
    ['a non-RFC 3339 pub_date', { ...linuxFeed(), pub_date: '2026-12-06' }],
    ['a pub_date without an offset', { ...linuxFeed(), pub_date: '2026-12-06T10:00:00' }],
    ['not an object', ['1.2.3']],
  ])('%s', (_name, feed) => {
    const os = (feed as { __os?: string }).__os === 'windows' ? 'windows' : 'linux'
    expect(validateFeed(feed, os, PUBKEY)).not.toEqual([])
  })

  it('accepts a valid linux feed', () => {
    expect(validateFeed(linuxFeed(), 'linux', PUBKEY)).toEqual([])
  })
})

describe('generateFeed', () => {
  const signatures: Record<string, string> = {}
  for (const key of FEED_KEYS.windows) signatures[assetName(key, '2.0.0') ?? ''] = `${SIG}\n`
  const base = {
    os: 'windows' as const,
    tag: 'v2.0.0',
    notes: 'Notes',
    signatures,
    previous: null as string | null,
    now: new Date('2026-12-06T10:00:00.123Z'),
    pubkeyB64: PUBKEY,
  }

  it('writes a valid feed with the windows keys and release URLs', () => {
    const feed: unknown = JSON.parse(generateFeed(base))
    expect(validateFeed(feed, 'windows', PUBKEY)).toEqual([])
    expect(feed).toMatchObject({
      version: '2.0.0',
      pub_date: '2026-12-06T10:00:00Z',
      platforms: {
        'windows-x86_64': {
          url: 'https://github.com/Coprimal/memlore/releases/download/v2.0.0/Memlore_2.0.0_x64-setup.exe',
        },
      },
    })
  })

  it('reuses pub_date on a resume, so a later re-run gives the same bytes', () => {
    const first = generateFeed(base)
    const rerun = generateFeed({ ...base, previous: first, now: new Date('2026-12-07T00:00:00Z') })
    expect(rerun).toBe(first)
  })

  it.each<[string, Partial<typeof base>]>([
    [
      'a lower version than the previous feed',
      {
        previous: generateFeed({
          ...base,
          tag: 'v2.0.1',
          signatures: {
            ...signatures,
            'Memlore_2.0.1_x64-setup.exe': SIG,
            'Memlore_2.0.1_arm64-setup.exe': SIG,
          },
        }),
      },
    ],
    [
      'a same-version feed that differs',
      { previous: generateFeed(base).replace('Notes', 'Other notes') },
    ],
    ['a prerelease tag', { tag: 'v2.0.0-rc.1' }],
    ['a missing .sig', { signatures: {} }],
    [
      'a signature from another key',
      {
        signatures: Object.fromEntries(
          Object.keys(signatures).map((a) => [a, signature(OTHER_KEY_ID)]),
        ),
      },
    ],
  ])('refuses %s', (_name, override) => {
    expect(() => generateFeed({ ...base, ...override })).toThrow()
  })
})
