<script setup lang="ts">
import { computed } from 'vue'
import { useRouter } from 'vue-router'
import BackButton from '@/components/BackButton.vue'
import HardwareMarketplace from '@/components/HardwareMarketplace.vue'
const props = defineProps<{ kind: 'router' | 'phone' | 'lora' }>()
const router = useRouter()
const destination = computed(() => ({
  router: { label: 'Back to OpenWrt', path: '/dashboard/server/openwrt' },
  phone: { label: 'Back to GrapheneOS', path: '/dashboard/setup/non-surveillance-phone' },
  lora: { label: 'Back to Mesh', path: '/dashboard/mesh' },
})[props.kind])
</script>
<template>
  <main class="hardware-products-page">
    <BackButton :label="destination.label" @click="router.push(destination.path)" />
    <HardwareMarketplace :key="kind" :kind="kind" standalone expanded />
  </main>
</template>
<style>
.hardware-products-page { display: flex; flex-direction: column; height: 100%; min-height: 0; }
.hardware-products-page > .detail-back-anchor { flex-shrink: 0; align-self: flex-start; }
.hardware-products-page > .router-marketplace { flex: 1; min-height: 0; height: auto; margin: 0; }
.hardware-products-page .router-marketplace > .glass-card { height: 100%; display: flex; flex-direction: column; min-height: 0; overflow: auto; }
.hardware-products-page .router-marketplace__results { flex: 1; min-height: 0; }
.hardware-products-page .router-marketplace__image,
.hardware-products-page .router-marketplace__card > .device-model { flex: 1; min-height: 120px; object-fit: contain; }
.hardware-products-page .router-marketplace__details { flex: 0 0 auto; }
@media (max-width: 767px) {
  .hardware-products-page .router-marketplace > .glass-card { padding: 12px; overflow: hidden; }
  .hardware-products-page .router-marketplace__results { mask-image: none; }
  .hardware-products-page .relay-search { min-height: 0; padding: 12px 8px; gap: 8px; }
  .hardware-products-page .relay-search__signal { width: 80px; height: 80px; flex-basis: 80px; margin-bottom: 4px; }
  .hardware-products-page .relay-search h3 { font-size: 14px; }
  .hardware-products-page .relay-search p { font-size: 12px; }
  .hardware-products-page .router-marketplace__card { flex-basis: 100%; padding: 10px; gap: 8px; overflow-y: auto; }
  .hardware-products-page .router-marketplace__image,
  .hardware-products-page .router-marketplace__card > .device-model { min-height: 80px; }
  .hardware-products-page .router-marketplace__footer { display: flex; align-items: center; gap: 8px; padding-top: 6px; }
  .hardware-products-page .router-marketplace__price { font-size: 15px; }
  .hardware-products-page .router-marketplace__actions { flex: 1; margin-top: 0; }
  .hardware-products-page .router-marketplace__details > .mt-3 { margin-top: 6px; }
}
</style>
