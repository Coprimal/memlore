import { describe, it, expect } from 'vitest'
import { dmgUrl, isValidVersion, linuxAssetUrl, versionFromFeed, windowsExeUrl } from './releases'

describe('dmgUrl', () => {
  it('composes the published .dmg asset URL', () => {
    expect(dmgUrl('0.1.0')).toBe(
      'https://github.com/Coprimal/memlore/releases/download/v0.1.0/Memlore_0.1.0_universal.dmg',
    )
  })

  it('composes the prerelease form', () => {
    expect(dmgUrl('0.2.0-rc.1')).toBe(
      'https://github.com/Coprimal/memlore/releases/download/v0.2.0-rc.1/Memlore_0.2.0-rc.1_universal.dmg',
    )
  })
})

// The same names as FEED_KEYS.windows in scripts/update-feed.ts.
describe('windowsExeUrl', () => {
  it.each(['x64', 'arm64'] as const)('composes the published %s setup.exe URL', (arch) => {
    expect(windowsExeUrl('1.2.3', arch)).toBe(
      `https://github.com/Coprimal/memlore/releases/download/v1.2.3/Memlore_1.2.3_${arch}-setup.exe`,
    )
  })

  it('refuses a hostile version', () => {
    expect(windowsExeUrl('1.0.0/../../evil?x=', 'x64')).toBeNull()
  })
})

describe('isValidVersion', () => {
  it.each(['0.1.0', '0.1.0-rc.1'])('accepts %j', (v) => {
    expect(isValidVersion(v)).toBe(true)
  })

  it.each([
    ['', 'empty string'],
    ['latest', 'a tag alias'],
    ['../../etc/passwd', 'a traversal'],
    ['0.1.0/../x', 'a traversal glued to a version'],
    ['0.1.0 ', 'a trailing space'],
    [1, 'a number'],
    [null, 'null'],
    [undefined, 'undefined'],
    [{}, 'an object'],
  ])('rejects %j (%s)', (v, _why) => {
    expect(isValidVersion(v)).toBe(false)
  })
})

describe('versionFromFeed', () => {
  it('returns the version when it is well-formed', () => {
    expect(versionFromFeed({ version: '0.1.0' })).toBe('0.1.0')
  })

  it.each([[{}], [{ version: 'nope' }], [null], ['string']])('returns null for %j', (json) => {
    expect(versionFromFeed(json)).toBeNull()
  })

  it('never lets a malformed feed version reach a URL', () => {
    const hostile = { version: '1.0.0/../../evil?x=' }
    expect(versionFromFeed(hostile)).toBeNull()
    expect(linuxAssetUrl(hostile.version, 'deb', 'x64')).toBeNull()
  })
})
