import { expect, it } from 'vitest'
import { hasHeifHeader } from './heif'

const ftyp = (size: number, brand: string) => [
  ...[24, 16, 8, 0].map((shift) => (size >>> shift) & 0xff),
  ...[...`ftyp${brand}`].map((c) => c.charCodeAt(0)),
]

// The same rule as `has_heif_header` in src-tauri/src/commands/media.rs.
it.each<[string, number[], boolean]>([
  ...['heic', 'heix', 'heim', 'heis', 'hevc', 'hevx', 'mif1', 'msf1'].map(
    (brand): [string, number[], boolean] => [brand, ftyp(24, brand), true],
  ),
  ['the smallest box', ftyp(16, 'heic'), true],
  ['the largest box', ftyp(4096, 'heic'), true],
  ['a JPEG', [0xff, 0xd8, 0xff, 0xe0, 0, 0x10, 0x4a, 0x46, 0x49, 0x46, 0, 1], false],
  ['a PNG', [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d], false],
  ['a video', ftyp(24, 'isom'), false],
  ['a short buffer', ftyp(24, 'hei'), false],
  ['no bytes', [], false],
  ['a box that is too small', ftyp(15, 'heic'), false],
  ['a box that is too large', ftyp(4097, 'heic'), false],
  ['a box size with the top bit set', ftyp(0x80000018, 'heic'), false],
])('tells HEIF bytes from others: %s', (_name, bytes, expected) => {
  expect(hasHeifHeader(Uint8Array.from(bytes))).toBe(expected)
})
