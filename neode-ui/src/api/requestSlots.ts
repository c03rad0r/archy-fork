/** Reserve HTTP/1 connection capacity for route code and user-requested data.
 * Background scans also leave RPC slots available for opening a peer folder.
 */
export type RequestPriority = 'foreground' | 'background'
type WaitingRequest = { priority: RequestPriority; enter: () => void }

export class RequestSlots {
  private active = 0
  private backgroundActive = 0
  private waiting: WaitingRequest[] = []
  private readonly limit: number
  private readonly backgroundLimit: number

  constructor(limit: number) {
    this.limit = limit
    this.backgroundLimit = Math.max(1, limit - 2)
  }

  private drain() {
    while (this.active < this.limit) {
      let index = this.waiting.findIndex(request => request.priority === 'foreground')
      if (index < 0 && this.backgroundActive < this.backgroundLimit && this.waiting.length) index = 0
      if (index < 0) return
      this.waiting.splice(index, 1)[0]!.enter()
    }
  }

  acquire(signal: AbortSignal, priority: RequestPriority = 'foreground'): Promise<() => void> {
    return new Promise((resolve, reject) => {
      const abort = () => {
        this.waiting = this.waiting.filter(candidate => candidate !== request)
        reject(new DOMException('Request cancelled while queued', 'AbortError'))
        this.drain()
      }
      const request: WaitingRequest = {
        priority,
        enter: () => {
          signal.removeEventListener('abort', abort)
          if (signal.aborted) { abort(); return }
          this.active++
          if (priority === 'background') this.backgroundActive++
          let released = false
          resolve(() => {
            if (released) return
            released = true
            this.active--
            if (priority === 'background') this.backgroundActive--
            this.drain()
          })
        },
      }
      if (signal.aborted) { abort(); return }
      this.waiting.push(request)
      signal.addEventListener('abort', abort, { once: true })
      this.drain()
    })
  }
}

/** TLS does not imply HTTP/2: the node also serves HTTPS over HTTP/1.1.
 * Only bypass the connection budget for a confirmed multiplexed, same-origin
 * connection. Missing timing information stays bounded.
 */
export function needsRpcSlots(
  apiUrl: string,
  pageUrl = window.location.href,
  protocol = (performance.getEntriesByType?.('navigation')[0] as PerformanceNavigationTiming | undefined)?.nextHopProtocol ?? '',
): boolean {
  if (protocol !== 'h2' && protocol !== 'h3') return true
  try {
    return new URL(apiUrl, pageUrl).origin !== new URL(pageUrl).origin
  } catch {
    return true
  }
}

export const httpRpcSlots = new RequestSlots(4)
