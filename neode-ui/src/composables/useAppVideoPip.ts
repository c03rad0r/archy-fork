import { onBeforeUnmount, watch, type Ref } from 'vue'
import { appHasVideoPip } from '@/views/discover/curatedApps'
import { useAppStore } from '@/stores/app'
import { nativeChannel } from './useCompanionVideoPip'
import { reserveVideoPip, type VideoPipReservation } from './videoPipReservation'

/** Main-frame mediation, not a grant of native bridge access to child frames.
 * An installed, verified app must fullscreen its actual video in a user gesture
 * before requesting native entry. No URL, cookie or media stream crosses here. */
export function useAppVideoPip(appId: Ref<string>, url: Ref<string>, frame: Ref<HTMLIFrameElement | null>) {
  const store = useAppStore()
  const installedVersion = () => store.data?.['package-data']?.[appId.value]?.manifest?.version
  const origin = () => { try { return new URL(url.value, location.origin).origin } catch { return '' } }
  let admitted: { source: Window; origin: string; id: string; version: string; nonce: string } | null = null
  let nativeSession: string | null = null
  let reservation: VideoPipReservation | null = null
  let acquisition: string | null = null, settlePresentation: (() => void) | null = null
  let busy = false, generation = 0
  // Retiring owners outlive the active admission; only their exact child can
  // complete cleanup. Native restoration is not child-document readback.
  const cleanups = new Map<string, { source: Window; origin: string; session: string; settle: () => void; lease: VideoPipReservation }>()
  let unsubscribe: (() => void) | null = null
  const token = () => {
    const bytes = crypto.getRandomValues(new Uint8Array(16))
    bytes[6] = (bytes[6]! & 15) | 64; bytes[8] = (bytes[8]! & 63) | 128
    const hex = Array.from(bytes, byte => byte.toString(16).padStart(2, '0')).join('')
    return `${hex.slice(0,8)}-${hex.slice(8,12)}-${hex.slice(12,16)}-${hex.slice(16,20)}-${hex.slice(20)}`
  }
  function reply(state: string, values: Record<string, unknown> = {}) {
    admitted?.source.postMessage({ type: 'archipelago:video-state', version: 1, session: admitted.nonce, acquisition, state, ...values }, admitted.origin)
  }
  function matches() {
    return admitted && admitted.source === frame.value?.contentWindow && admitted.origin === origin()
      && admitted.id === appId.value && admitted.version === installedVersion()
  }
  function authorized() {
    return matches() && appHasVideoPip(appId.value, installedVersion())
  }
  function release() {
    reservation?.retire(); reservation = null
    acquisition = null; settlePresentation = null
    ++generation; busy = false
    nativeSession = null
    unsubscribe?.(); unsubscribe = null
  }
  function dispose() { reply('released'); release(); admitted = null }
  function connect() {
    const version = installedVersion(), source = frame.value?.contentWindow
    if (!source || !version || !origin() || !appHasVideoPip(appId.value, version)) { dispose(); return }
    if (!matches()) { dispose(); admitted = { source, origin: origin(), id: appId.value, version, nonce: token() } }
    // Capability is separate from entry: fullscreen/system PiP may still fail.
    reply('connected', { native: Boolean(nativeChannel()) })
  }
  // This receiver belongs to outstanding acquisitions, not the mounted host.
  // It admits cleanup only and detaches once every captured owner has settled.
  function handleCleanup(event: MessageEvent) {
    const data = event.data
    if (!data || data.version !== 1 || data.type !== 'archipelago:video-request' || data.action !== 'release') return
    const cleanup = cleanups.get(data.acquisition)
    if (cleanup && event.source === cleanup.source && event.origin === cleanup.origin
      && data.session === cleanup.session && data.presentationSettled === true) {
      cleanups.delete(data.acquisition)
      if (!cleanups.size) window.removeEventListener('message', handleCleanup)
      cleanup.settle()
      if (reservation === cleanup.lease) { settlePresentation?.(); release() }
    }
  }
  async function handle(event: MessageEvent) {
    const data = event.data
    if (!data || data.version !== 1) return
    if (data.type === 'archipelago:video-request' && data.action === 'release') {
      handleCleanup(event)
      return
    }
    if (event.source !== frame.value?.contentWindow || event.origin !== origin()) return
    if (data.type === 'archipelago:video-ready') { connect(); return }
    if (!matches() || data.type !== 'archipelago:video-request' || data.session !== admitted!.nonce) return
    if (!authorized()) { dispose(); return }
    if (data.action === 'reserve') {
      if (reservation || busy || nativeSession) return
      if (typeof data.acquisition !== 'string' || !/^[a-f0-9-]{36}$/.test(data.acquisition)) return
      const channel = nativeChannel(), target = frame.value
      if (!channel || !target) { reply('error', { acquisition: data.acquisition, message: 'Native picture-in-picture is unavailable.' }); return }
      reservation = reserveVideoPip(channel, token(), target)
      if (reservation) {
        acquisition = data.acquisition
        // A cross-frame fullscreen promise is not observable here. Teardown
        // cannot prove it settled; retain ownership until the paired child does.
        let settleEntry!: () => void
        void reservation.fullscreen(() => new Promise<void>(resolve => { settleEntry = resolve; settlePresentation = resolve }))
        const lease = reservation, owner = admitted!
        lease.holdPresentation(new Promise<void>(resolve => {
          cleanups.set(data.acquisition, { source: owner.source, origin: owner.origin, session: owner.nonce,
            lease, settle: () => { settleEntry(); resolve() } })
          window.addEventListener('message', handleCleanup)
        }))
      }
      reply(reservation ? 'reserved' : 'error', { acquisition: data.acquisition, ...(reservation ? {} : { message: 'A video session is already reserved. Return to its viewer first.' }) })
      return
    }
    if (!reservation || data.acquisition !== acquisition) {
      if (data.action === 'enter') reply('error', { acquisition: data.acquisition, message: 'Reserve picture-in-picture before fullscreen.' })
      return
    }
    if (data.action === 'state') {
      if (nativeSession && typeof data.playing === 'boolean') {
        void nativeChannel()?.call('state', { session: nativeSession, playing: data.playing }).catch(() => {})
      }
      return
    }
    if (data.action !== 'enter' || busy || nativeSession) return

    if (!appHasVideoPip(appId.value, installedVersion())) { reply('error', { message: 'Video permission is no longer available.' }); return }
    if (document.fullscreenElement !== frame.value || !Number.isInteger(data.width) || !Number.isInteger(data.height)
      || data.width < 1 || data.height < 1 || data.width > 16384 || data.height > 16384 || typeof data.playing !== 'boolean') {
      reply('error', { message: 'Fullscreen the playing video before requesting picture-in-picture.' }); return
    }
    const channel = nativeChannel()
    if (!channel) { reply('error', { message: 'Native picture-in-picture is unavailable.' }); return }
    busy = true; const scope = ++generation, lease = reservation, id = lease.id; nativeSession = id
    settlePresentation?.(); settlePresentation = null
    unsubscribe = channel.subscribe(event => {
      if (event.session !== nativeSession) return
      if (!authorized()) { dispose(); return }
      if (event.state === 'command' && (event.command === 'play' || event.command === 'pause')) reply('command', { command: event.command })
      if (event.state === 'entered') reply('entered')
      if (event.state === 'closed' || event.state === 'restored') { reply(String(event.state)); release() }
    })
    try {
      await lease.arm({ width: data.width, height: data.height, playing: data.playing })
      if (scope !== generation) return
      if (!authorized()) { dispose(); return }
      if (document.fullscreenElement !== frame.value) return
      const result = await lease.enter()
      if (scope !== generation) return
      if (!authorized()) { dispose(); return }
      if (result.active !== true) throw new Error('The companion did not enter picture-in-picture.')
      reply('entered')
    } catch (error) {
      if (scope === generation) { reply('error', { message: error instanceof Error ? error.message : 'Picture-in-picture failed.' }); release() }
    } finally {
      if (scope === generation) {
        busy = false
        if (document.fullscreenElement !== frame.value) release()
      }
    }
  }
  watch([appId, url, frame, installedVersion, () => appHasVideoPip(appId.value, installedVersion())], () => {
    if (admitted && !matches()) dispose()
    connect()
  }, { flush: 'sync' })
  onBeforeUnmount(dispose)
  return { connect, handle, dispose }
}
