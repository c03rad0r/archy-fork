/** Check if a URL has a safe http(s) protocol */
export function isSafeImgSrc(src: string): boolean {
  try {
    const u = new URL(src)
    return /^https?:$/i.test(u.protocol)
  } catch {
    return false
  }
}

/** Type-guard variant: check if value is a defined, safe http(s) URL */
export function isSafeUrl(u: string | null | undefined): u is string {
  return !!u && typeof u === 'string' && /^https?:\/\//i.test(u.trim())
}

import DOMPurify from 'dompurify'

const ALLOWED_TAGS_LIST = ['p', 'br', 'a', 'strong', 'em', 'b', 'i', 'ul', 'ol', 'li', 'blockquote', 'h1', 'h2', 'h3', 'h4', 'span', 'div']

/** Sanitize HTML using DOMPurify with restricted tag set */
export function sanitizeHtml(html: string): string {
  return DOMPurify.sanitize(html, {
    ALLOWED_TAGS: ALLOWED_TAGS_LIST,
    ALLOWED_ATTR: ['href', 'src', 'target', 'rel'],
  })
}

/** Escape HTML entities for safe rendering in a text context */
export function escapeHtml(text: string): string {
  return text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
}

/** Extract a domain from a URL, stripping www prefix */
export function formatDomain(url: string): string {
  try {
    return new URL(url).hostname.replace(/^www\./, '')
  } catch {
    return url
  }
}

/** Rich text may contain math and static SVG, but never active HTML or URLs. */
export function sanitizeRichHtml(html: string): string {
  return DOMPurify.sanitize(html, {
    USE_PROFILES: { html: true, svg: true, mathMl: true },
    FORBID_TAGS: ['style', 'script', 'iframe', 'object', 'embed', 'form', 'input', 'button', 'textarea', 'select', 'foreignObject'],
    FORBID_ATTR: ['style', 'srcdoc', 'formaction', 'target'],
    SANITIZE_DOM: true, // Preserve safe SVG marker/heading IDs and their references.
  })
}

/** Vue escapes attribute syntax but does not reject executable URL schemes. */
export function safeLinkUrl(value: unknown): string | undefined {
  if (typeof value !== 'string' || !value.trim()) return undefined
  try {
    const url = new URL(value, window.location.origin)
    return ['http:', 'https:', 'lightning:', 'bitcoin:', 'nostr:', 'fedi:', 'web+cashu:', 'mailto:', 'tel:'].includes(url.protocol)
      ? value.trim() : undefined
  } catch { return undefined }
}
