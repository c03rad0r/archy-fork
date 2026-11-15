import { describe, expect, it } from 'vitest'
import { displayVersion } from '../version'

describe('version labels', () => {
  it('keeps release versions readable without repeated prefixes', () => {
    expect(displayVersion('vv1.0.60')).toBe('v1.0.60')
    expect(displayVersion('0.40.16')).toBe('v0.40.16')
    expect(displayVersion('2.0.0-alpha+uat')).toBe('2.0-alpha-UAT')
    expect(displayVersion(null)).toBe('')
  })
  it('does not present digests and channels as release versions', () => {
    expect(displayVersion('sha256:' + 'a'.repeat(64))).toBe('Build aaaaaaaaaaaa')
    expect(displayVersion('b'.repeat(64))).toBe('Build bbbbbbbbbbbb')
    expect(displayVersion('latest')).toBe('Latest')
    expect(displayVersion('stable')).toBe('Stable')
  })
})
