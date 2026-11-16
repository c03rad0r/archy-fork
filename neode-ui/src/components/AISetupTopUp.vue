<template>
  <div class="space-y-3" data-testid="ai-inline-top-up">
    <PaymentSuccessPane v-if="received" :amount="receivedAmount" verb="RECEIVED" method-label="Ecash · Lightning top-up" :note="demo ? 'Preview payment — no real funds moved.' : 'Payment received as ecash.'" @done="emit('continue')" />
    <template v-else>
    <p class="text-sm text-white/60">Choose an amount in your Lightning wallet. Your payment arrives here as ecash.</p>
    <button v-if="!address" class="glass-button rounded-lg px-4 py-3 text-sm text-white w-full" :disabled="loading" @click="loadAddress">{{ loading ? 'Preparing payment code…' : 'Top up with Lightning' }}</button>
    <template v-else>
      <p v-if="demo" class="text-sm text-amber-200" role="status">Preview: 1,000 sats will arrive automatically. No payment needed.</p>
      <div class="rounded-xl bg-white p-3 w-fit mx-auto"><canvas ref="canvas" aria-label="Lightning payment address QR code" class="max-w-full" /></div>
      <p class="text-xs text-white/70 break-all text-center">{{ address }}</p>
      <div class="flex justify-center"><CopyButton :value="address" label="Copy Lightning address" /></div>
      <p role="status" class="text-sm text-center" :class="received ? 'text-emerald-300' : 'text-white/60'">{{ received ? 'Payment received as ecash.' : pending ? 'Payment found. Finishing the ecash claim…' : 'Waiting for your payment…' }}</p>
      <button v-if="error" class="text-sm text-white underline" :disabled="checking" @click="checkPayment">Check payment again</button>
    </template>
    <p v-if="error" role="alert" class="text-sm text-amber-200">{{ error }}</p>
    </template>
  </div>
</template>
<script setup lang="ts">
import { nextTick, onBeforeUnmount, ref, watch } from 'vue'
import { rpcClient } from '@/api/rpc-client'
import PaymentSuccessPane from './PaymentSuccessPane.vue'
import CopyButton from './CopyButton.vue'
const props = defineProps<{ active: boolean; autoStart?: boolean }>()
const emit = defineEmits<{ received: []; continue: [] }>()
const address = ref('')
const demo = ref(false)
const canvas = ref<HTMLCanvasElement | null>(null)
const loading = ref(false)
const checking = ref(false)
const pending = ref(false)
const received = ref(false)
const receivedAmount = ref(0)
const error = ref('')
let timer: ReturnType<typeof setTimeout> | undefined
let generation = 0
let disposed = false
let watchStartedAt = 0
let lastReceipt = 0
function stop() { generation++; clearTimeout(timer); timer = undefined }
function schedule() {
  clearTimeout(timer)
  if (!disposed && props.active && address.value && !received.value) timer = setTimeout(() => void checkPayment(), 3000)
}
async function loadAddress() {
  if (loading.value || !props.active) return
  loading.value = true; error.value = ''
  const run = generation
  try {
    const result = await rpcClient.call<{ address?: string; demo?: boolean }>({ method: 'wallet.ecash-lnaddress', timeout: 60000 })
    if (run !== generation || !props.active) return
    if (!result.address) throw new Error('Address unavailable')
    address.value = result.address
    demo.value = result.demo === true
    watchStartedAt = Math.floor(Date.now() / 1000)
    await nextTick()
    try {
      const qr = await import('qrcode')
      if (canvas.value) await qr.toCanvas(canvas.value, address.value, { width: 160, margin: 1, errorCorrectionLevel: 'M' })
    } catch { /* The copyable address remains usable without the QR renderer. */ }
    void checkPayment()
  } catch {
    if (run === generation) error.value = 'Could not prepare the Lightning address. Check the node connection and ecash wallet setup, then retry.'
  } finally {
    loading.value = false
    if (!disposed && props.active && props.autoStart && !address.value && run !== generation) void loadAddress()
  }
}
async function checkPayment() {
  if (checking.value || !props.active || !address.value || received.value) return
  checking.value = true
  const run = generation
  try {
    const result = await rpcClient.call<{ received_sats?: number; failed_count?: number; receipt_id?: number; receipt_sats?: number; receipt_at?: number }>({ method: 'wallet.ecash-lnaddress-claim', timeout: 90000 })
    if (run !== generation || !props.active) return
    const now = Math.floor(Date.now() / 1000)
    const recentReceipt = (result.receipt_id ?? 0) > 0 && result.receipt_id !== lastReceipt
      && (result.receipt_at ?? 0) >= watchStartedAt - 1
      && now - (result.receipt_at ?? 0) >= 0 && now - (result.receipt_at ?? 0) <= 180
    if (result.receipt_id) lastReceipt = result.receipt_id
    pending.value = (result.failed_count ?? 0) > 0
    error.value = ''
    if ((result.received_sats ?? 0) > 0 || (recentReceipt && (result.receipt_sats ?? 0) > 0)) {
      receivedAmount.value = (result.received_sats ?? 0) > 0 ? result.received_sats! : result.receipt_sats!
      received.value = true
      emit('received')
    }
  } catch {
    if (run === generation) error.value = 'Payment status is unavailable. We will keep checking; do not pay again if you already paid.'
  } finally {
    checking.value = false
    // A request from the previous visible session may have finished after reopening.
    schedule()
  }
}
watch(() => [props.active, props.autoStart], ([active, autoStart]) => {
  if (!active) stop()
  else if (autoStart && !address.value) void loadAddress()
  else if (address.value && !received.value) { watchStartedAt = Math.floor(Date.now() / 1000); schedule() }
}, { immediate: true })
onBeforeUnmount(() => { disposed = true; stop() })
</script>
