<script setup lang="ts">
defineProps<{ kind: 'nodes' | 'visibility' | 'identity' | 'relays' | 'monitoring' | 'federation' }>()
</script>
<template>
  <span class="glass web5-card-icon" aria-hidden="true">
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">
      <g v-if="kind === 'nodes'"><circle cx="12" cy="5" r="2.5" /><circle cx="5" cy="19" r="2.5" /><circle cx="19" cy="19" r="2.5" /><path d="m11 7-5 9m7-9 5 9M8 19h8" /></g>
      <g v-else-if="kind === 'visibility'"><path d="M2 12s3.5-6.5 10-6.5S22 12 22 12s-3.5 6.5-10 6.5S2 12 2 12Z" /><circle cx="12" cy="12" r="3" /></g>
      <g v-else-if="kind === 'identity'"><rect x="3" y="4" width="18" height="16" rx="3" /><circle cx="9" cy="10" r="2" /><path d="M6 16c0-3 6-3 6 0m3-7h3m-3 4h3m-3 4h2" /></g>
      <g v-else-if="kind === 'relays'"><path d="M2 8a16 16 0 0 1 20 0M5.5 11.5a10.5 10.5 0 0 1 13 0M9 15a5 5 0 0 1 6 0" /><circle cx="12" cy="19" r=".75" fill="currentColor" /></g>
      <g v-else-if="kind === 'monitoring'"><rect x="2.5" y="4" width="19" height="14" rx="3" /><path d="M5 11h3l2-4 4 8 2-4h3M8 21h8m-4-3v3" /></g>
      <g v-else><circle cx="12" cy="12" r="9" /><ellipse cx="12" cy="12" rx="4" ry="9" /><path d="M3 12h18" /></g>
    </svg>
  </span>
</template>
<style scoped>
.web5-card-icon { flex: 0 0 48px; width: 48px; height: 48px; display: inline-flex; align-items: center; justify-content: center; border-radius: 12px; color: rgba(255,255,255,.85); }
svg { width: 26px; height: 26px; }
</style>
