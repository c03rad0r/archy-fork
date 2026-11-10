/** Read only frames whose declared origin and sandbox permit DOM access.
 * Cross-origin apps communicate through the authenticated message bridges.
 */
export function sameOriginFrameDocument(frame: HTMLIFrameElement | null | undefined): Document | null {
  if (!frame) return null
  try {
    if (frame.hasAttribute('sandbox') && !frame.getAttribute('sandbox')!.split(/\s+/).includes('allow-same-origin')) return null
    const url = new URL(frame.src || 'about:blank', window.location.href)
    if (url.protocol !== 'about:' && url.origin !== window.location.origin) return null
    if (url.protocol === 'about:' && url.href !== 'about:blank' && url.href !== 'about:srcdoc') return null
    return frame.contentDocument
  } catch {
    // A same-origin URL can redirect to another origin after navigation.
    return null
  }
}
