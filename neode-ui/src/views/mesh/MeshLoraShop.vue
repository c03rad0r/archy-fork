<script setup lang="ts">
import { ref } from 'vue'
import DeviceModel from '@/components/DeviceModel.vue'
import HardwareMarketplace from '@/components/HardwareMarketplace.vue'
const shopOpen = ref(false)
</script>

<template>
  <section class="mesh-lora-shop">
    <header>
      <h2 class="text-xl font-semibold text-white">Need a LoRa device</h2>
      <p class="text-sm text-white/60 mt-2">Connect a radio to bring nearby mesh conversations into Archipelago.</p>
    </header>
    <DeviceModel v-if="!shopOpen" model="t-echo" label="LILYGO T-Echo · LoRa handheld" :controls="false" />
    <HardwareMarketplace route-on-buy kind="lora" :expanded="shopOpen" @open="shopOpen = true" @close="shopOpen = false" />
  </section>
</template>

<style scoped>
.mesh-lora-shop { flex: 1; min-height: 0; overflow-y: auto; padding: 24px; display: flex; flex-direction: column; gap: 20px; }
.mesh-lora-shop > .device-model { height: 320px; min-height: 240px; flex: 1 0 240px; }
.mesh-lora-shop > .router-marketplace { flex-shrink: 0; }
.mesh-lora-shop > .router-marketplace--expanded { flex: 1 0 380px; height: auto; }
@media (max-width: 767px) { .mesh-lora-shop { padding: 16px; } }
</style>
