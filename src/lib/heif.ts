/**
 * Whether a file says it is HEIF: an `ftyp` box of a sane size, with a major
 * brand of an HEVC image or of HEIF itself. The same rule as `has_heif_header`
 * in `src-tauri/src/commands/media.rs`. The stored type is only a guess from
 * the file name: a JPEG can be called `IMG_1234.HEIC`.
 */
export function hasHeifHeader(bytes: Uint8Array): boolean {
  if (bytes.length < 12) return false
  const size = bytes.slice(0, 4).reduce((n, byte) => n * 256 + byte, 0)
  const type = String.fromCharCode(...bytes.slice(4, 12))
  return size >= 16 && size <= 4096 && /^ftyp(hei[cxms]|hev[cx]|mif1|msf1)$/.test(type)
}
