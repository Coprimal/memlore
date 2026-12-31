import { afterEach, describe, it, expect, beforeEach, vi } from 'vitest'
import { canLock, lockApp, lockBlockedReason } from './lock'
import { useChatComposerAttachmentsStore } from '../stores/chatComposerAttachmentsStore'
import { useChatComposerDraftStore } from '../stores/chatComposerDraftStore'
import { useSettingsStore } from '../stores/settingsStore'
import { useSyncStore } from '../stores/syncStore'
import { makeDefaultTab, useTabStore, type Tab } from '../stores/tabStore'
import { finishActiveDictation } from './dictation'
import { registerEditorFlush } from './editorFlush'
import * as tauri from './tauri'

vi.mock('./tauri', () => ({
  lockEncryption: vi.fn().mockResolvedValue(undefined),
}))
vi.mock('./dictation', () => ({
  finishActiveDictation: vi.fn(() => false),
}))

function seedSettings(partial: Partial<ReturnType<typeof useSettingsStore.getState>>) {
  useSettingsStore.setState({
    isLocked: false,
    encryptionMode: null,
    isBiometricEnabled: false,
    ...partial,
  })
}

function makeTab(overrides: Partial<Tab> = {}): Tab {
  return {
    ...makeDefaultTab(),
    id: 'tab-1',
    dirty: false,
    ...overrides,
  }
}

beforeEach(() => {
  seedSettings({})
  useTabStore.setState({ tabs: [makeTab({ id: 'tab-1' })], activeTabId: 'tab-1' })
  useChatComposerDraftStore.setState({ draftsBySessionId: {} })
  useChatComposerAttachmentsStore.setState({ attachmentsBySessionId: {}, searchQuery: '' })
})

describe('canLock', () => {
  it('returns false when encryptionMode is null (not yet probed)', () => {
    seedSettings({ encryptionMode: null })
    expect(canLock()).toBe(false)
  })

  it('returns true when encryptionMode is password and active tab is not dirty', () => {
    seedSettings({ encryptionMode: 'password' })
    useTabStore.setState({ tabs: [makeTab({ id: 'tab-1', dirty: false })], activeTabId: 'tab-1' })
    expect(canLock()).toBe(true)
  })

  // A refused lock leaves the journal open for whoever comes next: `lockApp` saves first.
  it('returns true while the active tab has unsaved text', () => {
    seedSettings({ encryptionMode: 'password' })
    useTabStore.setState({ tabs: [makeTab({ id: 'tab-1', dirty: true })], activeTabId: 'tab-1' })
    expect(canLock()).toBe(true)
  })
})

describe('lockBlockedReason', () => {
  it('returns "no-password" when encryptionMode is not password', () => {
    seedSettings({ encryptionMode: null })
    expect(lockBlockedReason()).toBe('no-password')
  })

  it('returns null when encryptionMode is password and tab is not dirty', () => {
    seedSettings({ encryptionMode: 'password' })
    useTabStore.setState({ tabs: [makeTab({ id: 'tab-1', dirty: false })], activeTabId: 'tab-1' })
    expect(lockBlockedReason()).toBeNull()
  })
})

