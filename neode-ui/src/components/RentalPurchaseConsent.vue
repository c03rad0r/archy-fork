<template>
  <dialog ref="overlay" class="fixed inset-0 m-0 h-full max-h-none w-full max-w-none bg-black/80 p-3 text-white backdrop-blur-sm" @cancel.prevent="$emit('cancel')">
  <div v-if="request" class="flex h-full items-center justify-center">
    <section ref="modal" role="dialog" aria-modal="true" aria-label="Confirm video rental" :aria-busy="busy" class="glass-card max-h-[90%] w-full max-w-lg overflow-y-auto rounded-2xl border border-white/15 p-5 text-white shadow-2xl sm:p-7">
      <header class="flex items-start gap-3">
        <div class="min-w-0 flex-1"><p class="text-xs uppercase tracking-widest text-white/45">IndeeHub · Node rental</p><h2 class="mt-2 break-words text-2xl font-bold">{{ request.title }}</h2></div>
        <button type="button" aria-label="Close rental" class="min-h-11 min-w-11 rounded-lg text-white/60 hover:bg-white/10 hover:text-white" @click="$emit('cancel')">✕</button>
      </header>
      <template v-if="!busy">
      <div class="my-6 rounded-xl border border-white/10 bg-white/5 p-5">
        <div class="flex items-start justify-between gap-4"><div><h3 class="text-lg font-semibold">Rental details</h3><p class="mt-1 text-sm text-white/60">{{ request.terms.viewingSeconds % 60 === 0 ? `${request.terms.viewingSeconds / 60} minutes` : `${request.terms.viewingSeconds} seconds` }} from when you press Start viewing</p></div><div class="shrink-0 text-right"><p class="text-2xl font-bold">{{ request.terms.priceSats.toLocaleString() }} <span class="text-sm font-normal text-white/55">sats</span></p><p class="text-xs text-white/50">Film price</p></div></div>
        <fieldset v-if="(!quote || quote.state === 'external_token_required') && paymentMethod !== 'cashu'" :disabled="busy" class="mt-4 space-y-3">
          <legend v-if="paymentMethod?.startsWith('external-')">Payment method</legend>
          <label v-for="method in nativeMethods.filter(method => paymentMethod?.startsWith('external-') && method.startsWith('external-'))" :key="method" class="mr-4"><input type="radio" :disabled="selectionLocked" name="native-rental-rail" :checked="paymentMethod === method" @change="emit('selectMethod', method)" /> {{ method === 'cashu' ? 'Ecash' : method === 'lightning' ? 'Node Lightning wallet' : method === 'external-lightning' ? 'External Lightning wallet' : method === 'onchain' ? 'Node Bitcoin wallet' : method === 'external-onchain' ? 'External Bitcoin wallet' : 'External Ecash wallet' }}</label>
          <label v-if="paymentMethod === 'lightning' || paymentMethod === 'onchain'" class="block">{{ paymentMethod === 'onchain' ? 'Maximum network fee (sats)' : 'Maximum routing fee (sats)' }}
            <input :aria-label="paymentMethod === 'onchain' ? 'Maximum network fee' : 'Maximum routing fee'" inputmode="numeric" :disabled="selectionLocked && paymentMethod !== 'onchain'" :value="feeLimit" class="ml-2 w-24 rounded bg-black/40 p-2" @input="emit('setFeeLimit', ($event.target as HTMLInputElement).value)" />
          </label>
        </fieldset>
        <div v-if="quote && !quote.invoice && !quote.address && phase === 'confirm'" class="mt-5 space-y-2 border-t border-white/10 pt-4 text-sm">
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
      <section v-if="quote?.invoice || quote?.address" class="mb-5 space-y-4 rounded-xl border border-white/10 bg-black/20 p-5 text-center">
        <h3 class="text-lg font-semibold">{{ quote.address ? 'Send Bitcoin' : 'Pay with your Lightning wallet' }}</h3>
        <p class="text-2xl font-bold">{{ quote.price_sats?.toLocaleString() }} <span class="text-sm font-normal">sats</span></p>
        <img v-if="invoiceQr" :src="invoiceQr" :alt="quote.address ? 'Bitcoin address QR code' : 'Lightning invoice QR code'" class="mx-auto h-56 w-56 rounded-xl" />
        <p class="text-sm text-white/60">{{ quote.network }} · Your rental will be ready after payment.</p>
        <textarea :value="quote.invoice || quote.address" readonly :aria-label="quote.address ? 'Bitcoin address' : 'Lightning invoice'" class="w-full rounded-lg bg-black/40 p-3 text-xs" />
      </section>
      <p v-if="quote?.state === 'onchain_pending'" role="status" class="mb-4 rounded-xl bg-white/5 p-4">Payment sent. Waiting for Bitcoin confirmation. You can close this window and return to the same rental.</p>
      <p class="text-sm leading-relaxed text-white/60">Your viewing time starts when you press Start viewing.</p>
      <p v-if="error" role="alert" class="mt-4 rounded-lg border border-red-400/25 bg-red-500/10 p-3 break-words text-sm text-red-200">{{ customerError }}</p>

      <button type="button" v-if="quote && !quote.invoice && quote.rail !== 'lightning' && quote.rail !== 'onchain' && quote.state !== 'external_token_required'" :disabled="busy" class="mt-4 min-h-11 w-full rounded-lg border border-white/20 text-sm text-white/70 disabled:opacity-40" @click="$emit('cancelUnpaid')">Cancel payment</button>
      <footer class="mt-6 flex flex-col-reverse gap-3 sm:flex-row"><button type="button" class="glass-button min-h-11 flex-1 rounded-lg px-4" @click="$emit('cancel')">Close</button><button type="button" :disabled="busy" class="glass-button min-h-11 flex-1 rounded-lg border border-orange-400/30 px-4 font-semibold text-orange-200 disabled:opacity-40" @click="phase === 'confirm' ? $emit('approve') : emit('review', externalToken || undefined)">{{ quote?.invoice || quote?.address || quote?.state === 'onchain_pending' ? 'Check payment' : phase === 'confirm' ? `Pay ${quote?.wallet_debit_sats} sats from ${quote?.payment_origin === 'external' ? 'ecash token' : 'node wallet'}` : 'Continue' }}</button></footer>
        </template>
      <div v-else role="status" aria-live="polite" class="flex min-h-52 flex-col items-center justify-center gap-5 py-10 text-center text-sm text-white/65"><span aria-hidden="true" class="h-10 w-10 animate-spin rounded-full border-2 border-white/10 border-t-green-400 motion-reduce:animate-none"></span><p>{{ phase === 'preparing' ? 'Preparing your video…' : phase === 'paying' ? 'Confirming payment…' : 'Connecting…' }}</p></div>
    </section>
  </div>
  </dialog>
