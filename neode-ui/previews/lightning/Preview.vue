<script setup lang="ts">
import LightningChannelsPanel from '../../src/components/LightningChannelsPanel.vue'
</script>
<template>
  <main class="min-h-screen p-5 md:p-10 text-white" style="background: radial-gradient(ellipse at top, #24364b, #0b101b 70%)">
    <div class="max-w-4xl mx-auto">
      <div class="mb-6 p-4 rounded-xl border border-amber-400/30 bg-amber-500/10">
        <h1 class="text-xl font-bold mb-2">Lightning flow — interactive preview</h1>
        <p class="text-sm text-white/70">Simulated empty node. No connection to yaya, no payments, and no real orders. Click “Buy inbound channel” to preview preparation and the portal handoff. Self-funding remains available below.</p>
      </div>
      <LightningChannelsPanel />
    </div>
  </main>
</template>
