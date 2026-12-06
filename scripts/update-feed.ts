/// <reference types="node" />
// Update feeds for the desktop OSes other than macOS.
//
// macOS keeps the GitHub `/releases/latest/download/latest.json` feed. Linux
// and Windows read `https://memlore.app/updates/<os>/latest.json`, which the
// website build emits from `website/updates/<os>-latest.json` (see
// `emitUpdateFeeds()` in `website/vite.config.ts`). This file writes and
// checks those feeds:
//
//   node --experimental-strip-types scripts/update-feed.ts generate \
//     --os <linux|windows> --tag vX.Y.Z --assets <dir> \
//     --out website/updates/<os>-latest.json [--previous <file>] --notes <file>
//   node --experimental-strip-types scripts/update-feed.ts validate --os <os> <file>
//
// It reads no network; every input file is parsed as data. The module is
// import-safe: the website build and the tests import it, so argv parsing and
// `process.exit` run only when this file is the entry point.
import { existsSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

export type FeedOs = 'linux' | 'windows'

/** The exact platform keys of each feed. Never a bare `linux-<arch>`: a .deb install would get the AppImage. */
export const FEED_KEYS: Record<FeedOs, readonly string[]> = {
  linux: [
    'linux-x86_64-appimage',
    'linux-aarch64-appimage',
    'linux-x86_64-deb',
    'linux-aarch64-deb',
  ],
  windows: ['windows-x86_64-nsis', 'windows-aarch64-nsis', 'windows-x86_64', 'windows-aarch64'],
}

/** Release asset of each platform key. The Linux plan corrects these if the bundler names differ. */
export function assetName(key: string, version: string): string | null {
  switch (key) {
    case 'linux-x86_64-appimage':
      return `Memlore_${version}_amd64.AppImage`
    case 'linux-aarch64-appimage':
      return `Memlore_${version}_aarch64.AppImage`
    case 'linux-x86_64-deb':
      return `Memlore_${version}_amd64.deb`
    case 'linux-aarch64-deb':
      return `Memlore_${version}_arm64.deb`
    case 'windows-x86_64-nsis':
    case 'windows-x86_64':
      return `Memlore_${version}_x64-setup.exe`
    case 'windows-aarch64-nsis':
    case 'windows-aarch64':
      return `Memlore_${version}_arm64-setup.exe`
    default:
      return null
  }
}

const RELEASE_DOWNLOAD = 'https://github.com/Coprimal/memlore/releases/download'

export function assetUrl(version: string, asset: string): string {
  return `${RELEASE_DOWNLOAD}/v${version}/${asset}`
}

/** Stable semver only: no prerelease, no build metadata, no leading zeros. */
const SEMVER = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/

export function isStableVersion(version: unknown): version is string {
  return typeof version === 'string' && SEMVER.test(version)
}

function compareVersions(a: string, b: string): number {
  const pa = a.split('.').map(Number)
  const pb = b.split('.').map(Number)
  for (let i = 0; i < 3; i++) {
    if (pa[i] !== pb[i]) return pa[i] - pb[i]
  }
  return 0
}

/** RFC 3339, as tauri-plugin-updater parses `pub_date`: anything else rejects the whole feed. */
const RFC3339 = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?(Z|[+-]\d{2}:\d{2})$/

const BASE64 = /^[A-Za-z0-9+/]+={0,2}$/

function decodeBase64(value: string): Buffer | null {
  const trimmed = value.trim()
  if (!BASE64.test(trimmed)) return null
  return Buffer.from(trimmed, 'base64')
}

/** The base64 payload line of a minisign file (the first line that is not a comment). */
function minisignPayload(fileB64: string): Buffer | null {
  const file = decodeBase64(fileB64)
  if (!file) return null
  const line = file
    .toString('utf8')
    .split('\n')
    .map((l) => l.trim())
    .find((l) => l !== '' && !l.startsWith('untrusted comment:'))
  return line ? decodeBase64(line) : null
}

/**
 * Key id of a minisign public key as `plugins.updater.pubkey` stores it
 * (base64 of the whole `.pub` file): 2 bytes `Ed`, 8 bytes key id, 32 bytes key.
 */
export function publicKeyId(pubkeyB64: string): string | null {
  const payload = minisignPayload(pubkeyB64)
  if (!payload || payload.length !== 42 || payload.subarray(0, 2).toString('latin1') !== 'Ed') {
    return null
  }
  return payload.subarray(2, 10).toString('hex')
}

/**
 * Key id of a Tauri `.sig` (base64 of the whole minisign signature file):
 * 2 bytes `Ed` or `ED` (prehashed), 8 bytes key id, 64 bytes signature.
 */
export function signatureKeyId(signatureB64: string): string | null {
  const payload = minisignPayload(signatureB64)
  if (!payload || payload.length !== 74) return null
  const alg = payload.subarray(0, 2).toString('latin1')
  if (alg !== 'Ed' && alg !== 'ED') return null
  return payload.subarray(2, 10).toString('hex')
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

/** Every reason `feed` must not be served to `os`. Empty means valid. */
export function validateFeed(feed: unknown, os: FeedOs, pubkeyB64: string): string[] {
  const errors: string[] = []
  if (!isRecord(feed)) return ['feed is not a JSON object']

  const { version, notes, pub_date: pubDate, platforms } = feed
  if (!isStableVersion(version)) {
    errors.push(`version ${JSON.stringify(version)} is not a stable x.y.z version`)
  }
  if (typeof notes !== 'string') errors.push('notes is not a string')
  if (typeof pubDate !== 'string' || !RFC3339.test(pubDate) || Number.isNaN(Date.parse(pubDate))) {
    errors.push('pub_date is not an RFC 3339 date')
  }
  if (!isRecord(platforms)) {
    errors.push('platforms is not an object')
    return errors
  }

  const expected = [...FEED_KEYS[os]].sort()
  const actual = Object.keys(platforms).sort()
  if (expected.join(',') !== actual.join(',')) {
    errors.push(`platform keys [${actual.join(', ')}] differ from [${expected.join(', ')}]`)
  }

  const keyId = publicKeyId(pubkeyB64)
  if (!keyId) errors.push('plugins.updater.pubkey is not a minisign public key')

  for (const key of actual) {
    const entry = platforms[key]
    if (!isRecord(entry)) {
      errors.push(`${key}: entry is not an object`)
      continue
    }
    const asset = assetName(key, String(version))
    if (asset && isStableVersion(version) && entry.url !== assetUrl(version, asset)) {
      errors.push(`${key}: url ${JSON.stringify(entry.url)} is not ${assetUrl(version, asset)}`)
    }
    const signature = entry.signature
    if (typeof signature !== 'string' || signature.trim() === '') {
      errors.push(`${key}: empty signature`)
      continue
    }
    const sigKeyId = signatureKeyId(signature)
    if (!sigKeyId) {
      errors.push(`${key}: signature is not a minisign signature`)
    } else if (keyId && sigKeyId !== keyId) {
      errors.push(`${key}: signature key id ${sigKeyId} is not the updater key ${keyId}`)
    }
  }
  return errors
}

export interface GenerateOptions {
  os: FeedOs
  tag: string
  notes: string
  /** `.sig` content of each release asset, by asset name. */
  signatures: Record<string, string>
  /** Text of the feed this one replaces, or null for the first release of the OS. */
  previous: string | null
  now: Date
  pubkeyB64: string
}

function serialize(feed: unknown): string {
  return `${JSON.stringify(feed, null, 2)}\n`
}

/** The feed text for `tag`. Throws when it must not be published. */
export function generateFeed(options: GenerateOptions): string {
  const { os, tag, notes, signatures, previous, now, pubkeyB64 } = options
  const version = tag.startsWith('v') ? tag.slice(1) : ''
  if (!isStableVersion(version)) {
    throw new Error(`tag ${JSON.stringify(tag)} is not vX.Y.Z`)
  }

  let pubDate = now.toISOString().replace(/\.\d{3}Z$/, 'Z')
  let previousVersion: string | null = null
  if (previous !== null) {
    const parsed: unknown = JSON.parse(previous)
    if (!isRecord(parsed) || !isStableVersion(parsed.version)) {
      throw new Error('--previous has no stable version')
    }
    previousVersion = parsed.version
    const order = compareVersions(version, previousVersion)
    if (order < 0) {
      throw new Error(`version ${version} is lower than the previous feed's ${previousVersion}`)
    }
    if (order === 0) {
      if (typeof parsed.pub_date !== 'string') throw new Error('--previous has no pub_date')
      pubDate = parsed.pub_date
    }
  }

  const platforms: Record<string, { signature: string; url: string }> = {}
  for (const key of FEED_KEYS[os]) {
    const asset = assetName(key, version)
    if (!asset) throw new Error(`no asset name for ${key}`)
    const signature = signatures[asset]
    if (signature === undefined) throw new Error(`missing ${asset}.sig`)
    platforms[key] = { signature: signature.trim(), url: assetUrl(version, asset) }
  }

  const feed = { version, notes, pub_date: pubDate, platforms }
  const errors = validateFeed(feed, os, pubkeyB64)
  if (errors.length > 0) throw new Error(errors.join('\n'))

  const text = serialize(feed)
  if (previousVersion === version && text !== previous) {
    throw new Error(`a feed for ${version} already exists and differs from this one`)
  }
  return text
}

/** `plugins.updater.pubkey` of the shipped app. */
export function readUpdaterPubkey(): string {
  const confPath = fileURLToPath(new URL('../src-tauri/tauri.conf.json', import.meta.url))
  const conf: unknown = JSON.parse(readFileSync(confPath, 'utf8'))
  const pubkey =
    isRecord(conf) &&
    isRecord(conf.plugins) &&
    isRecord(conf.plugins.updater) &&
    conf.plugins.updater.pubkey
  if (typeof pubkey !== 'string') throw new Error('tauri.conf.json has no plugins.updater.pubkey')
  return pubkey
}

function parseOs(value: string | undefined): FeedOs {
  if (value === 'linux' || value === 'windows') return value
  throw new Error(`--os must be linux or windows, got ${JSON.stringify(value)}`)
}

function parseFlags(args: string[]): { flags: Record<string, string>; rest: string[] } {
  const flags: Record<string, string> = {}
  const rest: string[] = []
  for (let i = 0; i < args.length; i++) {
    const arg = args[i]
    if (arg.startsWith('--')) {
      const value = args[i + 1]
      if (value === undefined || value.startsWith('--')) throw new Error(`${arg} needs a value`)
      flags[arg.slice(2)] = value
      i++
    } else {
      rest.push(arg)
    }
  }
  return { flags, rest }
}

function required(flags: Record<string, string>, name: string): string {
  const value = flags[name]
  if (value === undefined) throw new Error(`missing --${name}`)
  return value
}

function main(argv: string[]): void {
  const [command, ...args] = argv
  const { flags, rest } = parseFlags(args)
  const os = parseOs(flags.os)
  const pubkeyB64 = readUpdaterPubkey()

  if (command === 'validate') {
    const file = rest[0]
    if (!file) throw new Error('usage: validate --os <os> <file>')
    const errors = validateFeed(JSON.parse(readFileSync(file, 'utf8')), os, pubkeyB64)
    if (errors.length > 0) throw new Error(`${file} is invalid:\n${errors.join('\n')}`)
    console.log(`${file}: valid ${os} feed`)
    return
  }

  if (command === 'generate') {
    const tag = required(flags, 'tag')
    const assets = required(flags, 'assets')
    const out = required(flags, 'out')
    const notes = readFileSync(required(flags, 'notes'), 'utf8').trimEnd()
    const previousPath = flags.previous
    const previous =
      previousPath !== undefined && existsSync(previousPath)
        ? readFileSync(previousPath, 'utf8')
        : null
    const version = tag.slice(1)
    const signatures: Record<string, string> = {}
    for (const key of FEED_KEYS[os]) {
      const asset = assetName(key, version)
      if (!asset || asset in signatures) continue
      const sigPath = join(assets, `${asset}.sig`)
      if (existsSync(sigPath)) signatures[asset] = readFileSync(sigPath, 'utf8')
    }
    const text = generateFeed({
      os,
      tag,
      notes,
      signatures,
      previous,
      now: new Date(),
      pubkeyB64,
    })
    writeFileSync(out, text)
    console.log(`wrote ${out}`)
    return
  }

  throw new Error('usage: update-feed.ts <generate|validate> --os <linux|windows> ...')
}

// Read through `globalThis`: the website typecheck also includes `src/`, whose
// `ds-global.d.ts` narrows the global `process` to `{ env }`.
const nodeProcess = (globalThis as unknown as { process: NodeJS.Process }).process

if (nodeProcess.argv[1] && import.meta.url === pathToFileURL(nodeProcess.argv[1]).href) {
  try {
    main(nodeProcess.argv.slice(2))
  } catch (error) {
    console.error(`update-feed: ${error instanceof Error ? error.message : String(error)}`)
    nodeProcess.exit(1)
  }
}
