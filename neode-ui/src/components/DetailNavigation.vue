<template>
  <div ref="header" class="detail-navigation mb-6 flex items-center gap-4" :class="{ 'detail-navigation-scrolled': contentUnderHeader }">
    <BackButton :label="label" inline desktop-margin="mb-0" @click="$emit('back')" />
    <slot />
  </div>
</template>
<script setup lang="ts">
import { ref } from 'vue'
import BackButton from './BackButton.vue'
import { useStickyAppsHeader } from '@/composables/useStickyAppsHeader'
defineProps<{ label: string }>()
defineEmits<{ back: [] }>()
const header = ref<HTMLElement | null>(null)
const { contentUnderHeader } = useStickyAppsHeader(header)
</script>
<style>
.detail-navigation > .detail-page-tabs { margin-bottom: 0; min-width: 0; }
@media (min-width: 768px) {
  .detail-navigation > .detail-page-tabs { flex-shrink: 0; }
  .detail-navigation { gap: 12px; position: sticky; top: 0; z-index: 35; }
  .detail-navigation-scrolled .node-identity-toolbar > .glass-card,
  .detail-navigation-scrolled .mode-switcher,
  .detail-navigation-scrolled .detail-back-button { background: rgba(10,10,10,.95); backdrop-filter: blur(12px); }
}
</style>
