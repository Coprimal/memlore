import { describe, it, expect, beforeEach, vi } from 'vitest'
import { renderHook, waitFor } from '@testing-library/react'

// Replaces the suite-wide Mac pin; `osTraits` reads it when the module loads.
const os = vi.hoisted(() => ({ name: 'macos' }))
vi.mock('@tauri-apps/plugin-os', () => ({ platform: () => os.name, arch: () => 'x86_64' }))
vi.mock('../lib/tauri', () => ({
  getSetting: vi.fn(async (name: string) => (name === 'map_tile_source' ? 'mapkit' : null)),
  setSetting: vi.fn(),
  getMapkitToken: vi.fn(async () => ({ available: true, token: 'jwt' })),
}))

beforeEach(() => {
  vi.resetModules()
})

describe('MapKit as a map source', () => {
  // Linux never offers it, even with a token and a stored `mapkit` choice: the
  // map falls back to the source chooser instead of a blank panel.
  it.each([
    ['macos', true],
    ['windows', true],
    ['linux', false],
  ])('%s: available %s', async (name, available) => {
    os.name = name
    const { isMapSourceUsable, useMapSourceSettings } = await import('./useMapSourceSettings')
    const { result } = renderHook(() => useMapSourceSettings())
    await waitFor(() => expect(result.current.isLoading).toBe(false))

    const { source, mapkitAvailable } = result.current
    expect(source).toBe('mapkit')
    expect(mapkitAvailable).toBe(available)
    expect(isMapSourceUsable(source, '', 'not_downloaded', mapkitAvailable)).toBe(available)
  })
})
