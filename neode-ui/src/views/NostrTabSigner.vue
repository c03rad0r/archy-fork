<template>
  <main class="relative h-screen w-screen overflow-hidden bg-transparent" aria-label="Archipelago Nostr signer">
    <NostrIdentityPicker
      :show="showIdentityPicker"
      :app-name="appName"
      @select="onIdentitySelected"
      @cancel="cancelIdentitySelection"
    />
    <FreshAuthorizationModal :scope="rentalBridge.authorizationScope" />
      <RentalPurchaseConsent v-if="!bridge.showConsent.value && !showIdentityPicker && !registrationBridge.request.value" :request="rentalBridge.request.value" :quote="rentalBridge.quote.value" :phase="rentalBridge.phase.value" :progress="rentalBridge.progress.value" :error="rentalBridge.error.value" :payment-method="rentalBridge.paymentMethod.value" :fee-limit="rentalBridge.feeLimit.value" :selection-locked="rentalBridge.selectionLocked.value" :external-check-requested="rentalBridge.externalCheckRequested.value" :external-check-in-flight="rentalBridge.externalCheckInFlight.value" @select-method="rentalBridge.selectMethod" @change-method="rentalBridge.changeExternalMethod" @check-payment="rentalBridge.checkExternalPayment" @set-fee-limit="rentalBridge.setFeeLimit" @cancel-unpaid="rentalBridge.cancelUnpaid" @review="rentalBridge.review" @approve="rentalBridge.approve" @cancel="rentalBridge.cancel" />
      <MediaRegistrationConsent v-if="!bridge.showConsent.value && !showIdentityPicker"
      :request="registrationBridge.request.value" :phase="registrationBridge.phase.value"
      :error="registrationBridge.error.value" @approve="registrationBridge.approve" @resolve="registrationBridge.approveResolution" @cancel="registrationBridge.cancel" />
    <NostrSignConsent
      :show="bridge.showConsent.value"
      :app-name="bridge.consentRequest.value?.appName ?? appName"
      :method="bridge.consentRequest.value?.method ?? ''"
      :identity-label="bridge.consentRequest.value?.identityLabel"
      :origin="bridge.consentRequest.value?.origin"
      :signer-label="bridge.consentRequest.value?.signerLabel"
      :event-kind="bridge.consentRequest.value?.eventKind"
      :content="bridge.consentRequest.value?.content"
      :phase="bridge.consentPhase.value"
      :error="bridge.consentError.value"
      @approve="bridge.approveConsent"
      @deny="bridge.denyConsent"
    />
  </main>
</template>