</template>
<script setup lang="ts">
import { computed, ref, watch, onMounted } from 'vue'
import QRCode from 'qrcode'
import { useModalKeyboard } from '@/composables/useModalKeyboard'
import type { RentalOffer } from '@/composables/useRentalPurchaseBridge'
const props = defineProps<{ request: RentalOffer | null; quote: { redemption_fee_sats?: number; state?: string; payment_origin?: 'node'|'external'; invoice?: string; address?: string; network_fee_sats?: number; price_sats?: number; wallet_debit_sats: number; network: string; mint_url?: string; rail?: string; payee?: string; fee_limit_sats?: number } | null; phase: string; error: string; progress?: string; paymentMethod?: 'cashu' | 'lightning' | 'external-lightning' | 'external-cashu' | 'onchain' | 'external-onchain'; feeLimit?: string; selectionLocked?: boolean }>()
const emit = defineEmits<{ review: [token?: string]; approve: []; cancel: []; cancelUnpaid: []; selectMethod: [method: 'cashu' | 'lightning' | 'external-lightning' | 'external-cashu' | 'onchain' | 'external-onchain']; setFeeLimit: [value: string] }>()
const nativeMethods = computed(() => (['cashu','lightning','external-lightning','external-cashu','onchain','external-onchain'] as const).filter(method => props.request?.terms.paymentMethods.includes(method === 'external-onchain' ? 'onchain' : method === 'external-lightning' ? 'lightning' : method === 'external-cashu' ? 'cashu' : method)))
const externalToken = ref('')
watch(() => [props.request, props.paymentMethod, props.quote], () => { externalToken.value = '' })
const invoiceQr = ref('')
const paymentUri = computed(() => props.quote?.invoice || (props.quote?.address ? `bitcoin:${props.quote.address}?amount=${((props.quote.price_sats ?? 0) / 100000000).toFixed(8)}` : ''))
watch(paymentUri, async invoice => {
  invoiceQr.value = ''
  if (!invoice) return
  try {
    const qr = await QRCode.toDataURL(invoice, {width:256,margin:2})
    if (paymentUri.value === invoice) invoiceQr.value = qr
  } catch { /* The full invoice remains available to copy. */ }
}, {immediate:true})
const modal = ref<HTMLElement | null>(null)
const overlay = ref<HTMLDialogElement | null>(null)
function syncOverlay() {
  if (props.request && !overlay.value?.open) overlay.value?.showModal()
  else if (!props.request) overlay.value?.close()
}
watch(() => props.request, syncOverlay, { flush: 'post' })
onMounted(syncOverlay)
useModalKeyboard(modal, computed(() => Boolean(props.request)), () => emit('cancel'))
const customerError = computed(() => /whole|fee limit|token|insufficient|balance/i.test(props.error) && !/original|recover|identifier|binding/i.test(props.error) ? 'Check your wallet balance and payment details, then try again.' : 'We couldn’t connect. Try again.')
const busy = computed(() => props.phase === 'preparing' || props.phase === 'loading' || props.phase === 'paying')
</script>
