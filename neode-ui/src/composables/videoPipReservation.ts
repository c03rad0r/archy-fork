type Channel = {
  call(action: string, values?: Record<string, unknown>, id?: string): Promise<Record<string, unknown>>
  subscribe(listener: (event: Record<string, unknown>) => void): () => void
}
const owners = new WeakMap<Channel, VideoPipReservation>()
export interface VideoPipReservation {
  readonly id: string
  arm(values: Record<string, unknown>): Promise<Record<string, unknown>>
  enter(): Promise<Record<string, unknown>>
  fullscreen(request: () => Promise<void>): Promise<void>
  holdPresentation(settlement: Promise<void>): void
  retire(): void
}
/** First acquisition wins, including pending and uncertain retirement. A release
 * reply/closed event does not prove OS exit after enter; restored does. */
export function reserveVideoPip(channel: Channel, id: string, target: Element): VideoPipReservation | null {
  if (owners.has(channel)) return null
  let retiring = false, armed = false, entered = false, restored = false
  let cleanupSettled = false, nativeReleased = false
  let presentationSettled = true
  const pending = new Set<Promise<unknown>>()
  const track = <T>(promise: Promise<T>): Promise<T> => {
    pending.add(promise)
    void promise.then(() => pending.delete(promise), () => pending.delete(promise))
    return promise
  }
  const exit = async () => {
    if (owners.get(channel) === lease && document.fullscreenElement === target) {
      if (typeof document.exitFullscreen !== 'function') throw new Error('Fullscreen retirement is unavailable.')
      await document.exitFullscreen()
      if (document.fullscreenElement === target) throw new Error('Fullscreen retirement is unconfirmed.')
    }
  }
  const free = () => { if (owners.get(channel) === lease) { owners.delete(channel); unsubscribe() } }
  const finish = () => {
    if (presentationSettled && cleanupSettled && (!armed || nativeReleased || restored) && (!entered || restored)) free()
  }
  async function retire() {
    if (retiring) return
    retiring = true
    try {
      await Promise.allSettled([...pending])
      await exit()
      if (armed && !restored) {
        try { await channel.call('release', { session: id }); nativeReleased = true }
        catch { /* A later correlated restored may still establish retirement. */ }
      }
      cleanupSettled = true
      finish()
    } catch { /* Uncertain fullscreen/native retirement stays reserved. */ }
  }
  const lease: VideoPipReservation = {
    id,
    arm(values) { armed = true; return track(channel.call('arm', values, id)) },
    enter() { entered = true; return track(channel.call('enter', { session: id })) },
    fullscreen(request) {
      try { return track(request()) } catch (error) { return track(Promise.reject(error)) }
    },
    holdPresentation(settlement) {
      presentationSettled = false
      void settlement.then(() => { presentationSettled = true; finish() }, () => { /* Failed child cleanup stays reserved. */ })
    },
    retire() { void retire() },
  }
  const unsubscribe = channel.subscribe(event => {
    if (event.session !== id || event.state !== 'restored') return
    restored = true
    if (retiring) finish()
  })
  owners.set(channel, lease)
  return lease
}
