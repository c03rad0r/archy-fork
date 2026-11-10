import { describe, expect, it, vi } from 'vitest'
import { sameOriginFrameDocument } from '../frameDocument'
describe('embedded app DOM access', () => {
  function fixture(src: string, sandbox?: string) {
    const frame = document.createElement('iframe')
    frame.src = src
    if (sandbox !== undefined) frame.setAttribute('sandbox', sandbox)
    const doc = document.implementation.createHTMLDocument('app')
    const read = vi.fn(() => doc)
    Object.defineProperty(frame, 'contentDocument', { get: read })
    return { frame, doc, read }
  }
  it('does not probe cross-origin or opaque sandboxed apps', () => {
    for (const f of [fixture('https://app.invalid'), fixture('/app', 'allow-scripts')]) {
      expect(sameOriginFrameDocument(f.frame)).toBeNull()
      expect(f.read).not.toHaveBeenCalled()
    }
  })
  it('can inspect accessible same-origin frames', () => {
    const f = fixture('/app', 'allow-same-origin')
    expect(sameOriginFrameDocument(f.frame)).toBe(f.doc)
  })
})
