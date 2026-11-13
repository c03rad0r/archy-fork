import { shallowRef } from 'vue'

// Keep this list aligned with the backend's reauth::protected contract. It also
// disables transport retries when the operator has turned funds reauth off.
export const protectedOperationLabels: Record<string, string> = {
  'identity.sign': 'Sign a message',
  'identity.nostr-sign': 'Sign a Nostr event',
  'node.nostr-sign': 'Sign a Nostr event',
  'identity.issue-credential': 'Issue a credential',
  'identity.create-presentation': 'Create a credential presentation',
  'identity.publish-profile': 'Publish an identity profile',
  'identity.create-dht-did': 'Publish an identity',
  'identity.refresh-dht-did': 'Refresh an identity',
  'identity.export-keys': 'Export identity keys',
  'lnd.export-channel-backup': 'Export a channel backup',
  'backup.create': 'Create a backup',
  'backup.to-usb': 'Save a backup to USB',
  'backup.upload-s3': 'Upload a backup',
  'auth.session-policy.set': 'Change session security settings',
  'auth.createDeviceToken': 'Authorize a device',
  'auth.signer.enrol.start': 'Enable a login signer',
  'auth.signer.remove': 'Remove a login signer',
  'package.credentials-authorize': 'Show application credentials',
  'security.rotate-secrets': 'Replace application secrets',
  'security.rotate-app-admin': 'Replace an application administrator password',
  'lnd.finalize-psbt': 'Sign a Bitcoin transaction',
  'lnd.sendcoins': 'Send Bitcoin',
  'lnd.payinvoice': 'Pay a Lightning invoice',
  'lnd.openchannel': 'Open a Lightning channel',
  'lnd.closechannel': 'Close a Lightning channel',
  'lnd.create-psbt': 'Prepare a Bitcoin transaction',
  'lnd.create-raw-tx': 'Create a Bitcoin transaction',
  'lnd.bump-submit': 'Increase a transaction fee',
  'wallet.ecash-send': 'Send ecash',
  'wallet.ecash-melt': 'Pay with ecash',
  'wallet.ecash-melt-confirm': 'Confirm an ecash payment',
  'wallet.fedimint-send': 'Send from a federation wallet',
  'wallet.ark-send': 'Send from an Ark wallet',
  'wallet.ark-board': 'Move Bitcoin into an Ark wallet',
  'wallet.ark-offboard': 'Withdraw from an Ark wallet',
  'streaming.pay': 'Pay for streaming',
  'streaming.prepare-payment': 'Prepare a streaming payment',
  'content.download-peer-paid': 'Pay for a file',
  'content.rental-purchase': 'Purchase a rental',
  'content.native-rental-checkout': 'Purchase a rental',
  'content.onchain-pay': 'Pay for content with Bitcoin',
  'content.invoice-pay': 'Pay a content invoice',
  'content.invoice-retry-native': 'Retry a content payment',
  'content.purchase': 'Purchase content',
}

export type FreshAuthorizationScope = symbol
export const createFreshAuthorizationScope = (): FreshAuthorizationScope => Symbol('app-payment-authorization')

interface AuthorizationRequest {
  scope?: FreshAuthorizationScope
  method: string
  params: Readonly<Record<string, unknown>>
  signal?: AbortSignal
  authorize: (password: string, code: string, signal: AbortSignal) => Promise<string>
}

interface AuthorizationView {
  requestId: symbol
  scope?: FreshAuthorizationScope
  title: string
  details: { label: string; value: string }[]
  busy: boolean
  error: string
}

interface Pending {
  id: symbol
  request: AuthorizationRequest
  controller: AbortController
  resolve: (token: string) => void
  reject: (error: Error) => void
  onAbort: () => void
}

export const freshAuthorizationState = shallowRef<AuthorizationView | null>(null)
let pending: Pending | null = null
const mounted = new Map<FreshAuthorizationScope | undefined, { count: number }>()

// Only display explicit, public operation identifiers; never render arbitrary
// params (which can include keys, passwords, credentials, or private messages).
function details(params: Readonly<Record<string, unknown>>): AuthorizationView['details'] {
  const fields: [string, string][] = [
    ['amount', 'Amount'], ['amount_sat', 'Amount (sats)'], ['amount_sats', 'Amount (sats)'],
    ['sats', 'Amount (sats)'], ['addr', 'Address'], ['address', 'Address'],
    ['id', 'Item'], ['app_id', 'Application'], ['name', 'Name'], ['peer_id', 'Peer'],
  ]
  return fields.flatMap(([key, label]) => {
    const value = params[key]
    if (typeof value !== 'string' && typeof value !== 'number') return []
    return [{ label, value: String(value).slice(0, 180) }]
  })
}

export function registerFreshAuthorizationUI(scope?: FreshAuthorizationScope): () => void {
  const lease = mounted.get(scope) ?? { count: 0 }
  lease.count++
  mounted.set(scope, lease)
  let registered = true
  return () => {
    if (!registered) return
    registered = false
    if (--lease.count === 0) {
      mounted.delete(scope)
      cancelFreshAuthorizationForScope(scope)
    }
  }
}
export function freshAuthorizationScopeLease(scope?: FreshAuthorizationScope): object | undefined {
  return mounted.get(scope)
}
export function cancelFreshAuthorizationForScope(scope?: FreshAuthorizationScope) {
  if (pending?.request.scope === scope) cancelFreshAuthorization()
}

export function requestFreshAuthorization(request: AuthorizationRequest): Promise<string> {
  if (!freshAuthorizationScopeLease(request.scope)) return Promise.reject(new Error('Open the dashboard to authorize this operation'))
  if (request.signal?.aborted) return Promise.reject(new Error('Authorization cancelled'))
  if (pending) return Promise.reject(new Error('Finish or cancel the current authorization first'))
  return new Promise((resolve, reject) => {
    const onAbort = () => cancelFreshAuthorization()
    const id = Symbol('authorization-request')
    pending = { id, request, controller: new AbortController(), resolve, reject, onAbort }
    request.signal?.addEventListener('abort', onAbort, { once: true })
    freshAuthorizationState.value = {
      requestId: id, scope: request.scope,
      title: protectedOperationLabels[request.method] ?? 'Authorize operation',
      details: details(request.params), busy: false, error: '',
    }
  })
}

function clear(current: Pending) {
  current.request.signal?.removeEventListener('abort', current.onAbort)
  pending = null
  freshAuthorizationState.value = null
}

export function cancelFreshAuthorization() {
  if (!pending) return
  const current = pending
  clear(current)
  current.controller.abort()
  current.reject(new Error('Authorization cancelled'))
}

export async function submitFreshAuthorization(password: string, code: string, requestId: symbol, scope?: FreshAuthorizationScope): Promise<void> {
  const current = pending
  const view = freshAuthorizationState.value
  if (!current || !view || view.busy || current.id !== requestId || current.request.scope !== scope) return
  freshAuthorizationState.value = { ...view, busy: true, error: '' }
  try {
    const token = await current.request.authorize(password, code, current.controller.signal)
    // Closing, navigating, or aborting while proof was in flight is final.
    if (pending !== current) return
    clear(current)
    current.resolve(token)
  } catch (error) {
    if (pending !== current) return
    freshAuthorizationState.value = {
      ...view, busy: false,
      error: error instanceof Error ? error.message : 'Authorization failed',
    }
  }
}
