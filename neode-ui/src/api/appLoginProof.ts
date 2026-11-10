/** App login assertions are short-lived and never generic message signatures. */
export function freshAppLoginChallenge(challenge: unknown, now = Date.now()): challenge is string {
  if (typeof challenge !== 'string' || !/^archipelago-identity:\d+$/.test(challenge)) return false
  const issued = Number(challenge.slice('archipelago-identity:'.length))
  return Number.isSafeInteger(issued) && issued > 0 && issued <= now + 30000 && issued >= now - 120000
}

export function appIdentityTargetOrigin(frame: HTMLIFrameElement): string | null {
  try {
    const url = new URL(frame.src, window.location.href)
    if (!['http:', 'https:'].includes(url.protocol)) return null
    // Opaque sandbox frames cannot receive a concrete-origin postMessage.
    const sandbox = frame.getAttribute?.('sandbox')
    return sandbox != null && !sandbox.split(/\s+/).includes('allow-same-origin') ? '*' : url.origin
  } catch { return null }
}
