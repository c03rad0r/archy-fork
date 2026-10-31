// What this browser remembers about its own logins, so the post-login notice can
// tell the owner's own signer login from someone else's. Timestamps and a
// dismissal marker only: no secrets. Kept in localStorage (not per tab), so a
// new tab reads the same record.

const KEY = 'archipelago:signer-login:v1'
const FRESH_KEY = 'archipelago:signer-login:fresh'
/** How many of this browser's own signer logins to remember. */
const MAX_STARTS = 20

interface Record {
  /** Unix seconds of this browser's latest login, and of the one before it. */
  last: number | null
  prev: number | null
  /** When `start` returned for each signer login this browser completed (Unix seconds). */
  starts: number[]
  dismissed: string | null
}

const EMPTY: Record = { last: null, prev: null, starts: [], dismissed: null }

function isNum(v: unknown): v is number {
  return typeof v === 'number' && Number.isFinite(v)
}

function read(): Record {
  try {
    const raw = localStorage.getItem(KEY)
    if (!raw) return { ...EMPTY, starts: [] }
    const p = JSON.parse(raw) as Partial<Record>
    return {
      last: isNum(p.last) ? p.last : null,
      prev: isNum(p.prev) ? p.prev : null,
      starts: Array.isArray(p.starts) ? p.starts.filter(isNum).slice(-MAX_STARTS) : [],
      dismissed: typeof p.dismissed === 'string' ? p.dismissed : null,
    }
  } catch {
    return { ...EMPTY, starts: [] }
  }
}

function write(rec: Record): void {
  try { localStorage.setItem(KEY, JSON.stringify(rec)) } catch { /* storage unavailable: the notice falls back to the last day */ }
}

/** Call when a login completes. For a signer login, `startedAt` is when `start`
 *  returned (the node stamps the attempt when it starts, not when it is approved
 *  or the owner clicks Continue). */
export function recordLogin(
  viaSigner: boolean,
  nowSeconds: number = Math.floor(Date.now() / 1000),
  startedAt?: number,
): void {
  const rec = read()
  rec.prev = rec.last
  rec.last = nowSeconds
  if (viaSigner && startedAt !== undefined) rec.starts = [...rec.starts, startedAt].slice(-MAX_STARTS)
  write(rec)
  try { sessionStorage.setItem(FRESH_KEY, String(nowSeconds)) } catch { /* ignore */ }
}

/** `sinceLogin` is where to start counting attempts. In the tab that just logged
 *  in it is the login before this one; in any other tab it is this
 *  browser's last login. */
export function readLoginContext(): { sinceLogin: number | null; ownSignerStarts: number[] } {
  const rec = read()
  let fresh: string | null = null
  try { fresh = sessionStorage.getItem(FRESH_KEY) } catch { /* ignore */ }
  const justLoggedIn = rec.last !== null && fresh === String(rec.last)
  return { sinceLogin: justLoggedIn ? rec.prev : rec.last, ownSignerStarts: rec.starts }
}

export function readDismissed(): string | null {
  return read().dismissed
}

export function writeDismissed(key: string): void {
  const rec = read()
  rec.dismissed = key
  write(rec)
}
