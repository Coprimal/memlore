/** Where the speech models come from. */
export const SPEECH_MODELS = {
  name: 'TelegramMessenger/TinyASR',
  licenseSpdx: 'Apache-2.0',
  url: 'https://huggingface.co/TelegramMessenger/TinyASR',
}

const ERROR_KEYS: Record<string, string> = {
  download_http: 'speech.error.download',
  download_io: 'speech.error.download',
  speech_download_client: 'speech.error.download',
  download_sha256_mismatch: 'speech.error.damaged',
  download_size_mismatch: 'speech.error.damaged',
  speech_unpack: 'speech.error.damaged',
  speech_storage: 'speech.error.storage',
  speech_pack_in_use: 'speech.error.in_use',
  speech_pack_downloading: 'speech.error.downloading',
}

/** Key of the message for a language pack error code, in the `ai` namespace. */
export function speechPackErrorKey(code: string): string {
  return ERROR_KEYS[code] ?? 'speech.error.unknown'
}
