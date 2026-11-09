// DOMPurify requires a browser-compatible DOM; the host suite uses jsdom.
import { describe, expect, it } from 'vitest'
import { sanitizeRichHtml, safeLinkUrl } from '@aiui/app/utils/html'
describe('native rich content boundary', () => {
  it('removes scripts, handlers, active URL schemes, forms, foreignObject and CSS overlays', () => {
    const rendered = sanitizeRichHtml('<img src=x onerror="alert(1)"><script>alert(1)</script><a href="javascript:alert(1)">link</a><form action=/rpc><input></form><svg><foreignObject><iframe srcdoc="evil"></iframe></foreignObject></svg><p style="position:fixed;inset:0">safe</p>')
    expect(rendered).not.toMatch(/onerror|<script|javascript:|<form|<input|foreignObject|<iframe|style=/i)
    expect(rendered).toContain('safe')
  })
})

it('rejects executable structured-card URLs and preserves supported navigation/payment links', () => {
  for (const value of ['javascript:alert(1)', '\njavascript:alert(1)', 'data:text/html,<script>alert(1)</script>', 'file:///etc/passwd']) expect(safeLinkUrl(value)).toBeUndefined()
  for (const value of ['https://example.test/', '/dashboard/settings', 'lightning:lnbc1fixture', 'nostr:npub1fixture']) expect(safeLinkUrl(value)).toBe(value)
})
