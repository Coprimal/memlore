import { afterEach, describe, expect, it, vi } from 'vitest'

const NEW_CAPABILITY_FLAGS = [
  'gallery',
  'lookback',
  'taxonomyEdits',
  'deleteEntries',
  'trashManage',
  'audioRecording',
  'fileAttachments',
  'fontDownloads',
  'syncAdmin',
  'vaultAdmin',
  'versionsRead',
  'taxonomyCreate',
  'mapView',
]

/** Read-only flags that hold on both platforms. */
const BOTH_PLATFORM_FLAGS = ['chatRead', 'memoryRead', 'streak', 'entryMarkdownExport', 'trashView']

const MAC_UA =
  'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15'
const LINUX_UA =
  'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36'
const WINDOWS_UA =
  'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36'
/** jsdom's own user agent on a Mac: "darwin" contains "win" and must never mean Windows. */
const JSDOM_DARWIN_UA = 'Mozilla/5.0 (darwin) AppleWebKit/537.36 (KHTML, like Gecko) jsdom/26.1.0'

// This file's own plugin-os mock replaces the suite-wide Mac pin (src/test/setup.ts).
// Its factory reads a hoisted holder, so the module re-imported by `load()` (after
// `vi.resetModules()`) always sees the current case's answer. `vi.doMock` per case
// raced and made the file flaky.
const osPlugin = vi.hoisted(() => ({ platform: (): string => 'macos' }))
vi.mock('@tauri-apps/plugin-os', () => ({
  platform: () => osPlugin.platform(),
  arch: () => 'x86_64',
}))

/** Answer for plugin-os `platform()` at the next `load()`; `platform.ts` reads it at import. */
function mockOsPlugin(platform: () => string) {
  osPlugin.platform = platform
}

const pluginThrows = () => {
  throw new Error('plugin-os not available')
}

async function load() {
  vi.resetModules()
  return import('./platform')
}

describe('platform', () => {
  afterEach(() => {
    vi.unstubAllGlobals()
    vi.unstubAllEnvs()
    vi.resetModules()
    // Back to the suite's Mac pin for the other cases.
    osPlugin.platform = () => 'macos'
  })

  it('desktop: isWeb false and every capability true', async () => {
    vi.stubEnv('VITE_MEMLORE_PLATFORM', '')
    const p = await load()
    expect(p.isWeb).toBe(false)
    expect(Object.keys(p.capabilities)).toEqual(expect.arrayContaining(NEW_CAPABILITY_FLAGS))
    expect(Object.values(p.capabilities).every((v) => v === true)).toBe(true)
  })

  it('web: isWeb true, isMacOS false even on a Mac UA, desktop-only capabilities false', async () => {
    vi.stubEnv('VITE_MEMLORE_PLATFORM', 'web')
    vi.stubGlobal('navigator', { platform: 'MacIntel', userAgent: 'Macintosh' })
    const p = await load()
    expect(p.isWeb).toBe(true)
    expect(p.isMacOS()).toBe(false)
    expect(Object.keys(p.capabilities)).toEqual(expect.arrayContaining(NEW_CAPABILITY_FLAGS))
    for (const [flag, value] of Object.entries(p.capabilities)) {
      expect(value, flag).toBe(BOTH_PLATFORM_FLAGS.includes(flag))
    }
    // The Trash list is readable on web; its actions stay desktop-only.
    expect(p.capabilities.trashView).toBe(true)
    expect(p.capabilities.trashManage).toBe(false)
  })

  it('desktop: isMacOS follows the user agent', async () => {
    vi.stubEnv('VITE_MEMLORE_PLATFORM', '')
    vi.stubGlobal('navigator', { platform: 'MacIntel', userAgent: 'Macintosh' })
    const p = await load()
    expect(p.isMacOS()).toBe(true)
  })

  it.each([
    // The plugin decides, whatever the user agent says.
    {
      source: 'plugin',
      plugin: () => 'macos',
      ua: LINUX_UA,
      os: 'macos',
      chrome: 'overlay-traffic-lights',
      icloud: true,
      biometric: true,
    },
    {
      source: 'plugin',
      plugin: () => 'linux',
      ua: MAC_UA,
      os: 'linux',
      chrome: 'custom-controls',
      icloud: false,
      biometric: false,
    },
    {
      source: 'plugin',
      plugin: () => 'windows',
      ua: MAC_UA,
      os: 'windows',
      chrome: 'custom-controls',
      icloud: true,
      biometric: false,
    },
    // The plugin throws: the navigator sniff decides.
    {
      source: 'navigator',
      plugin: pluginThrows,
      ua: MAC_UA,
      os: 'macos',
      chrome: 'overlay-traffic-lights',
      icloud: true,
      biometric: true,
    },
    {
      source: 'navigator',
      plugin: pluginThrows,
      ua: LINUX_UA,
      os: 'linux',
      chrome: 'custom-controls',
      icloud: false,
      biometric: false,
    },
    {
      source: 'navigator',
      plugin: pluginThrows,
      ua: WINDOWS_UA,
      os: 'windows',
      chrome: 'custom-controls',
      icloud: true,
      biometric: false,
    },
    {
      source: 'navigator',
      plugin: pluginThrows,
      ua: JSDOM_DARWIN_UA,
      os: 'other',
      chrome: 'none',
      icloud: false,
      biometric: false,
    },
  ] as const)(
    'desktop via $source: $ua -> $os',
    async ({ plugin, ua, os, chrome, icloud, biometric }) => {
      vi.stubEnv('VITE_MEMLORE_PLATFORM', '')
      vi.stubGlobal('navigator', { platform: '', userAgent: ua })
      mockOsPlugin(plugin)
      const p = await load()
      expect(p.detectPlatform()).toBe(os)
      expect(p.osTraits.os).toBe(os)
      expect(p.osTraits.windowChrome).toBe(chrome)
      expect(p.capabilities.icloud).toBe(icloud)
      expect(p.capabilities.biometric).toBe(biometric)
      expect(p.isMacOS()).toBe(os === 'macos')
      expect(p.isLinux()).toBe(os === 'linux')
      expect(p.isWindows()).toBe(os === 'windows')
    },
  )

  it.each([
    { ua: MAC_UA, modKey: 'meta' },
    { ua: WINDOWS_UA, modKey: 'ctrl' },
    { ua: LINUX_UA, modKey: 'ctrl' },
  ] as const)(
    'web: $ua keeps no OS chrome or capability, modKey $modKey',
    async ({ ua, modKey }) => {
      vi.stubEnv('VITE_MEMLORE_PLATFORM', 'web')
      vi.stubGlobal('navigator', { platform: '', userAgent: ua })
      // The web build's shim (web/src/tauri/plugin-os.ts) answers 'other'.
      mockOsPlugin(() => 'other')
      const p = await load()
      expect(p.osTraits.os).toBe('other')
      expect(p.osTraits.windowChrome).toBe('none')
      expect(p.osTraits.modKey).toBe(modKey)
      expect(p.capabilities.icloud).toBe(false)
      expect(p.capabilities.biometric).toBe(false)
      expect(p.isMacOS() || p.isLinux() || p.isWindows()).toBe(false)
    },
  )
})
