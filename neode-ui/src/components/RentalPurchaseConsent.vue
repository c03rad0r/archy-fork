<template>
  <div v-if="request" class="absolute inset-0 z-40 m-0 h-full w-full bg-black/80 p-3 text-white backdrop-blur-sm">
  <div v-if="request" class="flex h-full items-center justify-center">
    <section ref="modal" role="dialog" aria-modal="true" aria-label="Confirm video rental" :aria-busy="busy" class="rental-payment-dialog" :class="{ 'rental-payment-dialog-quote': quote?.invoice || quote?.address }">
      <header class="rental-payment-header">
        <div class="min-w-0"><h2 class="break-words text-2xl font-bold">{{ request.title }}</h2></div>
        <button type="button" aria-label="Close rental" class="rental-payment-close" @click="$emit('cancel')">✕</button>
      </header>
      <p v-if="quote?.invoice || quote?.address" class="rental-payment-viewing-term text-sm text-white/60">{{ request.terms.viewingSeconds % 60 === 0 ? `${request.terms.viewingSeconds / 60} minutes` : `${request.terms.viewingSeconds} seconds` }} from Start viewing</p>
      <section v-if="quote?.invoice || quote?.address" class="rental-payment-quote-body mb-5 space-y-4 rounded-2xl border border-white/10 bg-white/[.03] p-5 text-center">
        <h3 class="text-xl font-semibold">{{ quote.saved_original ? 'Saved payment details' : quote.address ? 'Send Bitcoin' : 'Pay with Lightning' }}</h3>
        <p class="mt-2 text-2xl font-bold">{{ quote.price_sats?.toLocaleString() }} <span class="text-sm font-normal text-white/60">sats</span></p>
        <p class="mt-2 text-sm text-white/60">{{ quote.saved_original ? 'This is the original payment request. Viewing it does not start another payment.' : quote.address ? 'Your rental will be ready after confirmation.' : 'Scan the invoice with your Lightning wallet.' }}</p>
        <img v-if="invoiceQr" :src="invoiceQr" :alt="quote.address ? 'Bitcoin address QR code' : 'Lightning invoice QR code'" class="mx-auto my-5 h-48 w-48 rounded-xl bg-white p-3" />
        <div class="rounded-xl border border-white/10 p-3 text-left">
          <p class="text-xs uppercase tracking-wider text-white/45">{{ quote.address ? 'Bitcoin address' : 'Lightning invoice' }}</p>
          <p class="mt-2 break-all font-mono text-sm text-white/75">{{ quote.invoice || quote.address }}</p>
          <button type="button" class="mt-3 min-h-11 text-sm text-orange-300" @click="copyPaymentRequest">{{ paymentCopied ? 'Copied' : 'Copy' }}</button>
        </div>
      </section>
      <template v-if="!busy">
      <div v-if="!quote?.invoice && !quote?.address" class="my-6 rounded-xl border border-white/10 bg-white/5 p-5">
        <div class="flex items-start justify-between gap-4"><div><h3 class="text-lg font-semibold">Rental details</h3><p class="mt-1 text-sm text-white/60">{{ request.terms.viewingSeconds % 60 === 0 ? `${request.terms.viewingSeconds / 60} minutes` : `${request.terms.viewingSeconds} seconds` }} from when you press Start viewing</p></div><div class="shrink-0 text-right"><p class="text-2xl font-bold">{{ request.terms.priceSats.toLocaleString() }} <span class="text-sm font-normal text-white/55">sats</span></p><p class="text-xs text-white/50">Film price</p></div></div>
        <p v-if="!quote || phase !== 'confirm'" class="mt-4 border-t border-white/10 pt-3 text-sm text-white/70">Payment method: <strong class="text-white">{{ selectedMethodLabel }}</strong></p>
        <fieldset v-if="(!quote || quote.state === 'external_token_required') && paymentMethod !== 'cashu'" :disabled="busy" class="mt-4 space-y-3">
          <legend v-if="paymentMethod?.startsWith('external-')" class="mb-3 text-sm text-white/60">Pay from your external wallet</legend>
          <div v-if="paymentMethod?.startsWith('external-')" class="grid grid-cols-3 gap-2">
            <button v-for="method in nativeMethods.filter(method => method.startsWith('external-'))" :key="method" type="button" :disabled="selectionLocked" :aria-pressed="paymentMethod === method" class="min-h-11 rounded-xl border px-2 py-3 text-sm disabled:opacity-50" :class="paymentMethod === method ? 'border-orange-400 bg-orange-400/10 text-white' : 'border-white/15 text-white/60'" @click="emit('selectMethod', method)">{{ method === 'external-lightning' ? 'Lightning' : method === 'external-onchain' ? 'On-chain' : 'Ecash' }}</button>
          </div>
          <label v-if="paymentMethod === 'lightning' || paymentMethod === 'onchain'" class="block">{{ paymentMethod === 'onchain' ? 'Maximum network fee (sats)' : 'Maximum routing fee (sats)' }}
            <input :aria-label="paymentMethod === 'onchain' ? 'Maximum network fee' : 'Maximum routing fee'" inputmode="numeric" :disabled="selectionLocked && paymentMethod !== 'onchain'" :value="feeLimit" class="ml-2 w-24 rounded bg-black/40 p-2" @input="emit('setFeeLimit', ($event.target as HTMLInputElement).value)" />
          </label>
        </fieldset>
        <div v-if="quote && !quote.approval_sent && !quote.invoice && !quote.address && phase === 'confirm'" class="mt-5 space-y-2 border-t border-white/10 pt-4 text-sm">
          <div class="flex justify-between gap-3"><span>Payment method</span><span>{{ quote.payment_origin === 'external' ? 'External wallet' : 'Node wallet' }} · {{ quote.rail === 'onchain' ? 'Bitcoin' : quote.rail === 'lightning' ? 'Lightning' : 'Ecash' }}</span></div>
          <div class="flex justify-between gap-3"><span>Network</span><span>{{ quote.network }}</span></div>
          <div class="flex justify-between gap-3 font-semibold"><span>{{ quote.payment_origin === 'external' ? 'Entire token, including fees' : quote.rail === 'lightning' ? 'Maximum wallet debit' : 'Total wallet debit, including fees' }}</span><span>{{ quote.wallet_debit_sats.toLocaleString() }} sats</span></div>
          <div v-if="quote.payment_origin === 'external'" class="flex justify-between gap-3"><span>Mint redemption fee</span><span>{{ quote.redemption_fee_sats }} sats</span></div>
          <div v-if="quote.payment_origin === 'external' && quote.wallet_debit_sats - (quote.redemption_fee_sats ?? 0) > request.terms.priceSats" class="flex justify-between gap-3 text-amber-200"><span>Extra amount to publisher</span><span>{{ quote.wallet_debit_sats - (quote.redemption_fee_sats ?? 0) - request.terms.priceSats }} sats</span></div>
          <p v-if="quote.rail === 'lightning'">Routing fee limit: {{ quote.fee_limit_sats }} sats. Actual fees may be lower.</p>
          <p v-if="quote.rail === 'onchain'">Network fee: {{ quote.network_fee_sats }} sats.</p>
          <details v-if="quote.rail !== 'onchain'" class="pt-2 text-xs text-white/45"><summary>{{ quote.rail === 'lightning' ? 'Recipient details' : 'Mint details' }}</summary><p class="mt-2 break-all">{{ quote.rail === 'lightning' ? quote.payee : quote.mint_url }}</p></details>
        </div>
      </div>
      <section v-if="paymentMethod === 'external-cashu' && (!quote || quote.state === 'external_token_required')" class="mb-5 space-y-3">
        <p v-if="quote?.mint_url" class="break-all text-sm text-white/70">Use ecash from {{ quote.mint_url }} · {{ quote.network }}</p>
        <label class="block text-sm">Ecash token
          <textarea v-model="externalToken" autocomplete="off" spellcheck="false" :disabled="busy" aria-label="Ecash token" maxlength="524288" placeholder="Paste your Cashu token" class="mt-2 min-h-24 w-full rounded-xl border border-white/15 bg-black/40 p-3 text-xs" />
        </label>
        <p class="text-xs text-white/60">Review the entire token amount and mint fees before sending. No funds are taken from your node wallet.</p>
    </section>
      <p v-if="quote?.payment_origin === 'external' && phase === 'confirm'" class="mb-4 text-sm text-white/70">The entire token will be sent to the publisher. No change is returned.</p>
      <p v-if="quote?.state === 'onchain_pending'" role="status" class="mb-4 rounded-xl bg-white/5 p-4">Payment sent. Waiting for Bitcoin confirmation. You can close this window and return to the same rental.</p>
      <p v-if="quote?.saved_original" role="status" class="mb-3 text-sm text-white/60">Copy the original request if you need it. Close to return to the film.</p>
      <p v-else-if="quote?.invoice || quote?.address" role="status" class="mb-3 text-sm text-white/60">{{ externalCheckRequested ? 'Checking your payment after you sent it.' : 'After sending from your wallet, tap “I’ve sent payment” to check. You can close this window at any time.' }}</p>
      <p class="text-sm leading-relaxed text-white/60">Your viewing time starts when you press Start viewing.</p>
      <p v-if="quote?.expired" role="alert" class="mt-4 rounded-lg border border-amber-400/30 bg-amber-500/10 p-3 text-sm text-amber-100">This payment request has expired. Do not pay it.</p>
      <div v-if="error" role="alert" class="mt-4 flex gap-3 rounded-xl border border-red-400/25 bg-red-500/10 p-4 text-red-100"><span aria-hidden="true" class="grid h-9 w-9 shrink-0 place-items-center rounded-full bg-red-500/20 font-bold">!</span><div class="min-w-0"><h3 class="font-semibold">Needs attention</h3><p class="mt-1 break-words text-sm text-red-200">{{ customerError }}</p></div></div>

      <button type="button" v-if="quote && !quote.approval_sent && !quote.invoice && quote.rail !== 'lightning' && quote.rail !== 'onchain' && quote.state !== 'external_token_required'" :disabled="busy" class="mt-4 min-h-11 w-full rounded-lg border border-white/20 text-sm text-white/70 disabled:opacity-40" @click="$emit('cancelUnpaid')">{{ quote.expired ? 'Choose payment method' : 'Cancel payment' }}</button>
      <footer v-if="quote?.invoice || quote?.address" class="rental-payment-footer rental-payment-footer-quote mt-3">
        <button v-if="phase === 'external' && quote?.payment_origin === 'external' && quote.state === 'external_payment_required' && !quote.saved_original" type="button" :disabled="externalCheckInFlight" class="rental-payment-primary min-h-11 w-full rounded-xl px-4 py-3 font-semibold disabled:opacity-40" @click="emit('checkPayment')">{{ externalCheckInFlight ? 'Checking…' : 'I’ve sent payment' }}</button>
        <div class="rental-payment-footer-actions">
          <button v-if="phase === 'external' && quote?.payment_origin === 'external' && quote.state === 'external_payment_required' && !quote.saved_original" type="button" aria-label="Change payment method" :disabled="externalCheckInFlight" class="rental-payment-secondary min-h-11 flex-1 rounded-xl px-2 disabled:opacity-40" @click="emit('changeMethod')">Change method</button>
          <button type="button" class="rental-payment-secondary min-h-11 flex-1 rounded-xl px-4" @click="$emit('cancel')">Close</button>
        </div>
      </footer>
      <footer v-else class="rental-payment-footer mt-6 flex flex-col-reverse gap-3 sm:flex-row">
        <button type="button" class="rental-payment-secondary min-h-11 flex-1 rounded-xl px-4" @click="$emit('cancel')">Close</button>
        <button v-if="quote?.state !== 'onchain_pending' && !quote?.expired" type="button" :disabled="busy" class="rental-payment-primary min-h-11 flex-1 rounded-xl px-4 py-3 font-semibold disabled:opacity-40" @click="phase === 'confirm' ? $emit('approve') : emit('review', externalToken || undefined)">{{ phase === 'confirm' ? `Pay ${quote?.wallet_debit_sats} Sats` : 'Continue' }}</button>
      </footer>
        </template>
      <div v-else role="status" aria-live="polite" class="flex min-h-52 flex-col items-center justify-center gap-4 rounded-2xl border border-white/10 bg-white/[.03] p-6 text-center text-white/70"><span aria-hidden="true" class="grid h-16 w-16 place-items-center rounded-full bg-green-500/10"><span class="h-10 w-10 animate-spin rounded-full border-2 border-white/10 border-t-green-400 motion-reduce:animate-none"></span></span><h3 class="text-xl font-semibold text-white">{{ phase === 'preparing' ? 'Preparing your video…' : phase === 'paying' ? 'Confirming payment…' : 'Connecting…' }}</h3><p class="text-sm">{{ selectedMethodLabel }} · {{ request.terms.priceSats.toLocaleString() }} sats</p><p v-if="progress" class="text-xs text-white/50">{{ progress }}</p></div>
    </section>
  </div>
  </div>
