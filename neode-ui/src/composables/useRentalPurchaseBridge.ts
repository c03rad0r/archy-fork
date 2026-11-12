import { useFilmBridge } from './useFilmBridge'
import { ref, shallowRef } from 'vue'
import { validCashuIdentity } from './peerCashuPurchase'
import { rpcClient } from '@/api/rpc-client'
import { createFreshAuthorizationScope, cancelFreshAuthorizationForScope } from '@/services/freshAuthorization'
import { installedOriginMatches } from './useMediaRegistrationBridge'
import { checkedRentalOffer, type RentalOffer } from './signedRentalOffer'
export type { RentalOffer } from './signedRentalOffer'
/** Producer/provider failures must not become a wallet-configuration oracle in
 * either the native consent surface or the app response. Keep detailed errors
 * on their existing authorized backend diagnostic path, not in customer UI.
 */
async function callRentalRpc<T>(options: Parameters<typeof rpcClient.call>[0]): Promise<T> {
  try { return await rpcClient.call<T>(options) }
  catch {
    const message = options.method === 'media.registration.context'
      ? 'This app connection could not be verified. Reopen the app from your node dashboard.'
      : options.method === 'content.cancel-purchase'
        ? 'Cancellation has not been confirmed. Recover the original purchase before trying another payment.'
        : options.method.startsWith('content.playback-')
          ? 'Playback could not be verified. Recover the original purchase; no new payment is needed.'
          : 'The purchase outcome could not be confirmed. Recover the original attempt; do not switch methods or assume payment failed.'
    throw new Error(message)
  }
}
interface FrameContext { appId: () => string; appUrl: () => string; frameWindow: () => Window | null; consentBusy?: () => boolean }
type RentalMethod = 'cashu' | 'lightning' | 'external-lightning' | 'external-cashu' | 'onchain' | 'external-onchain'
const signedRail = (method: RentalMethod) => method === 'external-onchain' ? 'onchain' : method === 'external-lightning' ? 'lightning' : method === 'external-cashu' ? 'cashu' : method
interface Quote { approval_sent?: boolean; expired?: boolean; saved_original?: boolean; redemption_fee_sats?: number; payment_origin?: 'node'|'external'; invoice?: string; price_sats?: number; address?: string; network_fee_sats?: number; rail?: 'cashu' | 'lightning' | 'onchain'; fee_limit_sats?: number; payee?: string; network: string; mint_url: string; state: string; operation_id: string; envelope_sha256: string; wallet_debit_sats: number; gross_token_sats: number; seller_net_sats: number; expires_at: number | null; seller_onion: string }
interface Pending { source: Window; origin: string; id: string; offer: RentalOffer; renewExpired: boolean; quote?: Quote; approvedOperation?: string }
type PlaybackAction = 'status' | 'prepare' | 'start'
interface PlaybackBinding { duration?: number; startedAt?: number; expiresAt?: number }
const readyPattern = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/
const positiveInteger = (value: unknown): value is number => Number.isSafeInteger(value) && (value as number) > 0
function validatePlayback(raw: unknown, action: PlaybackAction, handle: string, original: PlaybackBinding): { result: Record<string, unknown>; binding: PlaybackBinding } {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) throw new Error('Invalid playback response.')
  const data = raw as Record<string, unknown>, binding = { ...original }
  const failure = () => { throw new Error('Playback state or original viewing window changed. Recover this purchase without paying again.') }
  const expires = data.expires_at
  if (!(expires === null || positiveInteger(expires))) return failure()
  if (binding.expiresAt !== undefined && expires !== binding.expiresAt) return failure()
  if (positiveInteger(expires)) binding.expiresAt = expires
  if (action === 'status') {
    if ('playback_url' in data) return failure()
    return { result: { expires_at: expires }, binding }
  }
  const state = data.state
  if (state !== 'started' && 'playback_url' in data) return failure()
  if (state === 'unavailable' && action === 'prepare') return { result: {state, expires_at: expires}, binding }
  const start = data.started_at
  if (!((start === null && expires === null) || (positiveInteger(start) && positiveInteger(expires) && expires > start))) return failure()
  if (binding.startedAt !== undefined && start !== binding.startedAt) return failure()
  if (positiveInteger(start)) binding.startedAt = start
  if (state === 'preparing' || state === 'ready') {
    if (action !== 'prepare' || !positiveInteger(data.viewing_seconds)) return failure()
    if (binding.duration !== undefined && data.viewing_seconds !== binding.duration) return failure()
    binding.duration = data.viewing_seconds
    if (positiveInteger(start) && expires !== start + binding.duration) return failure()
    const base = {state, viewing_seconds: binding.duration, started_at: start, expires_at: expires}
    if (state === 'preparing') {
      if (!positiveInteger(data.total_bytes) || !Number.isSafeInteger(data.completed_bytes) || (data.completed_bytes as number) < 0 || (data.completed_bytes as number) > data.total_bytes) return failure()
      return { result: {...base,completed_bytes:data.completed_bytes,total_bytes:data.total_bytes}, binding }
    }
    if (data.handle !== handle || typeof data.ready_id !== 'string' || !readyPattern.test(data.ready_id)) return failure()
    return { result: {...base,handle,ready_id:data.ready_id}, binding }
  }
  if (!positiveInteger(start) || !positiveInteger(expires) || (binding.duration !== undefined && expires !== start + binding.duration)) return failure()
  if (state === 'expired') return { result: {state,started_at:start,expires_at:expires}, binding }
  if (state !== 'started' || action !== 'start' || data.playback_url !== `/api/rental-playback/${handle}`) return failure()
  return { result: {state,started_at:start,expires_at:expires,playback_url:new URL(data.playback_url as string,window.location.origin).href}, binding }
}
export function supportsRentalPlaybackOrigin(appOrigin: string, dashboardOrigin: string): boolean {
  try {
    const app = new URL(appOrigin), dashboard = new URL(dashboardOrigin)
    // Host-only SameSite=Lax owner cookies support same-host app ports, but
    // not an app on a separate onion/domain or a mixed-scheme frame.
    return ['http:', 'https:'].includes(app.protocol) && app.protocol === dashboard.protocol
      && app.hostname === dashboard.hostname
  } catch { return false }
}
export function useRentalPurchaseBridge(context: FrameContext) {
  const authorizationScope = createFreshAuthorizationScope()
  let authorizationController = new AbortController()
  const rentalRpc = <T>(options: Parameters<typeof rpcClient.call>[0]) => callRentalRpc<T>({
    ...options, authorizationScope, signal: authorizationController.signal,
  })
  const request = shallowRef<RentalOffer | null>(null), quote = shallowRef<Quote | null>(null)
  const phase = ref<'review' | 'loading' | 'preparing' | 'confirm' | 'paying' | 'external'>('review'), error = ref('')
  const progress = ref('')
  const paymentMethod = ref<RentalMethod>('cashu'), feeLimit = ref('')
  const selectionLocked = ref(false)
  const externalCheckRequested = ref(false)
  const externalCheckInFlight = ref(false)
  let externalPaymentDeclared = false
  function selectMethod(value: RentalMethod) {
    if (!selectionLocked.value && phase.value === 'review' && pending?.offer.terms.paymentMethods.includes(signedRail(value))) {
      paymentMethod.value = value; quote.value = null; pending.quote = undefined; externalToken = ''
    }
  }
  function changeExternalMethod() {
    if (!pending || pending.approvedOperation || externalCheckInFlight.value || phase.value !== 'external' || pending.quote?.saved_original
      || !paymentMethod.value.startsWith('external-')
      || quote.value?.state !== 'external_payment_required' || quote.value.payment_origin !== 'external') return
    if (paymentPoll) clearTimeout(paymentPoll)
    paymentPoll = undefined
    externalCheckRequested.value = false
    // The original receive request remains in its owner-node journal. Only
    // this modal selection changes; returning to that rail recovers its ID.
    quote.value = null
    pending.quote = undefined
    phase.value = 'review'
    selectionLocked.value = false
    error.value = ''
    progress.value = ''
  }
  function setFeeLimit(value: string) { if (phase.value === 'review' && (!selectionLocked.value || paymentMethod.value === 'onchain' && !pending?.quote)) feeLimit.value = value }
  const playbackBindings = new Map<string, PlaybackBinding>()
  const originalStates = new Map<string,string>()
  const originalPayments = new Map<string, {method:RentalMethod;feeLimit?:number;settledOperation?:string;recoveryOperation?:string}>()
  // A publication can have several settled rentals. Keep seller inspections
  // separate until every saved settled operation has been checked; the last
  // response may belong to an older, expired rental.
  const savedSettledIds = new Map<string, Set<string>>()
  const savedInspections = new Map<string, Map<string, {state:string; payment?:{method:RentalMethod;feeLimit?:number;settledOperation?:string;recoveryOperation?:string}}>>()
  const inspectionEpoch = new Map<string, number>()
  let externalToken = ''
  let stopWait: (() => void) | undefined
  let paymentPoll: ReturnType<typeof setTimeout> | undefined
  let quoteExpiryTimer: ReturnType<typeof setTimeout> | undefined
  const quoteExpired = (value: Quote) => value.expires_at !== null && value.expires_at * 1000 <= Date.now()
  function keepCashuQuote(item: Pending, value: Quote) {
    if (quoteExpiryTimer) clearTimeout(quoteExpiryTimer)
    const saved = { ...value, expired: quoteExpired(value) }
    item.quote = saved; quote.value = saved
    if (!saved.expired && saved.expires_at !== null) {
      quoteExpiryTimer = setTimeout(() => {
        quoteExpiryTimer = undefined
        if (!current(item) || item.quote?.operation_id !== saved.operation_id || item.approvedOperation) return
        item.quote = { ...item.quote, expired: true }
        quote.value = item.quote
      }, Math.max(0, Math.min(2_147_483_647, saved.expires_at * 1000 - Date.now())))
    }
  }
  function observeOriginalPayment(item: Pending, paymentAlreadySent = false) {
    if (paymentPoll) clearTimeout(paymentPoll)
    if (!externalCheckRequested.value && !paymentAlreadySent) return
    paymentPoll = setTimeout(() => {
      paymentPoll = undefined
      if (current(item) && phase.value === 'external' && !externalCheckInFlight.value) {
        externalCheckInFlight.value = true
        void run(false).finally(() => { externalCheckInFlight.value = false })
      }
    }, 3000)
  }
  function checkExternalPayment() {
    if (!pending || !current(pending) || phase.value !== 'external' || pending.quote?.saved_original
      || !paymentMethod.value.startsWith('external-')
      || quote.value?.state !== 'external_payment_required' || quote.value.payment_origin !== 'external'
      || externalCheckInFlight.value) return
    externalCheckRequested.value = true
    externalPaymentDeclared = true
    externalCheckInFlight.value = true
    void run(false).finally(() => { externalCheckInFlight.value = false })
  }
  let pending: Pending | null = null, disposed = false, generation = 0
  const film = useFilmBridge(context, () => pending !== null)
  const frameOrigin = () => { try { return new URL(context.appUrl(), window.location.origin).origin } catch { return '' } }
  const current = (item: Pending) => !disposed && pending === item && context.appId() === 'indeedhub'
    && context.frameWindow() === item.source && frameOrigin() === item.origin
  function reply(item: Pending, result?: unknown, failure?: string) {
    if (current(item)) item.source.postMessage({ type: 'archipelago-rental-response', id: item.id,
      ...(failure ? { error: failure } : { result }) }, item.origin)
  }
  function stage(value: string) {
    if (pending && current(pending)) pending.source.postMessage({ type: 'archipelago-rental-progress', id: pending.id, stage: value }, pending.origin)
  }
  function cancel() {
    authorizationController.abort()
    cancelFreshAuthorizationForScope(authorizationScope)
    authorizationController = new AbortController()
    if (paymentPoll) clearTimeout(paymentPoll)
    paymentPoll = undefined
    if (quoteExpiryTimer) clearTimeout(quoteExpiryTimer)
    quoteExpiryTimer = undefined
    externalCheckRequested.value = false
    externalCheckInFlight.value = false
    film.cancel()
    if (pending) reply(pending, undefined, pending.quote?.saved_original
      ? 'Saved payment details closed. The original payment request remains open.'
      : pending.approvedOperation || phase.value === 'paying'
      ? 'Payment may be processing. Reopen this title to recover the same purchase.'
      : phase.value === 'external' && externalPaymentDeclared
      ? 'Rental closed. If you sent a payment, reopen this title to find it.'
      : 'Rental confirmation closed. No new payment was approved.')
    stopWait?.(); stopWait = undefined; progress.value = ''
    generation++
    pending = null; request.value = null; quote.value = null; error.value = ''; phase.value = 'review'
    selectionLocked.value = false; feeLimit.value = ''; externalToken = ''
    externalPaymentDeclared = false
  }
  async function installed(item: Pending) {
    const value = await rentalRpc<{ appId: string; appOrigins: string[] }>({ method: 'media.registration.context', params: {} })
    if (!current(item) || value.appId !== 'indeedhub' || !value.appOrigins.some(origin => installedOriginMatches(item.origin, origin))) throw new Error('The installed app or its frame changed.')
  }
  async function showSavedExternal(item: Pending, operationId: string) {
    const rail = signedRail(paymentMethod.value)
    if (!['lightning', 'onchain'].includes(rail) || !readyPattern.test(operationId)) throw new Error('The saved payment could not be verified.')
    const saved = await rentalRpc<Record<string, unknown>>({
      method: 'content.native-rental-saved-payment',
      params: {publication: item.offer.signedEvent, operation_id: operationId},
      timeout: 30000, maxRetries: 0,
    })
    if (!current(item)) return
    const invoice = saved.invoice, address = saved.address
    const validRequest = rail === 'lightning'
      ? typeof invoice === 'string' && /^ln[a-z0-9]+$/.test(invoice) && invoice.length <= 8192 && address === undefined
      : typeof address === 'string' && /^(bc1|tb1|bcrt1)[a-z0-9]{20,90}$/.test(address) && invoice === undefined
    if (saved.state !== 'external_payment_required' || saved.operation_id !== operationId
      || saved.rail !== rail || saved.payment_origin !== 'external'
      || saved.price_sats !== item.offer.terms.priceSats || saved.expires_at !== null
      || !['mainnet','testnet','regtest','signet','simnet'].includes(String(saved.network))
      || !validRequest) throw new Error('The saved payment details changed. The original request was not replaced.')
    // An inert display value: every checkout, status, method-change and cancel
    // action rejects saved_original. No wallet debit or seller address is supplied.
    const display: Quote = {state:'external_payment_required',saved_original:true,
      operation_id:operationId,rail:rail as 'lightning'|'onchain',payment_origin:'external',
      price_sats:item.offer.terms.priceSats,network:String(saved.network),
      ...(rail === 'lightning' ? {invoice:invoice as string} : {address:address as string}),
      expires_at:null,wallet_debit_sats:0,gross_token_sats:0,seller_net_sats:0,
      envelope_sha256:'',mint_url:'',seller_onion:''}
    item.quote = display;quote.value = display;request.value = item.offer
    phase.value = 'external';selectionLocked.value = true;stage('awaiting-approval')
  }
  async function run(confirm: boolean) {
    const item = pending
    if (!item || !current(item) || (confirm && item.approvedOperation) || (confirm ? phase.value !== 'confirm' : !['review','external'].includes(phase.value))) return
    if (item.quote?.saved_original) return // Viewing a saved request never creates or polls a checkout.
    if (!supportsRentalPlaybackOrigin(item.origin, window.location.origin)) { error.value = 'Open the app from the same node dashboard address before paying.'; return }
    if (context.consentBusy?.()) { error.value = 'Finish the other native confirmation first.'; return }
    if (paymentMethod.value === 'lightning' && (!/^(0|[1-9][0-9]*)$/.test(feeLimit.value)
      || !Number.isSafeInteger(Number(feeLimit.value)) || !Number.isSafeInteger(Number(feeLimit.value) + item.offer.terms.priceSats))) {
      error.value = 'Enter your maximum Lightning routing fee in whole sats (zero is allowed).'; return
    }
    if (paymentMethod.value === 'onchain' && (!/^[1-9][0-9]*$/.test(feeLimit.value) || !Number.isSafeInteger(Number(feeLimit.value) + item.offer.terms.priceSats))) { error.value = 'Enter a maximum network fee in whole sats.'; return }
    const observing = !confirm && phase.value === 'external'
    const approvedQuote = item.quote
    const originalOperation = item.approvedOperation ?? (confirm ? approvedQuote?.operation_id : observing ? quote.value?.operation_id : undefined)
    const selectedMethod = paymentMethod.value, selectedFeeLimit = feeLimit.value
    selectionLocked.value = true
    phase.value = observing ? 'external' : confirm ? 'paying' : 'loading'; error.value = ''; progress.value = ''
    stage(confirm ? 'paying' : 'quoting')
    try {
      const terms = item.offer.terms
      const deadline = Date.now() + 300000
      let result!: Quote & { completed_bytes?: number; total_bytes?: number }
      for (let attempt = 0; attempt < 150; attempt++) {
      await installed(item)
      if (!current(item)) return
      if (context.consentBusy?.()) throw new Error('Finish the other native confirmation first.')
      if (Date.now() >= deadline) throw new Error('Video preparation timed out. Your original purchase is retained.')
      if (paymentMethod.value !== selectedMethod || feeLimit.value !== selectedFeeLimit) throw new Error('Original payment selection changed.')
      const submitConsent = confirm && attempt === 0
      if (submitConsent) { item.approvedOperation = originalOperation; quote.value = {...approvedQuote!, approval_sent: true} }
      const observeApproved = !!item.approvedOperation && !submitConsent
      result = await rentalRpc<Quote & { completed_bytes?: number; total_bytes?: number }>({ method: 'content.native-rental-checkout', params: {
        publication: item.offer.signedEvent,
        payment_method: paymentMethod.value,
        ...(paymentMethod.value === 'external-cashu' && externalToken ? {external_token:externalToken} : {}),
        ...(['lightning','onchain'].includes(paymentMethod.value) ? {fee_limit_sats:Number(feeLimit.value)} : {}),
        seller_did: terms.nodeDid, content_id: terms.contentId, expected_sha256: terms.sha256,
        expected_price_sats: terms.priceSats, expected_viewing_seconds: terms.viewingSeconds,
        renew_expired: observeApproved ? false : item.renewExpired,
        ...(!confirm && !observing && !item.approvedOperation && attempt === 0 ? { retry_preparation: true } : {}),
        max_wallet_debit: submitConsent ? approvedQuote!.wallet_debit_sats : observeApproved || observing ? 0 : Number.MAX_SAFE_INTEGER,
        ...(submitConsent ? { consent: { operation_id: approvedQuote!.operation_id,
          envelope_sha256: approvedQuote!.envelope_sha256, wallet_debit_sats: approvedQuote!.wallet_debit_sats } } : {}),
      }, timeout: Math.min(120000, deadline - Date.now()), maxRetries: 0 })
      if (!current(item)) return
      if (originalOperation && result.operation_id !== undefined && result.operation_id !== originalOperation) throw new Error('Original payment operation changed.')
      if (result.state !== 'preparing') break
      if (!Number.isSafeInteger(result.completed_bytes) || !Number.isSafeInteger(result.total_bytes)
        || result.total_bytes! < 1 || result.completed_bytes! < 0 || result.completed_bytes! > result.total_bytes!) throw new Error('Invalid media preparation response. No new payment approved.')
      phase.value = 'preparing'
      stage('preparing')
      progress.value = `Preparing video: ${Math.floor(result.completed_bytes! / result.total_bytes! * 100)}%. Your viewing time has not started.`
      if (attempt === 149) throw new Error('Video preparation timed out. Your original purchase is retained.')
      await new Promise<void>(resolve => { const timer = setTimeout(() => { stopWait = undefined; resolve() }, 2000); stopWait = () => { clearTimeout(timer); resolve() } })
      if (!current(item)) return
      }
      progress.value = ''
      if ((observing || item.approvedOperation) && (!originalOperation || result.operation_id !== originalOperation)) throw new Error('Original payment operation changed.')
      if (result.state === 'external_token_required') {
        if (paymentMethod.value !== 'external-cashu' || result.payment_origin !== 'external'
          || result.rail !== 'cashu' || result.seller_net_sats !== terms.priceSats || !validCashuIdentity(result)) throw new Error('External ecash terms could not be verified.')
        request.value = item.offer; quote.value = {...result,wallet_debit_sats:0}; phase.value = 'review'; selectionLocked.value = false; stage('awaiting-approval'); return
      }
      if (result.state === 'onchain_pending') {
        if (paymentMethod.value !== 'onchain' || result.rail !== 'onchain' || !readyPattern.test(result.operation_id)) throw new Error('Original transaction could not be verified.')
        request.value = item.offer; quote.value = result; phase.value = 'external'; stage('awaiting-approval'); observeOriginalPayment(item, true); return
      }
      if (result.state === 'external_payment_required') {
        const externalValid = paymentMethod.value === 'external-lightning'
          ? result.rail === 'lightning' && typeof result.invoice === 'string' && /^ln[a-z0-9]+$/.test(result.invoice) && result.invoice.length <= 8192
          : paymentMethod.value === 'external-onchain' && result.rail === 'onchain' && typeof result.address === 'string' && /^(bc1|tb1|bcrt1)[a-z0-9]{20,90}$/.test(result.address)
        if (!externalValid || result.payment_origin !== 'external' || result.price_sats !== terms.priceSats || !readyPattern.test(result.operation_id)
          || !['mainnet','testnet','regtest','signet','simnet'].includes(result.network)) throw new Error('Original external payment could not be verified.')
        request.value = item.offer; quote.value = {...result,wallet_debit_sats:0}; phase.value = 'external'; stage('awaiting-approval'); observeOriginalPayment(item); return
      }
      if (result.state === 'confirmation_required') {
        if (item.approvedOperation) throw new Error('The original payment has not completed. No further payment was approved.')
        const validRail = signedRail(paymentMethod.value) === 'cashu' ? result.rail !== 'lightning' && result.rail !== 'onchain' && validCashuIdentity(result) && (paymentMethod.value === 'external-cashu' ? result.payment_origin === 'external' && result.wallet_debit_sats === result.gross_token_sats && Number.isSafeInteger(result.redemption_fee_sats) && result.redemption_fee_sats! >= 0 && result.redemption_fee_sats! <= result.gross_token_sats - result.seller_net_sats : result.payment_origin !== 'external')
          : paymentMethod.value === 'onchain' ? result.rail === 'onchain' && ['mainnet','testnet','regtest','signet'].includes(result.network)
            && Number.isSafeInteger(result.network_fee_sats) && result.network_fee_sats! >= 0
            && result.fee_limit_sats === Number(feeLimit.value) && result.network_fee_sats! <= result.fee_limit_sats!
            && result.wallet_debit_sats === terms.priceSats + result.network_fee_sats!
          : result.rail === 'lightning' && ['mainnet','testnet','regtest','signet','simnet'].includes(result.network)
            && typeof result.payee === 'string' && /^(02|03)[0-9a-f]{64}$/.test(result.payee)
            && result.fee_limit_sats === Number(feeLimit.value)
            && result.wallet_debit_sats === terms.priceSats + Number(feeLimit.value)
        if (!validRail || !Number.isSafeInteger(result.wallet_debit_sats)
          || result.seller_net_sats !== terms.priceSats || !Number.isSafeInteger(result.gross_token_sats)
          || result.gross_token_sats < result.seller_net_sats || result.wallet_debit_sats < result.gross_token_sats
          || !(result.rail === 'onchain' ? result.expires_at === null : positiveInteger(result.expires_at))
          || !/^[0-9a-f]{64}$/.test(result.envelope_sha256) || !readyPattern.test(result.operation_id)) throw new Error('Invalid payment confirmation. No payment approved.')
        externalToken = ''; request.value = item.offer
        if (signedRail(paymentMethod.value) === 'cashu') keepCashuQuote(item, result)
        else { item.quote = result; quote.value = result }
        phase.value = 'confirm'; stage('awaiting-approval'); return
      }
      if (result.state !== 'entitled') throw new Error(result.state === 'cancelled_unspent' ? 'This purchase was cancelled without spending.' : 'Purchase has not completed. Reopen this title to recover it.')
      if (!readyPattern.test(result.operation_id)) throw new Error('Invalid original purchase identifier. Recover the original payment.')
      const playback = await rentalRpc<{ handle: string; expires_at: number | null }>({ method: 'content.playback-handle', params: { purchase_id: result.operation_id } })
      if (!current(item)) return
      if (!/^[0-9a-f]{64}$/.test(playback.handle) || !(playback.expires_at === null || positiveInteger(playback.expires_at))) throw new Error('Invalid playback handle.')
      playbackBindings.set(`${item.origin}:${playback.handle}`, {duration:terms.viewingSeconds,...(playback.expires_at === null ? {} : {expiresAt:playback.expires_at})})
      reply(item, { playbackProtocol: 2, handle: playback.handle, expires_at: playback.expires_at, operation_id: result.operation_id })
      pending = null; request.value = null; quote.value = null
    } catch (cause) {
      if (current(item)) {
        progress.value = ''
        if (observing && quote.value?.state === 'external_payment_required' && quote.value.payment_origin === 'external') {
          externalCheckRequested.value = false
          error.value = 'Could not check this payment. You can check again, change method, or close this rental.'
          phase.value = 'external'
        } else {
          error.value = cause instanceof Error ? cause.message : 'Could not complete this purchase.'
          phase.value = 'review'
          if (!request.value) { reply(item, undefined, error.value); pending = null }
        }
      }
    }
  }
  async function cancelUnpaid() {
    const item = pending
    if (!item?.quote || item.quote.saved_original || item.approvedOperation || item.quote.rail === 'lightning' || !current(item) || phase.value === 'paying' || phase.value === 'loading' || phase.value === 'preparing') return
    phase.value = 'loading'; error.value = ''
    try {
      await installed(item)
      if (!current(item)) return
      const result = await rentalRpc<{ state: string }>({ method: 'content.cancel-purchase',
        params: { onion: item.quote.seller_onion, operation_id: item.quote.operation_id }, timeout: 120000 })
      if (!current(item)) return
      if (result.state !== 'cancelled_unspent') throw new Error('Cancellation has not been confirmed. Recover this original purchase before trying another payment.')
      if (quoteExpiryTimer) clearTimeout(quoteExpiryTimer)
      quoteExpiryTimer = undefined
      item.quote = undefined; quote.value = null; phase.value = 'review'; selectionLocked.value = false; externalToken = ''; originalPayments.delete(item.offer.eventId); originalStates.delete(item.offer.eventId)
      error.value = ''
    } catch (cause) { if (current(item)) { error.value = String(cause); phase.value = 'review' } }
  }
  async function handle(event: MessageEvent) {
    if (String(event.data?.action).startsWith('film-')) { await film.handle(event); return }
    if (disposed || context.appId() !== 'indeedhub' || event.source !== context.frameWindow()
      || event.origin !== frameOrigin() || event.data?.type !== 'archipelago-rental-request') return
    const { id, offer } = event.data
    if (typeof id !== 'string' || !/^[0-9a-f-]{36}$/.test(id)) return
    if (event.data.action === 'cancel') { if (pending?.id === id && event.data.playbackProtocol === 2) cancel(); return }
    if (event.data.action === 'capabilities') {
      (event.source as Window).postMessage({type:'archipelago-rental-response',id,result:{inspectionProtocol:1,historyProtocol:1,paymentSelectionProtocol:1,paymentMethods:['cashu','lightning','external-lightning','external-cashu','onchain','external-onchain']}}, event.origin); return
    }
    if (event.data.action === 'history') {
      const source = event.source as Window, origin = event.origin, scope = generation
      const currentFrame = () => !disposed && generation === scope && source === context.frameWindow() && frameOrigin() === origin
      try {
        const {offset,limit} = event.data
        if (!Number.isSafeInteger(offset) || offset < 0 || offset > 20000 || !Number.isSafeInteger(limit) || limit < 1 || limit > 30) throw new Error('Invalid history page.')
        const installed = await rentalRpc<{appId:string;appOrigins:string[]}>({method:'media.registration.context',params:{}})
        if (!currentFrame()) return
        if (installed.appId !== 'indeedhub' || !installed.appOrigins.some(value => installedOriginMatches(origin,value))) throw new Error('Installed app changed.')
        const result = await rentalRpc<{items:Array<{operation_id:string;publication:RentalOffer['signedEvent'];rented_at:number;ended:boolean;payment_method:string}>;has_more:boolean}>({method:'content.native-rental-history',params:{offset,limit},timeout:30000,maxRetries:0})
        if (!currentFrame()) return
        if (!Array.isArray(result.items) || result.items.length > limit || typeof result.has_more !== 'boolean') throw new Error('Invalid history page.')
        const items = result.items.map(row => {
          const wire = row.publication
          const title = wire?.tags?.find(tag => tag[0] === 'title')?.[1]
          const terms = JSON.parse(wire?.tags?.find(tag => tag[0] === 'rental')?.[1] ?? 'null')
          const offer = checkedRentalOffer({signedEvent:wire,eventId:wire?.id,producer:wire?.pubkey,title,terms})
          if (!readyPattern.test(row.operation_id) || !positiveInteger(row.rented_at) || typeof row.ended !== 'boolean' || !offer.terms.paymentMethods.includes(row.payment_method)) throw new Error('Invalid original rental.')
          return {operation_id:row.operation_id,publication:offer.signedEvent,rented_at:row.rented_at,ended:row.ended,payment_method:row.payment_method}
        })
        source.postMessage({type:'archipelago-rental-response',id,result:{items,has_more:result.has_more}},origin)
      } catch { if (currentFrame()) source.postMessage({type:'archipelago-rental-response',id,error:'Could not load rental history.'},origin) }
      return
    }
    if (event.data.action === 'inspect') {
      const source = event.source as Window, origin = event.origin, scope = generation
      const operationId = event.data.operation_id
      if (operationId !== undefined && (typeof operationId !== 'string' || !readyPattern.test(operationId))) return
      const selected = () => !disposed && generation === scope && source === context.frameWindow()
        && context.appId() === 'indeedhub' && frameOrigin() === origin
      try {
        const signed = checkedRentalOffer(offer)
        const epoch = (inspectionEpoch.get(signed.eventId) ?? 0) + (operationId === undefined ? 1 : 0)
        if (operationId === undefined) {
          inspectionEpoch.set(signed.eventId, epoch)
          savedSettledIds.delete(signed.eventId)
          savedInspections.delete(signed.eventId)
          originalPayments.delete(signed.eventId)
          originalStates.set(signed.eventId, 'multiple_saved_payments')
        }
        const value = await rentalRpc<{appId:string;appOrigins:string[]}>({method:'media.registration.context',params:{},timeout:5000})
        if (!selected()) return
        if (value.appId !== 'indeedhub' || !value.appOrigins.some(expected => installedOriginMatches(origin,expected))) throw new Error('Installed app changed.')
        const result = await rentalRpc<Record<string,unknown>>({method:'content.native-rental-inspect',params:{publication:signed.signedEvent,...(operationId === undefined ? {} : {operation_id:operationId})},timeout:30000,maxRetries:0})
        if (!selected()) return
        if ((inspectionEpoch.get(signed.eventId) ?? 0) !== epoch) return
        if (result.state === 'multiple_saved_payments' && operationId === undefined) {
          const items = result.items
          if (!Array.isArray(items) || items.length < 2 || items.length > 100) throw new Error('Invalid saved rental choices.')
          const seen = new Set<string>()
          const safeItems = items.map((value: unknown) => {
            if (!value || typeof value !== 'object' || Array.isArray(value)) throw new Error('Invalid saved rental choice.')
            const item = value as Record<string,unknown>
            if (typeof item.operation_id !== 'string' || !readyPattern.test(item.operation_id) || seen.has(item.operation_id)
              || !['cashu','lightning','onchain'].includes(item.payment_method as string)
              || !signed.terms.paymentMethods.includes(item.payment_method as string)
              || !['settled','recovery','external_receive'].includes(item.state as string)
              || !['node','external'].includes(item.payment_origin as string)) throw new Error('Invalid saved rental choice.')
            seen.add(item.operation_id)
            return {operation_id:item.operation_id,payment_method:item.payment_method,payment_origin:item.payment_origin,state:item.state}
          })
          originalPayments.delete(signed.eventId)
          originalStates.set(signed.eventId, 'multiple_saved_payments')
          savedSettledIds.set(signed.eventId, new Set(safeItems.filter(item => item.state === 'settled').map(item => item.operation_id)))
          savedInspections.set(signed.eventId, new Map())
          source.postMessage({type:'archipelago-rental-response',id,result:{state:'multiple_saved_payments',items:safeItems}},origin)
          return
        }
        if (!['none','owner','recovery','active','expired'].includes(result.state as string)) throw new Error('Original purchase is unknown.')
        if (operationId !== undefined && result.operation_id !== operationId) throw new Error('Selected original purchase changed.')
        let safe: Record<string,unknown> = {state:result.state}
        if (result.state === 'recovery') {
          if (typeof result.operation_id !== 'string' || !readyPattern.test(result.operation_id)) throw new Error('Original purchase is unknown.')
          safe.operation_id = result.operation_id
        }
        if (result.state === 'active' || result.state === 'expired') {
          if (typeof result.operation_id !== 'string' || !readyPattern.test(result.operation_id)) throw new Error('Original purchase is unknown.')
          const start = result.started_at, end = result.expires_at
          if (!(result.state === 'active' && start === null && end === null)
            && !(positiveInteger(start) && positiveInteger(end) && end - start === signed.terms.viewingSeconds)) throw new Error('Original window changed.')
          safe = {...safe, operation_id:result.operation_id,started_at:start,expires_at:end}
        }
        let verifiedPayment: {method:RentalMethod;feeLimit?:number;settledOperation?:string;recoveryOperation?:string} | undefined
        if (result.payment_method !== undefined) {
          if (!['active','expired','recovery'].includes(result.state as string)) throw new Error('Unexpected original payment.')
          const method = result.payment_method
          if (!['cashu','lightning','onchain'].includes(method as string) || !signed.terms.paymentMethods.includes(method as string)) throw new Error('Original payment method changed.')
          const fee = result.fee_limit_sats
          if (method === 'lightning' && (!Number.isSafeInteger(fee) || (fee as number) < 0 || !Number.isSafeInteger((fee as number) + signed.terms.priceSats))) throw new Error('Original fee limit changed.')
          if (result.payment_origin !== undefined && !['node','external'].includes(result.payment_origin as string)) throw new Error('Original payment origin changed.')
          const originalMethod:RentalMethod = result.payment_origin === 'external' ? (method === 'onchain' ? 'external-onchain' : method === 'lightning' ? 'external-lightning' : 'external-cashu') : method as 'cashu'|'lightning'|'onchain'
          verifiedPayment = {method:originalMethod,
            ...(['active','expired'].includes(result.state as string) ? {settledOperation:result.operation_id as string} : {}),
            ...(result.state === 'recovery' ? {recoveryOperation:result.operation_id as string} : {}),
            ...(['lightning','onchain'].includes(method as string) && Number.isSafeInteger(fee) ? {feeLimit:fee as number} : {})}
          safe.payment_method = method
          safe.payment_origin = result.payment_origin
        }
        const settledIds = savedSettledIds.get(signed.eventId)
        const inspections = savedInspections.get(signed.eventId)
        if (operationId !== undefined && settledIds && !settledIds.has(operationId)) throw new Error('Selected original purchase is not a saved settled rental.')
        if (operationId !== undefined && settledIds?.has(operationId) && inspections) {
          inspections.set(operationId, {state:result.state as string,payment:verifiedPayment})
          const complete = [...settledIds].every(savedId => inspections.has(savedId))
          const active = complete ? [...settledIds].filter(savedId => inspections.get(savedId)?.state === 'active') : []
          const selected = event.data.select_operation === true && complete && active.length > 1 && active.includes(operationId)
          const unique = complete && active.length === 1 && active[0] === operationId
          // A later expired inspection must not downgrade the selected active
          // rental. Multiple active rentals require an explicit user choice.
          if (selected || unique) {
            originalPayments.delete(signed.eventId)
            if (verifiedPayment) originalPayments.set(signed.eventId, verifiedPayment)
            originalStates.set(signed.eventId, 'active')
          } else if (complete && active.length === 1) {
            const activePayment = inspections.get(active[0]!)?.payment
            originalPayments.delete(signed.eventId)
            if (activePayment) originalPayments.set(signed.eventId, activePayment)
            originalStates.set(signed.eventId, 'active')
          } else {
            originalPayments.delete(signed.eventId)
            originalStates.set(signed.eventId, 'multiple_saved_payments')
          }
        } else {
          if (event.data.select_operation === true) throw new Error('Selected original purchase is unknown.')
          originalPayments.delete(signed.eventId)
          if (verifiedPayment) originalPayments.set(signed.eventId, verifiedPayment)
          originalStates.set(signed.eventId, result.state as string)
        }
        source.postMessage({type:'archipelago-rental-response',id,result:safe},origin)
      } catch {
        if (selected()) source.postMessage({type:'archipelago-rental-response',id,error:'Original purchase could not be verified. Recover it without another payment.'},origin)
      }
      return
    }
    if (['status', 'prepare', 'start'].includes(event.data.action)) {
      const source = event.source as Window, origin = event.origin, handle = event.data.handle, scope = generation
      const action = event.data.action as PlaybackAction, readyId = event.data.ready_id
      if (event.data.playbackProtocol !== 2) { source.postMessage({type:'archipelago-rental-response',id,error:'Playback protocol 2 is required.'},origin); return }
      if (action === 'start' && !supportsRentalPlaybackOrigin(origin, window.location.origin)) { source.postMessage({type:'archipelago-rental-response',id,error:'Open the app from this node dashboard before starting playback.'},origin); return }
      if (action === 'start' && (typeof readyId !== 'string' || !/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(readyId))) return
      if (action === 'prepare' && event.data.retry !== undefined && typeof event.data.retry !== 'boolean') return
      const selected = () => !disposed && generation === scope && context.appId() === 'indeedhub' && source === context.frameWindow() && frameOrigin() === origin
      if (typeof handle !== 'string' || !/^[0-9a-f]{64}$/.test(handle)) return
      try {
        const value = await rentalRpc<{ appId: string; appOrigins: string[] }>({ method: 'media.registration.context', params: {} })
        if (!selected()) return
        if (value.appId !== 'indeedhub' || !value.appOrigins.some(expected => installedOriginMatches(origin, expected))) throw new Error('Installed app changed.')
        const result = await rentalRpc<Record<string, unknown>>({ method: `content.playback-${action}`, params: { handle,
          ...(action === 'prepare' ? { retry: event.data.retry === true } : {}), ...(action === 'start' ? {ready_id: readyId} : {}) }, timeout: 30000 })
        if (!selected()) return
        const key = `${origin}:${handle}`
        const validated = validatePlayback(result, action, handle, playbackBindings.get(key) ?? {})
        playbackBindings.set(key, validated.binding)
        source.postMessage({ type: 'archipelago-rental-response', id, result: validated.result }, origin)
      } catch (cause) {
        if (selected()) source.postMessage({ type: 'archipelago-rental-response', id, error: String(cause) }, origin)
      }
      return
    }
    if (event.data.action !== undefined && event.data.action !== 'request') { (event.source as Window).postMessage({type:'archipelago-rental-response',id,error:'Unsupported rental action.'},event.origin); return }
    if (event.data.playbackProtocol !== 2) { (event.source as Window).postMessage({type:'archipelago-rental-response',id,error:'Update this app to playback protocol 2 before renting. No payment was requested.'},event.origin); return }
    if (!supportsRentalPlaybackOrigin(event.origin, window.location.origin)) { (event.source as Window).postMessage({ type: 'archipelago-rental-response', id, error: 'Open IndeeHub from this node’s dashboard using the same LAN hostname and HTTP/HTTPS scheme before renting. This app address cannot receive the playback session cookie; no payment was requested.' }, event.origin); return }
    if (context.consentBusy?.()) { (event.source as Window).postMessage({ type: 'archipelago-rental-response', id, error: 'Finish the other native confirmation first.' }, event.origin); return }
    if (pending) { (event.source as Window).postMessage({ type: 'archipelago-rental-response', id, error: 'Finish or close the current rental confirmation first.' }, event.origin); return }
    const terms = offer?.terms
    if (!terms || typeof offer.title !== 'string' || offer.title.length > 240
      || typeof terms.nodeDid !== 'string' || !terms.nodeDid.startsWith('did:key:')
      || typeof terms.contentId !== 'string' || !/^registered_[a-zA-Z0-9_-]+$/.test(terms.contentId)
      || !/^[0-9a-f]{64}$/.test(terms.sha256) || !Number.isSafeInteger(terms.priceSats) || terms.priceSats < 0
      || !Number.isSafeInteger(terms.viewingSeconds) || terms.viewingSeconds < 1) {
      (event.source as Window).postMessage({ type: 'archipelago-rental-response', id, error: 'Invalid rental terms.' }, event.origin); return
    }
    if (event.data.renewExpired !== undefined && typeof event.data.renewExpired !== 'boolean') return
    let signed: RentalOffer
    try { signed = checkedRentalOffer(offer) }
    catch { (event.source as Window).postMessage({ type: 'archipelago-rental-response', id, error: 'A valid signed native rental offer is required. Not offered.' }, event.origin); return }
    const requestedMethod = event.data.paymentMethod
    if (signed.terms.priceSats === 0) {
      if (requestedMethod !== 'free' || event.data.renewExpired === true) {
        (event.source as Window).postMessage({type:'archipelago-rental-response',id,error:'This film is free. Open it without a payment method.'},event.origin)
        return
      }
      const source = event.source as Window, origin = event.origin, scope = generation
      const selected = () => !disposed && generation === scope && source === context.frameWindow()
        && context.appId() === 'indeedhub' && frameOrigin() === origin
      try {
        const value = await rentalRpc<{appId:string;appOrigins:string[]}>({method:'media.registration.context',params:{}})
        if (!selected()) return
        if (value.appId !== 'indeedhub' || !value.appOrigins.some(expected => installedOriginMatches(origin,expected))) throw new Error('Installed app changed.')
        const result = await rentalRpc<{handle:string;expires_at:null;playback_url:string}>({
          method:'content.free-playback-handle',params:{publication:signed.signedEvent},timeout:30000,maxRetries:0,
        })
        if (!selected()) return
        if (!/^[0-9a-f]{64}$/.test(result.handle) || result.expires_at !== null
          || result.playback_url !== `/api/rental-playback/${result.handle}`) throw new Error('Invalid free playback handle.')
        source.postMessage({type:'archipelago-rental-response',id,result:{playbackProtocol:2,
          handle:result.handle,expires_at:null,playback_url:new URL(result.playback_url,window.location.origin).href}},origin)
      } catch {
        if (selected()) source.postMessage({type:'archipelago-rental-response',id,error:'Free film could not be opened. Try again.'},origin)
      }
      return
    }
    if (requestedMethod === 'free') {
      (event.source as Window).postMessage({type:'archipelago-rental-response',id,error:'This film requires a payment method.'},event.origin)
      return
    }
    if (requestedMethod !== undefined && (!['cashu', 'lightning','external-lightning','external-cashu','onchain','external-onchain'].includes(requestedMethod) || !signed.terms.paymentMethods.includes(signedRail(requestedMethod)))) {
      (event.source as Window).postMessage({type:'archipelago-rental-response',id,error:'This payment method is not offered for this rental.'},event.origin); return
    }
    const originalPayment = originalPayments.get(signed.eventId)
    const originalState = originalStates.get(signed.eventId)
    // An expired, settled viewing period is a finished purchase. Its next
    // viewing period needs a new consent and may use another offered rail.
    const freshRenewal = event.data.renewExpired === true && originalState === 'expired'
      && !!originalPayment?.settledOperation
    // A recovered external request belongs to its original seller operation.
    // Changing rail requires a separate seller-confirmed cancellation protocol.
    if ((originalState === 'recovery' && (!originalPayment || event.data.renewExpired === true))
      || (originalState === 'active' && !originalPayment?.settledOperation)
      || originalState === 'multiple_saved_payments'
      || (originalState === 'expired' && event.data.renewExpired !== true)) {
      (event.source as Window).postMessage({type:'archipelago-rental-response',id,error:originalState === 'expired'
        ? 'Your rental has ended. A new rental requires a separate payment choice.'
        : originalState === 'multiple_saved_payments' ? 'Choose a seller-verified saved rental before continuing. No new payment was started.'
        : 'Your earlier payment could not be verified. No new payment was started.'},event.origin)
      return
    }

    if (originalPayment && requestedMethod !== undefined && requestedMethod !== originalPayment.method
      && !freshRenewal) {
      (event.source as Window).postMessage({type:'archipelago-rental-response',id,
        error:'An earlier payment uses a different wallet. Check that payment before choosing another method. No new payment was started.'},event.origin)
      return
    }
    const item: Pending = { source: event.source as Window, origin: event.origin, id, offer: signed, renewExpired: event.data.renewExpired === true }
    pending = item
    const reusingOriginal = !!originalPayment && !freshRenewal
    externalCheckRequested.value = false
    externalCheckInFlight.value = false
    externalPaymentDeclared = false
    paymentMethod.value = requestedMethod ?? (signed.terms.paymentMethods.includes('cashu') ? 'cashu' : signed.terms.paymentMethods.includes('lightning') ? 'lightning' : 'onchain')
    if (reusingOriginal && originalPayment) {
      paymentMethod.value = originalPayment.method
      // A verified paid viewing window resumes the original operation without
      // a new debit allowance or preparation retry. Explicit renewal stays a
      // separate quote/consent flow after the expiry check below.
      if (!item.renewExpired) item.approvedOperation = originalPayment.settledOperation
    }
    feeLimit.value = reusingOriginal && originalPayment?.feeLimit !== undefined ? String(originalPayment.feeLimit) : ''
    selectionLocked.value = reusingOriginal
    stage('connecting')
    try {
      await installed(item)
      if (!current(item)) return
      if (item.renewExpired) {
        const original = await rentalRpc<{state:string}>({method:'content.native-rental-inspect',params:{publication:item.offer.signedEvent},timeout:30000,maxRetries:0})
        if (!current(item)) return
        if (original.state !== 'expired' && original.state !== 'recovery') throw new Error('Recover the original purchase before requesting another viewing period.')
      }
      if (document.visibilityState === 'hidden') throw new Error('Rental confirmation is unavailable while the node window is hidden. Reopen the app from your node dashboard.')
      if (document.fullscreenElement) await document.exitFullscreen()
      if (!current(item)) return
      if (originalState === 'recovery' && reusingOriginal && originalPayment?.method.startsWith('external-')) {
        await showSavedExternal(item, originalPayment.recoveryOperation ?? '')
        return
      }
      request.value = reusingOriginal ? null : item.offer; phase.value = 'review'
      stage('awaiting-approval')
      if (reusingOriginal || (paymentMethod.value === 'cashu' && (requestedMethod === 'cashu' || signed.terms.paymentMethods.length === 1))) await run(false)
    }
    catch (cause) { reply(item, undefined, String(cause)); if (pending === item) pending = null }
  }
  return { authorizationScope, authorizationOptions: () => ({ authorizationScope, signal: authorizationController.signal }), filmRequest: film.request, isBusy: () => pending !== null || film.isBusy(), request, quote, phase, error, progress, paymentMethod, feeLimit, selectionLocked, externalCheckRequested, externalCheckInFlight, selectMethod, changeExternalMethod, checkExternalPayment, setFeeLimit, handle, cancelUnpaid, review: (token?: string) => { if (typeof token === 'string') { if (token.length > 512 * 1024) { error.value = 'The ecash token is too large.'; return } externalToken = token.trim() } return run(false) }, approve: () => {
    if (pending?.quote && signedRail(paymentMethod.value) === 'cashu' && quoteExpired(pending.quote)) {
      keepCashuQuote(pending, pending.quote)
      error.value = 'This payment request has expired. Choose a payment method to start again.'
      return
    }
    return run(true)
  }, cancel,
    dispose: () => { film.dispose(); cancel(); disposed = true } }
}
