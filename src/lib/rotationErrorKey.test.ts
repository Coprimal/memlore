import { describe, expect, it } from 'vitest'
import {
  needsResumeDialog,
  rePairErrorKey,
  resumeErrorKey,
  revokeErrorKey,
  rotationErrorKey,
} from './rotationErrorKey'

// The texts as the Rust code writes them.
const ALREADY_ACTIVE =
  'A key rotation is already in progress on this device. Finish it before you start another one.'

describe('rotationErrorKey', () => {
  it('sends a rotation, a reset and a revoke on top of an unfinished one to the resume dialog', () => {
    for (const key of [
      rotationErrorKey(ALREADY_ACTIVE, 'settings:security.rotate.error_fallback'),
      rotationErrorKey(ALREADY_ACTIVE, 'settings:security.reset.error_fallback'),
      revokeErrorKey(ALREADY_ACTIVE),
    ]) {
      expect(key).toBe('settings:security.secure_wizard.errors.rotation_active')
      expect(needsResumeDialog(key)).toBe(true)
    }
    expect(needsResumeDialog(revokeErrorKey('network: connection reset'))).toBe(true)
    expect(needsResumeDialog(revokeErrorKey('Invalid password'))).toBe(false)
  })

  it.each([
    [
      'Recovery phrase does not match this vault',
      'settings:security.rotation_resume.error_other_words',
    ],
    ['Invalid password', 'settings:gdrive.errors.invalid_password'],
    [
      '24-word recovery phrase required to publish revocation keyring',
      'settings:security.rotation_resume.error_words_required',
    ],
    [
      'Invalid recovery phrase: the mnemonic has an invalid checksum',
      'auth:onboard.passphrase_wrong',
    ],
    // Not the fault of the words or the password: shown as the backend wrote it.
    [
      'resume_rotation: no recovery slot in the cloud or on this device to check the recovery phrase against',
      null,
    ],
    ['network: connection reset', null],
  ])('maps the failed resume "%s"', (error, key) => {
    expect(resumeErrorKey(error)).toBe(key)
  })

  it.each([
    ['This journal is locked. Unlock it, then re-pair this device.', 'error_locked'],
    [
      'This journal has to be unlocked with its password once more before it can be re-paired. Quit Memlore, unlock with your password, then re-pair this device.',
      'error_unlock_again',
    ],
    [
      'The key file of this journal is missing, so this device cannot be re-paired. Nothing was changed.',
      'error_no_boot_file',
    ],
    [
      'The re-pair did not finish, and the old password could not be put back. Your new password now opens this journal. Re-pair this device again.',
      'error_new_password',
    ],
    [
      'onboard_complete: failed to read _content.json from cloud (x); please retry',
      'error_fallback',
    ],
    ['Failed to save the new keys: database is locked', 'error_fallback'],
  ])('maps the failed re-pair "%s"', (error, key) => {
    expect(rePairErrorKey(error)).toBe(`auth:force_re_pair.${key}`)
  })

  it('blames the words of a re-pair only when they are wrong', () => {
    expect(rePairErrorKey('Wrong recovery phrase. Check each word and try again.')).toBe(
      'auth:onboard.passphrase_wrong',
    )
  })
})
