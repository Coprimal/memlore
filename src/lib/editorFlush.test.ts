import { describe, expect, it, vi } from 'vitest'
import { flushEditors, registerEditorFlush } from './editorFlush'

function deferred() {
  let resolve!: () => void
  let reject!: (e: Error) => void
  const promise = new Promise<void>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

describe('flushEditors', () => {
  // Two flush loops on one panel make each other's save stale and never end
  // (a retry after the caller's timeout used to start a second one).
  it('joins a flush that is still running instead of starting a second one', async () => {
    const first = deferred()
    const flush = vi.fn(() => first.promise)
    const unregister = registerEditorFlush(flush)
    try {
      const a = flushEditors()
      const b = flushEditors()
      expect(flush).toHaveBeenCalledTimes(1)
      first.resolve()
      await Promise.all([a, b])

      flush.mockImplementation(() => Promise.resolve())
      await flushEditors()
      expect(flush).toHaveBeenCalledTimes(2)
    } finally {
      unregister()
    }
  })

  it('rejects every caller of a failed flush, then runs again on the next call', async () => {
    const first = deferred()
    const flush = vi.fn(() => first.promise)
    const unregister = registerEditorFlush(flush)
    try {
      const a = flushEditors()
      const b = flushEditors()
      first.reject(new Error('save failed'))
      await expect(a).rejects.toThrow('save failed')
      await expect(b).rejects.toThrow('save failed')

      flush.mockImplementation(() => Promise.resolve())
      await expect(flushEditors()).resolves.toBeUndefined()
      expect(flush).toHaveBeenCalledTimes(2)
    } finally {
      unregister()
    }
  })
})
