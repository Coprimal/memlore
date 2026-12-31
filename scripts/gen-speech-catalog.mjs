#!/usr/bin/env node
// Writes the catalog of speech-to-text language packs that memlore-engine embeds
// (src-tauri/crates/memlore-engine/src/ai/speech/catalog.json).
//
//   node scripts/gen-speech-catalog.mjs          write the catalog
//   node scripts/gen-speech-catalog.mjs --check  fail when it differs from upstream
//
// Paths, sizes and SHA256 come from the Hugging Face tree API at the pinned
// revision, language codes from the header of each pack, and unpacked sizes from
// the gzip trailer. No pack is downloaded whole (all of them are about 1.35 GB).
// To move to another revision, change REVISION, run the script, then run the
// ignored real-model test (src-tauri/vendor/tinyasr/VENDORED.md).
import { readFile, writeFile } from 'node:fs/promises'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { constants, gunzipSync } from 'node:zlib'
import prettier from 'prettier'

const REPO = 'TelegramMessenger/TinyASR'
const REVISION = '0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239'
const VAD = 'models/silero_vad.onnx.gz'
const PARAGRAPHS = 'models/tinypar.tpar.gz'
// The pack to download for a language that several packs have.
const PREFERRED = { bn: 'bn', en: 'en-ru-uk', fa: 'fa' }
const HEADER_BYTES = 64 * 1024

const OUT = path.join(
  path.dirname(fileURLToPath(import.meta.url)),
  '../src-tauri/crates/memlore-engine/src/ai/speech/catalog.json',
)

async function get(url, range) {
  const res = await fetch(url, { headers: range ? { Range: range } : {} })
  if (res.status !== (range ? 206 : 200)) throw new Error(`HTTP ${res.status} for ${url}`)
  return res
}

const fileUrl = (file) => `https://huggingface.co/${REPO}/resolve/${REVISION}/${file}`

// ISIZE, the last four bytes of a gzip file.
async function unpackedSize(entry) {
  const range = `bytes=${entry.size - 4}-${entry.size - 1}`
  const bytes = Buffer.from(await (await get(fileUrl(entry.path), range)).arrayBuffer())
  if (bytes.length !== 4) throw new Error(`bad trailer of ${entry.path}`)
  return bytes.readUInt32LE(0)
}

// The settings at the start of a .tzf file: u32 count of (string, i32), then u32
// count of (string, string); a string is a u16 length and its UTF-8 bytes.
async function languages(entry) {
  const range = `bytes=0-${HEADER_BYTES - 1}`
  const gz = Buffer.from(await (await get(fileUrl(entry.path), range)).arrayBuffer())
  const raw = gunzipSync(gz, { finishFlush: constants.Z_SYNC_FLUSH })
  if (!/^TZF[3-7]$/.test(raw.toString('latin1', 0, 4))) throw new Error(`${entry.path}: not TZF3-7`)
  let at = 4
  const u32 = () => raw.readUInt32LE((at += 4) - 4)
  const str = () => {
    const len = raw.readUInt16LE(at)
    at += 2 + len
    if (at > raw.length) throw new Error(`${entry.path}: header longer than ${HEADER_BYTES} bytes`)
    return raw.toString('utf8', at - len, at)
  }
  let count
  for (let n = u32(); n > 0; n--) {
    const key = str()
    const value = u32()
    if (key === 'n_langs') count = value
  }
  const text = new Map()
  for (let n = u32(); n > 0; n--) {
    const key = str()
    text.set(key, str())
  }
  if (!count) throw new Error(`${entry.path}: no n_langs`)
  return Array.from({ length: count }, (_, k) => {
    const code = text.get(`lang.${k}`)
    if (!code) throw new Error(`${entry.path}: no lang.${k}`)
    return code
  })
}

async function build() {
  const url = `https://huggingface.co/api/models/${REPO}/tree/${REVISION}/models`
  const res = await get(url)
  if (res.headers.get('link')) throw new Error('the file list has more than one page')
  const tree = (await res.json()).filter((e) => e.type === 'file')

  const asset = async (entry) => {
    // The app joins the name to a folder.
    if (!/^models\/[A-Za-z0-9_-]+\.(tzf|tpar|onnx)\.gz$/.test(entry?.path ?? '')) {
      throw new Error(`unexpected file name: ${entry?.path}`)
    }
    const sha256 = entry?.lfs?.oid
    if (!/^[0-9a-f]{64}$/.test(sha256 ?? '')) throw new Error(`no SHA256 for ${entry?.path}`)
    return { file: entry.path, size: entry.size, sha256, unpackedSize: await unpackedSize(entry) }
  }
  const single = (file) => asset(tree.find((e) => e.path === file))

  const packs = []
  for (const entry of tree.filter((e) => e.path.endsWith('.tzf.gz'))) {
    packs.push({
      id: path.basename(entry.path, '.tzf.gz'),
      ...(await asset(entry)),
      languages: await languages(entry),
    })
  }
  packs.sort((a, b) => (a.id < b.id ? -1 : 1))

  const having = new Map()
  for (const pack of packs) {
    for (const code of pack.languages) having.set(code, [...(having.get(code) ?? []), pack.id])
  }
  for (const [code, ids] of having) {
    if (ids.length > 1 && !ids.includes(PREFERRED[code])) {
      throw new Error(`"${code}" is in ${ids.join(', ')}: choose one in PREFERRED`)
    }
  }
  for (const code of Object.keys(PREFERRED)) {
    if ((having.get(code) ?? []).length < 2) throw new Error(`PREFERRED "${code}" is not needed`)
  }

  const catalog = {
    repo: REPO,
    revision: REVISION,
    voiceActivity: await single(VAD),
    paragraphs: await single(PARAGRAPHS),
    preferred: PREFERRED,
    packs,
  }
  const options = await prettier.resolveConfig(OUT)
  const text = await prettier.format(JSON.stringify(catalog), { ...options, parser: 'json' })
  return { text, summary: `${packs.length} packs, ${having.size} languages` }
}

const { text, summary } = await build()
if (process.argv.includes('--check')) {
  if ((await readFile(OUT, 'utf8')) !== text) {
    console.error('speech catalog: differs from upstream; run node scripts/gen-speech-catalog.mjs')
    process.exit(1)
  }
  console.log(`speech catalog: no difference, ${summary}`)
} else {
  await writeFile(OUT, text)
  console.log(`speech catalog: wrote ${summary}`)
}
