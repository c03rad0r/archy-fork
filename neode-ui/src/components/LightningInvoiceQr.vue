<template>
  <img v-if="src" :src="src" alt="Lightning invoice QR code" class="invoice-qr mx-auto mb-3" />
</template>

<script setup lang="ts">
import { ref, watch } from 'vue'

const props = defineProps<{ invoice: string }>()
const src = ref('')

watch(() => props.invoice, async (invoice, _, onCleanup) => {
  let current = true
  onCleanup(() => { current = false })
  src.value = ''
  if (!invoice) return
  try {
    const QRCode = await import('qrcode')
    const svg = await QRCode.toString(`LIGHTNING:${invoice.toUpperCase()}`, {
      type: 'svg',
      errorCorrectionLevel: 'Q',
      margin: 4,
      color: { dark: '#000000', light: '#ffffff' },
    })
    if (current) src.value = 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(svg)
  } catch {
    // The invoice remains available to copy.
  }
}, { immediate: true })
</script>

<style scoped>
.invoice-qr { width: min(100%, 300px); aspect-ratio: 1; }
@media (max-width: 640px) {
  .invoice-qr { width: min(100%, 400px); }
}
</style>