<script setup lang="ts">
import { nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import NostrIdentityPicker from '@/components/NostrIdentityPicker.vue'
import NostrSignConsent from '@/components/NostrSignConsent.vue'
import MediaRegistrationConsent from '@/components/MediaRegistrationConsent.vue'
import RentalPurchaseConsent from '@/components/RentalPurchaseConsent.vue'
import FreshAuthorizationModal from '@/components/FreshAuthorizationModal.vue'
import { useMediaRegistrationBridge } from '@/composables/useMediaRegistrationBridge'
import { useRentalPurchaseBridge } from '@/composables/useRentalPurchaseBridge'
import { useNostrBridge } from '@/views/appSession/useNostrBridge'
import type { SelectedIdentity } from '@/views/appSession/useAppIdentity'

const appId = ref('')
const appName = ref('App')
const appOrigin = ref('')
const showIdentityPicker = ref(false)
const queuedRequests: MessageEvent[] = []
let hideTimer: ReturnType<typeof setTimeout> | null = null
const nativeMode = new URLSearchParams(window.location.search).get('native') === '1'
const nativeHost = nativeMode
  ? (window as Window & { ArchipelagoSignerHost?: { postMessage: (message: string) => void; onmessage?: (event: { data: string }) => void } }).ArchipelagoSignerHost
  : undefined
let nativeSession = ''
let nativeInitSeen = false
let nativeCancelled = false

// The existing bridges require a MessageEvent source. In native mode this
// source is a local adapter whose only output is the origin-scoped Android
// transport. It never exposes the node-origin broker DOM to the app.
const nativeFrameWindow = {
  postMessage(message: Record<string, unknown>, targetOrigin: string) {
    if (!nativeHost || !nativeSession || nativeCancelled || targetOrigin !== appOrigin.value) return
    nativeHost.postMessage(JSON.stringify(message))
  },
} as unknown as Window
const brokerFrameWindow = () => nativeMode ? nativeFrameWindow : window.parent

function nativePost(message: Record<string, unknown>) {
  nativeHost?.postMessage(JSON.stringify(message))
}

function nativeAppOriginMatches(appIdValue: string, origin: string): boolean {
  const ports: Record<string, string> = {
    indeedhub: '7778', blossom: '8191', 'archipelago-source': '8337',
    gashboard: '1337', podsteadr: '8095', kithmoot: '8189',
  }
  try {
    const url = new URL(origin)
    return !!ports[appIdValue] && url.origin === origin && url.port === ports[appIdValue]
      && !url.username && !url.password && isSameNodeAppOrigin(origin)
  } catch { return false }
}

function getStoredIdentity(): SelectedIdentity | null {
  if (!appId.value) return null
  try {
    const raw = localStorage.getItem(`archipelago_app_identity_${appId.value}`)
    return raw ? JSON.parse(raw) as SelectedIdentity : null
  } catch {
    return null
  }
}

function storeIdentity(identity: SelectedIdentity) {
  try { localStorage.setItem(`archipelago_app_identity_${appId.value}`, JSON.stringify(identity)) } catch {}
}

function clearStoredIdentity() {
  if (!appId.value) return
  try { localStorage.removeItem(`archipelago_app_identity_${appId.value}`) } catch {}
}

function parentPost(message: Record<string, unknown>) {
  if (nativeMode) { nativePost(message); return }
  window.parent.postMessage(message, appOrigin.value || '*')
}

function showSigner() {
  if (hideTimer !== null) {
    clearTimeout(hideTimer)
    hideTimer = null
  }
  parentPost({ type: 'archipelago:signer-show' })
}

function hideSigner(delay = 0) {
  if (hideTimer !== null) clearTimeout(hideTimer)
  const hide = () => {
    hideTimer = null
    if (!showIdentityPicker.value && !bridge.showConsent.value && !registrationBridge.request.value && !rentalBridge.request.value) {
      parentPost({ type: 'archipelago:signer-hide' })
    }
  }
  if (delay > 0) hideTimer = setTimeout(hide, delay)
  else hide()
}

function sendIdentity(identity: SelectedIdentity) {
  // The picker emits a Vue reactive object. Browser postMessage cannot clone
  // that proxy: sending it closes the picker, then throws before the broker
  // can hide, leaving a blank full-screen surface. Send public scalar fields
  // explicitly, also keeping any unrelated identity metadata out of the app.
  const publicIdentity: SelectedIdentity = {
    id: identity.id,
    name: identity.name,
    did: identity.did,
    pubkey: identity.pubkey,
    nostr_pubkey: identity.nostr_pubkey,
    nostr_npub: identity.nostr_npub,
    origin: identity.origin,
  }
  parentPost({ type: 'archipelago:signer-identity', identity: publicIdentity })
}

const registrationBridge = useMediaRegistrationBridge({
  consentBusy: (): boolean => rentalBridge.isBusy(),
  appId: () => appId.value, appUrl: () => appOrigin.value, frameWindow: brokerFrameWindow,
})
const rentalBridge = useRentalPurchaseBridge({
  consentBusy: (): boolean => bridge.showConsent.value || showIdentityPicker.value || registrationBridge.isBusy(),
  appId: () => appId.value, appUrl: () => appOrigin.value, frameWindow: brokerFrameWindow,
})
watch(rentalBridge.filmRequest, request => { if (request) showSigner(); else hideSigner() })
watch(rentalBridge.request, request => { if (request) showSigner(); else hideSigner() })
watch(registrationBridge.request, request => { if (request) showSigner(); else hideSigner() })
watch([appId, appOrigin], () => { registrationBridge.cancel(); rentalBridge.cancel() }, { flush: 'sync' })
const bridge = useNostrBridge(getStoredIdentity, {
  appId: () => appId.value,
  appName: () => appName.value,
  appUrl: () => appOrigin.value,
  frameWindow: brokerFrameWindow,
})

// Keep the app-side broker frame hidden for silent/remembered requests. It is
// a full-viewport iframe in tabs and Companion WebViews, so showing it for
// every background getPublicKey/getRelays call produces a visible flash even
// when no consent card opens. Reveal it only when there is actually something
// for the user to review, and keep it visible through signing/result.
watch(bridge.showConsent, (show) => {
  if (show) showSigner()
  else if (!showIdentityPicker.value) hideSigner()
})

function isSameNodeAppOrigin(origin: string): boolean {
  try {
    const candidate = new URL(origin)
    return (candidate.protocol === 'http:' || candidate.protocol === 'https:')
      && candidate.hostname === window.location.hostname
  } catch {
    return false
  }
}

async function onIdentitySelected(identity: SelectedIdentity) {
  storeIdentity(identity)
  showIdentityPicker.value = false
  sendIdentity(identity)
  const requests = queuedRequests.splice(0)
  if (requests.length) {
    await nextTick()
    for (const request of requests) await handleRequest(request)
  } else {
    // The host app normally follows the selected identity with getPublicKey
    // and signEvent. Keep one continuous signer surface through that chain so
    // the picker does not disappear and immediately flash back as consent.
    hideSigner(400)
  }
}

async function handleRequest(event: MessageEvent) {
  if (hideTimer !== null) {
    clearTimeout(hideTimer)
    hideTimer = null
  }
  await bridge.handleNostrRequest(event)
  // getRelays and remembered approvals complete without opening the consent
  // card. Do not leave the otherwise-transparent broker intercepting the app.
  if (!bridge.showConsent.value && !showIdentityPicker.value) {
    hideSigner()
  }
}

function cancelIdentitySelection() {
  showIdentityPicker.value = false
  const requests = queuedRequests.splice(0)
  for (const request of requests) {
    const id = (request.data as { id?: unknown } | null)?.id
    if (nativeMode) nativeFrameWindow.postMessage({ type: 'nostr-response', id, error: 'Identity selection cancelled' }, request.origin)
    else window.parent.postMessage({ type: 'nostr-response', id, error: 'Identity selection cancelled' }, request.origin)
  }
  parentPost({ type: 'archipelago:signer-identity-cancelled' })
  hideSigner()
}

function onMessage(event: MessageEvent) {
  if (nativeMode) return
  if (event.source !== window.parent) return
  const data = event.data as Record<string, unknown> | null
  if (!data) return

  if (data.type === 'archipelago:signer-init') {
    const id = typeof data.appId === 'string' ? data.appId : ''
    const name = typeof data.appName === 'string' ? data.appName : 'App'
    if (!/^[a-z0-9][a-z0-9._-]{0,63}$/.test(id) || !isSameNodeAppOrigin(event.origin)) return
    appId.value = id
    appName.value = name.slice(0, 120)
    appOrigin.value = event.origin
    const stored = getStoredIdentity()
    if (stored) {
      sendIdentity(stored)
      hideSigner(400)
    } else if (id !== 'indeedhub') {
      // IndeeHub asks for a choice after its intro. INIT only binds this
      // broker so the picker cannot obscure the launch cover.
      showIdentityPicker.value = true
      showSigner()
    }
    return
  }

  if (data.type === 'archipelago:signer-select-identity' && appId.value && event.origin === appOrigin.value) {
    showIdentityPicker.value = true
    showSigner()
    return
  }

  if (data.type === 'archipelago:signer-clear-session' && appId.value && event.origin === appOrigin.value) {
    clearStoredIdentity()
    queuedRequests.splice(0)
    showIdentityPicker.value = false
    bridge.cancelPending()
    registrationBridge.cancel()
    rentalBridge.cancel()
    hideSigner()
    return
  }

  if (data.type === 'archipelago-rental-request' && appId.value && event.origin === appOrigin.value) {
    void rentalBridge.handle(event); return
  }
  if (data.type === 'archipelago-media-registration-request' && appId.value && event.origin === appOrigin.value) {
    void registrationBridge.handle(event)
    return
  }
  if (data.type !== 'nostr-request' || !appId.value || event.origin !== appOrigin.value) return
  if (!getStoredIdentity()) {
    queuedRequests.push(event)
    showIdentityPicker.value = true
    showSigner()
    return
  }
  void handleRequest(event)
}

function onNativeMessage(event: { data: string }) {
  if (!nativeMode || !nativeHost || nativeCancelled || typeof event.data !== 'string' || event.data.length > 131072) return
  let data: Record<string, unknown>
  try { data = JSON.parse(event.data) as Record<string, unknown> } catch { return }
  if (!data || typeof data !== 'object' || Array.isArray(data)) return
  if (data.type === 'archipelago:signer-init') {
    const id = typeof data.appId === 'string' ? data.appId : ''
    const origin = typeof data.appOrigin === 'string' ? data.appOrigin : ''
    const session = typeof data.session === 'string' ? data.session : ''
    if (nativeInitSeen || !nativeAppOriginMatches(id, origin) || !/^[A-Za-z0-9_-]{16,128}$/.test(session)) return
    nativeInitSeen = true
    nativeSession = session
    appId.value = id
    appName.value = (typeof data.appName === 'string' ? data.appName : 'App').slice(0, 120)
    appOrigin.value = origin
    nativePost({ type: 'archipelago:signer-initialized', session })
    // Native requests are queued until this ACK. An explicit Choose identity
    // can already be first in that queue; sending a remembered identity here
    // would resolve it before the picker is shown, and the delayed hide could
    // tear down the broker after the chooser opens. INIT only binds authority.
    return
  }
  if (!nativeSession || !nativeInitSeen) return
  if (data.type === 'archipelago:signer-cancel') {
    if (data.session !== nativeSession) return
    if (showIdentityPicker.value) cancelIdentitySelection()
    queuedRequests.splice(0)
    bridge.cancelPending()
    registrationBridge.cancel()
    rentalBridge.cancel()
    showIdentityPicker.value = false
    hideSigner()
    nativeCancelled = true
    return
  }
  if (!['archipelago:signer-select-identity', 'archipelago:signer-clear-session',
    'archipelago-rental-request', 'archipelago-media-registration-request', 'nostr-request'].includes(String(data.type))) return
  const synthetic = { data, origin: appOrigin.value, source: nativeFrameWindow } as MessageEvent
  // The native listener already verified exact app origin, main frame, current
  // URL and navigation generation. Reuse the canonical consent and RPC paths.
  if (data.type === 'archipelago:signer-select-identity') { showIdentityPicker.value = true; showSigner(); return }
  if (data.type === 'archipelago:signer-clear-session') {
    clearStoredIdentity(); queuedRequests.splice(0); showIdentityPicker.value = false
    bridge.cancelPending(); registrationBridge.cancel(); rentalBridge.cancel(); hideSigner(); return
  }
  if (data.type === 'archipelago-rental-request') { void rentalBridge.handle(synthetic); return }
  if (data.type === 'archipelago-media-registration-request') { void registrationBridge.handle(synthetic); return }
  if (!getStoredIdentity()) { queuedRequests.push(synthetic); showIdentityPicker.value = true; showSigner(); return }
  void handleRequest(synthetic)
}

onMounted(() => {
  // This route is rendered inside a full-viewport broker iframe. The global
  // dashboard stylesheet gives body a solid black canvas and animated
  // compositor layers; Android WebView can retain that last iframe surface
  // for a frame (or indefinitely) after the picker closes. Keep the broker's
  // document genuinely transparent so even a stale surface cannot cover the
  // app beneath it.
  document.documentElement.classList.add('nostr-signer-route')
  document.body.classList.add('nostr-signer-route')
  if (nativeMode) {
    if (nativeHost) {
      nativeHost.onmessage = onNativeMessage
      nativePost({ type: 'archipelago:signer-ready' })
    }
  } else {
    window.addEventListener('message', onMessage)
    window.parent.postMessage({ type: 'archipelago:signer-ready' }, '*')
  }
})
onBeforeUnmount(() => {
  registrationBridge.dispose(); rentalBridge.dispose()
  if (hideTimer !== null) clearTimeout(hideTimer)
  if (nativeMode) {
    nativeCancelled = true
    if (nativeHost) nativeHost.onmessage = undefined
  } else window.removeEventListener('message', onMessage)
  document.documentElement.classList.remove('nostr-signer-route')
  document.body.classList.remove('nostr-signer-route')
})
</script>

<style>
html.nostr-signer-route,
html.nostr-signer-route body,
html.nostr-signer-route #app {
  background: transparent !important;
}

html.nostr-signer-route body::before,
html.nostr-signer-route body::after,
html.nostr-signer-route::before {
  content: none !important;
  animation: none !important;
  backdrop-filter: none !important;
  -webkit-backdrop-filter: none !important;
}
</style>
