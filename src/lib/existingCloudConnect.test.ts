import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'
import type { GdriveConnectOutcome } from './tauri'
import {
  isJournalExistsError,
  joinCloudErrorKey,
  planExistingCloudConnect,
  routeUnsetConnectOutcome,
  shouldShowExistingCloudCancel,
} from './existingCloudConnect'

const ONBOARD_RS = '../../src-tauri/crates/memlore-engine/src/vault/onboard.rs'

/** Every string literal of `onboard.rs` before its tests, as Rust builds it. */
function onboardTexts(): string[] {
  const code = readFileSync(resolve(__dirname, ONBOARD_RS), 'utf8').split('#[cfg(test)]')[0]
  return [...code.replace(/^\s*\/\/.*$/gm, '').matchAll(/"((?:[^"\\]|\\[^])*)"/g)].map((m) =>
    m[1].replace(/\\\n\s*/g, ''),
  )
}

describe('joinCloudErrorKey', () => {
  // The start of each text, and the key it must land on.
  it.each([
    ['The cloud vault was rotated by another device', 'onboard.error_phrase_changed'],
    ['Cloud vault is missing the recovery slot', 'onboard.error_no_recovery_data'],
    ['Cloud vault _meta.json is missing', 'onboard.error_cloud'],
    ['Cloud recovery control: ', 'onboard.error_cloud'],
    ['onboard_complete: failed to read _content.json', 'onboard.error_cloud'],
    ['The cloud vault _meta.json disappeared', 'onboard.error_cloud'],
    ['Could not re-verify the cloud vault', 'onboard.error_cloud'],
    ['An authoritative recovery started', 'onboard.error_cloud'],
    ['An authoritative recovery is active', 'onboard.error_cloud'],
    ['Cloud recovery control changed', 'onboard.error_cloud'],
    ['Cloud keyring generation changed', 'onboard.error_cloud'],
    ['Wrong recovery phrase', null],
    ['Failed to write boot file', null],
  ])('"%s…" in onboard.rs is %s', (start, key) => {
    const texts = onboardTexts().filter((text) => text.startsWith(start))
    expect(texts).not.toEqual([])
    for (const text of texts) expect(joinCloudErrorKey(text)).toBe(key)
  })
})

describe('isJournalExistsError', () => {
  it('knows both refusals as the backend writes them', () => {
    expect(
      isJournalExistsError(
        'begin_first_time_setup refuses to run: encryption is already configured',
      ),
    ).toBe(true)
    expect(isJournalExistsError('Disconnect the current provider first')).toBe(true)
    expect(isJournalExistsError('Invalid password')).toBe(false)
  })
})

describe('planExistingCloudConnect', () => {
  it('routes Google Drive to the existing OAuth path', () => {
    expect(planExistingCloudConnect('gdrive', undefined)).toEqual({ kind: 'gdrive' })
    expect(planExistingCloudConnect('gdrive', '/unused')).toEqual({ kind: 'gdrive' })
  })

  it('blocks local folder connect when no path was picked', () => {
    expect(planExistingCloudConnect('local', undefined)).toEqual({ kind: 'folder_required' })
    expect(planExistingCloudConnect('local', null)).toEqual({ kind: 'folder_required' })
    expect(planExistingCloudConnect('local', '')).toEqual({ kind: 'folder_required' })
  })

  it('plans a local folder connect with the picked path', () => {
    expect(planExistingCloudConnect('local', '/Users/thi/vault')).toEqual({
      kind: 'folder',
      provider: 'local',
      rootPath: '/Users/thi/vault',
    })
  })

  it('plans an iCloud folder connect without requiring a picked path', () => {
    expect(planExistingCloudConnect('icloud', undefined)).toEqual({
      kind: 'folder',
      provider: 'icloud',
      rootPath: '',
    })
  })
})

describe('routeUnsetConnectOutcome', () => {
  it('sends needs_onboarding to the existing-vault onboard screen', () => {
    expect(routeUnsetConnectOutcome({ outcome: 'needs_onboarding' })).toEqual({
      action: 'onboard-existing',
    })
  })

  it('sends needs_first_time_setup to the empty-cloud prompt', () => {
    expect(routeUnsetConnectOutcome({ outcome: 'needs_first_time_setup' })).toEqual({
      action: 'cloud-empty-prompt',
    })
  })

  it('hands needs_force_re_pair to the force-re-pair store', () => {
    const outcome: GdriveConnectOutcome = {
      outcome: 'needs_force_re_pair',
      reason: 'epoch_changed',
      cloud_epoch: 3,
    }
    expect(routeUnsetConnectOutcome(outcome)).toEqual({
      action: 'force-re-pair',
      reason: 'epoch_changed',
    })
  })

  it('treats ready as unexpected on an Unset local', () => {
    expect(routeUnsetConnectOutcome({ outcome: 'ready' })).toEqual({
      action: 'error',
      key: 'unexpected_ready',
    })
  })

  it('maps a v1 wipe to the reconnect error', () => {
    expect(routeUnsetConnectOutcome({ outcome: 'v1_wiped_reconnect_required' })).toEqual({
      action: 'error',
      key: 'v1_wiped',
    })
  })
})

describe('shouldShowExistingCloudCancel', () => {
  it('shows Cancel only while Google Drive is awaiting the OAuth callback', () => {
    expect(shouldShowExistingCloudCancel('gdrive', true)).toBe(true)
  })

  it('hides Cancel for folder providers even if awaiting is still true', () => {
    expect(shouldShowExistingCloudCancel('icloud', true)).toBe(false)
    expect(shouldShowExistingCloudCancel('local', true)).toBe(false)
  })

  it('hides Cancel when Google Drive is not awaiting a callback', () => {
    expect(shouldShowExistingCloudCancel('gdrive', false)).toBe(false)
  })
})
