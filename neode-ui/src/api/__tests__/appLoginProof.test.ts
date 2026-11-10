import { describe, expect, it } from 'vitest'
import { appIdentityTargetOrigin, freshAppLoginChallenge } from '../appLoginProof'
describe('bounded app identity proof', () => {
  it('accepts only finite fresh server timestamps', () => {
    const now = 1700000000000
    expect(freshAppLoginChallenge(`archipelago-identity:${now}`, now)).toBe(true)
    for (const value of [now - 120001, now + 30001, Infinity, 0, Number.MAX_SAFE_INTEGER + 1]) {
      expect(freshAppLoginChallenge(`archipelago-identity:${value}`, now)).toBe(false)
    }
  })
  it('targets the actual frame origin, with wildcard only for explicit opaque sandboxes', () => {
    const frame = document.createElement('iframe'); frame.src = 'https://app.example/player'
    expect(appIdentityTargetOrigin(frame)).toBe('https://app.example')
    frame.setAttribute('sandbox', 'allow-scripts'); expect(appIdentityTargetOrigin(frame)).toBe('*')
    frame.setAttribute('sandbox', 'allow-scripts allow-same-origin'); expect(appIdentityTargetOrigin(frame)).toBe('https://app.example')
    frame.src = 'about:blank'; expect(appIdentityTargetOrigin(frame)).toBeNull()
  })
})