</template>
<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import QRCode from 'qrcode'
import { useModalKeyboard } from '@/composables/useModalKeyboard'
import type { RentalOffer } from '@/composables/useRentalPurchaseBridge'
const props = defineProps<{ request: RentalOffer | null; quote: { approval_sent?: boolean; expired?: boolean; saved_original?: boolean; redemption_fee_sats?: number; state?: string; payment_origin?: 'node'|'external'; invoice?: string; address?: string; network_fee_sats?: number; price_sats?: number; wallet_debit_sats: number; network: string; mint_url?: string; rail?: string; payee?: string; fee_limit_sats?: number } | null; phase: string; error: string; progress?: string; paymentMethod?: 'cashu' | 'lightning' | 'external-lightning' | 'external-cashu' | 'onchain' | 'external-onchain'; feeLimit?: string; selectionLocked?: boolean; externalCheckRequested?: boolean; externalCheckInFlight?: boolean }>()
const emit = defineEmits<{ review: [token?: string]; approve: []; cancel: []; cancelUnpaid: []; changeMethod: []; checkPayment: []; selectMethod: [method: 'cashu' | 'lightning' | 'external-lightning' | 'external-cashu' | 'onchain' | 'external-onchain']; setFeeLimit: [value: string] }>()
const nativeMethods = computed(() => (['cashu','lightning','external-lightning','external-cashu','onchain','external-onchain'] as const).filter(method => props.request?.terms.paymentMethods.includes(method === 'external-onchain' ? 'onchain' : method === 'external-lightning' ? 'lightning' : method === 'external-cashu' ? 'cashu' : method)))
const selectedMethodLabel = computed(() => {
  const rail = props.quote?.rail || props.paymentMethod?.replace(/^external-/, '')
  const name = rail === 'onchain' ? 'On-chain' : rail === 'lightning' ? 'Lightning' : rail === 'cashu' ? 'Ecash' : 'Payment'
  return props.quote?.payment_origin === 'external' || props.paymentMethod?.startsWith('external-') ? `External wallet · ${name}` : name
})
const externalToken = ref('')
watch(() => [props.request, props.paymentMethod, props.quote], () => { externalToken.value = '' })
const invoiceQr = ref('')
const paymentCopied = ref(false)
const paymentUri = computed(() => props.quote?.invoice || (props.quote?.address ? `bitcoin:${props.quote.address}?amount=${((props.quote.price_sats ?? 0) / 100000000).toFixed(8)}` : ''))
watch(paymentUri, async invoice => {
  invoiceQr.value = ''
  paymentCopied.value = false
  if (!invoice) return
  try {
    const qr = await QRCode.toDataURL(invoice, {width:256,margin:2})
    if (paymentUri.value === invoice) invoiceQr.value = qr
  } catch { /* The full invoice remains available to copy. */ }
}, {immediate:true})
async function copyPaymentRequest() {
  const value = props.quote?.invoice || props.quote?.address
  if (!value) return
  try { await navigator.clipboard.writeText(value); paymentCopied.value = true }
  catch { paymentCopied.value = false }
}
const modal = ref<HTMLElement | null>(null)
useModalKeyboard(modal, computed(() => Boolean(props.request)), () => emit('cancel'))
const customerError = computed(() => /Original invoice.*cancel|externally payable invoice|native Lightning attempt remains unresolved/.test(props.error)
  ? 'A previous Lightning payment is still open. Check that payment before choosing another method.'
  : props.error.startsWith('Could not check this payment.') ? props.error
  : /possible delivery|outcome.*unresolved/.test(props.error)
  ? 'The payment outcome is not confirmed yet. Check the existing payment before paying again.'
  : props.error === 'Not offered' || /method is not offered/.test(props.error)
  ? 'This payment method is not available for this film.'
  : props.error.startsWith('Video preparation timed out.') ? 'Your video is taking longer than expected. You can close this window and return to this film.' : /whole|fee limit|token|insufficient|balance/i.test(props.error) && !/original|recover|identifier|binding/i.test(props.error) ? 'Check your wallet balance and payment details, then try again.' : 'We couldn’t connect. Try again.')