describe('lockApp', () => {
  it('clears selectedChatSessionId on every tab without using updateActiveTab history', async () => {
    seedSettings({ encryptionMode: 'password' })
    useTabStore.setState({
      tabs: [
        makeTab({ id: 'tab-1', activeView: 'chat', selectedChatSessionId: 'sess-a' }),
        makeTab({ id: 'tab-2', activeView: 'settings', selectedChatSessionId: 'sess-b' }),
      ],
      activeTabId: 'tab-1',
    })
    await lockApp()
    const tabs = useTabStore.getState().tabs
    expect(tabs.every((t) => t.selectedChatSessionId === null)).toBe(true)
    expect(useSettingsStore.getState().isLocked).toBe(true)
    expect(tauri.lockEncryption).toHaveBeenCalled()
  })

  it('no-ops tab rewrite when no chat session is selected', async () => {
    seedSettings({ encryptionMode: 'password' })
    const before = useTabStore.getState().tabs
    await lockApp()
    // Same references — we skip setState when nothing to clear
    expect(useTabStore.getState().tabs).toBe(before)
  })

  it('clears unsent Daily Chat composer drafts', async () => {
    seedSettings({ encryptionMode: 'password' })
    useChatComposerDraftStore.getState().setDraft('sess-1', 'unsent draft')
    useChatComposerDraftStore.getState().setDraft('sess-2', 'another draft')

    await lockApp()

    expect(useChatComposerDraftStore.getState().draftsBySessionId).toEqual({})
    expect(useChatComposerDraftStore.getState().getDraft('sess-1')).toBe('')
  })

  it('clears unsent Daily Chat composer attachments and search query', async () => {
    seedSettings({ encryptionMode: 'password' })
    useChatComposerAttachmentsStore
      .getState()
      .setAttachments('sess-1', [
        { kind: 'entry', id: 'ent-1', title: 'Morning', entryDate: 1_700_000_000 },
      ])
    useChatComposerAttachmentsStore.getState().setSearchQuery('morning')

    await lockApp()

    expect(useChatComposerAttachmentsStore.getState().attachmentsBySessionId).toEqual({})
    expect(useChatComposerAttachmentsStore.getState().getAttachments('sess-1')).toEqual([])
    expect(useChatComposerAttachmentsStore.getState().getSearchQuery()).toBe('')
  })

  it('clears sync notices, which can name entries', async () => {
    seedSettings({ encryptionMode: 'password' })
    useSyncStore.setState({ notices: [{ kind: 'replaced', field: 'body', title: 'Private' }] })

    await lockApp()

    expect(useSyncStore.getState().notices).toEqual([])
  })

  it('locks although the backend never answers', async () => {
    vi.useFakeTimers()
    vi.spyOn(console, 'warn').mockImplementation(() => {})
    try {
      seedSettings({ encryptionMode: 'password' })
      vi.mocked(tauri.lockEncryption).mockReturnValueOnce(new Promise(() => {}))
      const locked = lockApp()
      await vi.advanceTimersByTimeAsync(2000)
      await locked
      expect(useSettingsStore.getState().isLocked).toBe(true)
    } finally {
      vi.useRealTimers()
      vi.restoreAllMocks()
    }
  })

  it('locks once when it is asked again while the save still runs', async () => {
    vi.mocked(tauri.lockEncryption).mockClear()
    let stored = () => {}
    const unregister = registerEditorFlush(() => new Promise((resolve) => (stored = resolve)))
    try {
      const first = lockApp()
      const second = lockApp()
      stored()
      await Promise.all([first, second])
      expect(tauri.lockEncryption).toHaveBeenCalledOnce()
    } finally {
      unregister()
    }
  })

  describe('with unsaved text', () => {
    async function lockWith(flush: () => Promise<void>) {
      const steps: string[] = []
      vi.mocked(tauri.lockEncryption).mockImplementationOnce(async () => {
        steps.push('key cleared')
      })
      const unregister = registerEditorFlush(async () => {
        steps.push('flush')
        await flush()
        steps.push('stored')
      })
      try {
        const locked = lockApp()
        await vi.advanceTimersByTimeAsync(1999)
        const before = [...steps]
        await vi.advanceTimersByTimeAsync(1)
        await locked
        return { before, steps }
      } finally {
        unregister()
      }
    }

    beforeEach(() => {
      vi.useFakeTimers()
      vi.spyOn(console, 'warn').mockImplementation(() => {})
      seedSettings({ encryptionMode: 'password' })
      useTabStore.setState({
        tabs: [makeTab({ id: 'tab-1', dirty: true })],
        activeTabId: 'tab-1',
      })
    })

    afterEach(() => {
      vi.useRealTimers()
      vi.restoreAllMocks()
    })

    it('stores the text before the key is cleared', async () => {
      const { steps } = await lockWith(() => new Promise((resolve) => setTimeout(resolve, 500)))

      expect(finishActiveDictation).toHaveBeenLastCalledWith('app_lock')
      expect(steps).toEqual(['flush', 'stored', 'key cleared'])
      expect(vi.getTimerCount()).toBe(0)
    })

    it('waits at most 2 seconds for a flush that hangs', async () => {
      const { before, steps } = await lockWith(() => new Promise(() => {}))

      expect(before).toEqual(['flush'])
      expect(steps).toEqual(['flush', 'key cleared'])
      expect(useSettingsStore.getState().isLocked).toBe(true)
    })

    const fail = () => {
      throw new Error('secret words')
    }
    it.each([
      {
        what: 'the flush fails',
        end: () => true,
        flush: async () => fail(),
        expected: ['flush', 'key cleared'],
      },
      {
        // The sentences before it can still be stored.
        what: 'ending the dictation throws',
        end: fail,
        flush: async () => {},
        expected: ['flush', 'stored', 'key cleared'],
      },
    ])('locks when $what, and logs no text', async ({ end, flush, expected }) => {
      vi.mocked(finishActiveDictation).mockReset().mockImplementationOnce(end)
      const { steps } = await lockWith(flush)

      expect(steps).toEqual(expected)
      expect(useSettingsStore.getState().isLocked).toBe(true)
      expect(console.warn).toHaveBeenCalledOnce()
      expect(JSON.stringify(vi.mocked(console.warn).mock.calls)).not.toContain('secret')
    })
  })
})
