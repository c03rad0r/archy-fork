/** Composable for managing app identity selection and NIP-07 identity injection */

import { onBeforeUnmount, watch, type Ref } from 'vue'
import { appIdentityTargetOrigin, freshAppLoginChallenge } from '@/api/appLoginProof'
import { rpcClient } from '@/api/rpc-client'
import { IS_DEMO } from '@/composables/useDemoIntro'

const IDENTITY_KEY = 'archipelago_app_identity_'

export interface SelectedIdentity {
  id: string
  name: string
  did: string
  pubkey: string
  nostr_pubkey?: string
  nostr_npub?: string
  /** 'linked' when the key lives on a remote signer. Absent on older stored picks. */
  origin?: 'local' | 'linked'
}

function isIdentityAwareApp(id: string): boolean {
  return id === 'indeedhub' || id === 'nostrudel' || id === 'archipelago-source'
}

// These apps use the copied NIP-07 provider. Its explicit picker request needs
// only the selected public key; the server's signed app-login proof is reserved
// for the identity-aware apps above. Keep their launch-time picker policy apart.
function usesCopiedNostrProvider(id: string): boolean {
  return id === 'blossom' || id === 'gashboard' || id === 'podsteadr' || id === 'kithmoot'
}

export function useAppIdentity(
  appId: Ref<string>,
  iframeRef: Ref<HTMLIFrameElement | null>,
  showIdentityPicker: Ref<boolean>,
) {
  let epoch = 0
  watch([appId, iframeRef], () => { epoch++ }, { flush: 'sync' })
  onBeforeUnmount(() => { epoch++ })

  function getStoredIdentity(): SelectedIdentity | null {
    try {
      const stored = localStorage.getItem(IDENTITY_KEY + appId.value)
      return stored ? JSON.parse(stored) as SelectedIdentity : null
    } catch { return null }
  }

  function storeIdentity(identity: SelectedIdentity) {
    try { localStorage.setItem(IDENTITY_KEY + appId.value, JSON.stringify(identity)) } catch {}
  }

  /** Forget only this app's automatic identity choice. Saved node identities
   * and their keys remain intact for a later explicit sign-in. */
  function clearRememberedIdentity() {
    epoch++
    try { localStorage.removeItem(IDENTITY_KEY + appId.value) } catch {}
    showIdentityPicker.value = false
  }

  async function sendIdentity(identity: SelectedIdentity) {
    try {
      if (!isIdentityAwareApp(appId.value) && !usesCopiedNostrProvider(appId.value)) return
      const app = appId.value, frame = iframeRef.value, target = frame?.contentWindow, generation = ++epoch
      if (!target || !frame) return
      const source = frame.src, targetOrigin = appIdentityTargetOrigin(frame)
      if (!targetOrigin) return
      if (usesCopiedNostrProvider(app)) {
        if (generation !== epoch || appId.value !== app || iframeRef.value !== frame || frame.contentWindow !== target || frame.src !== source) return
        if (typeof identity.nostr_pubkey !== 'string' || !/^[0-9a-f]{64}$/.test(identity.nostr_pubkey)) return
        target.postMessage({ type: 'archipelago:identity', nostr_pubkey: identity.nostr_pubkey, display_name: identity.name }, targetOrigin)
        return
      }
      const proof = await rpcClient.call<{ app_id: string; did: string; challenge: string; signature: string }>({ method: 'identity.app-login', params: { id: identity.id, app_id: app } })
      if (generation !== epoch || appId.value !== app || iframeRef.value !== frame || frame?.contentWindow !== target || frame.src !== source || proof.app_id !== app || proof.did !== identity.did || typeof proof.signature !== 'string' || !proof.signature || !freshAppLoginChallenge(proof.challenge)) return
      const { challenge, signature } = proof
      target.postMessage({
        type: 'archipelago:identity', did: identity.did, name: identity.name,
        pubkey: identity.pubkey, nostr_pubkey: identity.nostr_pubkey || null,
        nostr_npub: identity.nostr_npub || null, challenge, signature
      }, targetOrigin)
    } catch {}
  }

  function onIdentitySelected(identity: SelectedIdentity) {
    showIdentityPicker.value = false
    storeIdentity(identity)
    sendIdentity(identity)
  }

  /** Called on iframe load to inject identity if the app supports it */
  function onIframeLoadIdentity() {
    epoch++
    // Public demo: never interrupt the visitor with the identity picker —
    // the embedded IndeeHub is already signed in via the seeded throwaway
    // demo account (see docker/indee-demo-signin.js). Real-node behavior is
    // untouched (IS_DEMO is compile-time false there).
    if (IS_DEMO) return
    if (isIdentityAwareApp(appId.value)) {
      const stored = getStoredIdentity()
      if (stored) sendIdentity(stored)
      // IndeeHub owns a full-screen launch intro. Its app explicitly requests
      // the chooser after that cover leaves; opening it on iframe load would
      // display the node picker over the animation.
      else if (appId.value !== 'indeedhub') showIdentityPicker.value = true
    }
  }

  /** Handle identity request messages from iframe */
  function handleIdentityRequest(force = false) {
    if (!isIdentityAwareApp(appId.value) && !usesCopiedNostrProvider(appId.value)) return
    epoch++
    if (IS_DEMO) return
    const stored = getStoredIdentity()
    if (stored && !force) sendIdentity(stored)
    else showIdentityPicker.value = true
  }

  function cancelIdentitySelection() {
    epoch++
    showIdentityPicker.value = false
    iframeRef.value?.contentWindow?.postMessage({ type: 'archipelago:identity-cancelled' }, '*')
  }

  return {
    getStoredIdentity,
    sendIdentity,
    onIdentitySelected,
    onIframeLoadIdentity,
    handleIdentityRequest,
    clearRememberedIdentity,
    cancelIdentitySelection,
  }
}