const busy = computed(() => props.phase === 'preparing' || props.phase === 'loading' || props.phase === 'paying')
</script>

<style scoped>
/* Shared visual language with IndeeHub's approved node-rental-dialog and
   PreviewPaymentDetails. Payment authority remains in this trusted frame. */
.rental-payment-dialog { --rental-payment-inset:28px; position:relative; width:min(520px,100%); max-height:92%; overflow-y:auto; padding:var(--rental-payment-inset); color:#fff; background:rgba(0,0,0,.92); border:1px solid rgba(255,255,255,.08); border-radius:24px; box-shadow:0 24px 80px rgba(0,0,0,.55); }
.rental-payment-header { display:grid; grid-template-columns:minmax(0,1fr) 46px; align-items:start; gap:12px; }
.rental-payment-header h2 { overflow-wrap:anywhere; }
.rental-payment-close { display:grid; place-items:center; flex-shrink:0; width:46px; height:46px; color:rgba(255,255,255,.82); background:rgba(0,0,0,.72); border:1px solid rgba(255,255,255,.14); border-radius:50%; }
.rental-payment-primary { background:#fff; color:#111; }
.rental-payment-secondary { color:rgba(255,255,255,.7); border:1px solid rgba(255,255,255,.15); }
.rental-payment-dialog-quote header { position:sticky; top:var(--rental-payment-inset); z-index:2; padding:0 0 12px; background:rgba(0,0,0,.97); }
.rental-payment-footer-quote { position:sticky; bottom:-28px; z-index:2; display:flex; flex-direction:column; gap:8px; padding:12px 0; background:rgba(0,0,0,.97); }
.rental-payment-footer-actions { display:flex; gap:8px; }
@media(max-width:420px) {
  .rental-payment-dialog { --rental-payment-inset:20px; }
  .rental-payment-dialog-quote { --rental-payment-inset:16px; max-height:calc(100dvh - 140px); }
  .rental-payment-footer-quote { bottom:0; padding:8px 0 max(12px,env(safe-area-inset-bottom)); }
  .rental-payment-dialog-quote h2 { font-size:1.25rem; line-height:1.35; }
  .rental-payment-dialog-quote img[alt$="QR code"] { width:160px; height:160px; margin:12px auto; }
  .rental-payment-dialog-quote .rental-payment-quote-body { padding:12px; }
  .rental-payment-quote-body > * + * { margin-top:8px; }
  .rental-payment-viewing-term { margin-bottom:8px; }
}
@media(max-width:360px) and (max-height:650px) {
  .rental-payment-dialog-quote { --rental-payment-inset:10px; max-height:calc(100dvh - 168px); }
  .rental-payment-dialog-quote header { padding-bottom:2px; }
  .rental-payment-dialog-quote h2 { font-size:1rem; line-height:1.25rem; }
  .rental-payment-viewing-term { margin-bottom:0; line-height:1rem; }
  .rental-payment-dialog-quote img[alt$="QR code"] { width:128px; height:128px; margin:4px auto; padding:6px; }
  .rental-payment-dialog-quote .rental-payment-quote-body { padding:6px; }
  .rental-payment-quote-body > * + * { margin-top:0; }
  .rental-payment-quote-body h3 { font-size:1rem; }
  .rental-payment-quote-body p { font-size:.75rem; line-height:1rem; }
  .rental-payment-footer-quote { bottom:0; flex-direction:row; gap:4px; padding:6px 0; }
  .rental-payment-footer-quote > .rental-payment-primary { flex:1.15; width:auto; min-width:0; padding:4px; font-size:.75rem; line-height:1rem; }
  .rental-payment-footer-actions { flex:1.5; min-width:0; gap:4px; }
  .rental-payment-footer-actions button { min-width:0; padding:4px; font-size:.75rem; line-height:1rem; }
}
</style>
