import { afterEach, describe, expect, it } from 'vitest'
import { __setSignedCatalogForTests, appHasVideoPip, type SignedAppEntry } from '../curatedApps'

function policy(launch: Record<string, unknown> = {}) {
  const entry = { version: '1.0.0', manifest: { app: { id: 'test-camera', metadata: { launch } } } } as SignedAppEntry
  __setSignedCatalogForTests({ apps: { 'test-camera': entry } })
}

afterEach(() => __setSignedCatalogForTests(null))

describe('verified video PiP launch policy', () => {
  it('requires exact verified host-frame opt-in for the installed version', () => {
    policy({ iframe_permissions: ['picture-in-picture'] })
    expect(appHasVideoPip('test-camera', '1.0.0')).toBe(false)

    policy({ video_pip: 'archipelago-video-v1', requires_host_frame: true })
    expect(appHasVideoPip('test-camera', '1.0.0')).toBe(true)
    expect(appHasVideoPip('test-camera', '2.0.0')).toBe(false)
    expect(appHasVideoPip('test-camera')).toBe(false)

    policy({ video_pip: 'archipelago-video-v1', requires_host_frame: true, open_in_new_tab: true })
    expect(appHasVideoPip('test-camera', '1.0.0')).toBe(false)
  })
})
