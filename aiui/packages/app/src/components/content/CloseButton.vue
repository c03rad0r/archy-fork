<template>
  <button
    type="button"
    class="content-close-button rounded-lg path-glass-icon transition-colors"
    :class="isDark
      ? 'text-white/70 hover:bg-white/10'
      : 'text-gray-500 hover:bg-black/5 hover:text-gray-800'"
    title="Close"
    aria-label="Close"
    @click="$emit('click')"
  >
    <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
      <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M6 18L18 6M6 6l12 12" />
    </svg>
  </button>
</template>

<script setup lang="ts">
import { useTheme } from '@aiui/app/composables/useTheme'

const { isDark } = useTheme()
defineEmits<{ click: [] }>()
</script>

<style scoped>
/* Keep the glass surface from overriding absolute positioning in the native shell. */
.content-close-button {
  position: absolute;
  top: 0.75rem;
  right: 0.75rem;
  z-index: 10;
  display: flex;
  align-items: center;
  justify-content: center;
  width: 2rem;
  height: 2rem;
  padding: 0;
  flex-shrink: 0;
}
.content-close-button svg { width: 1rem; height: 1rem; flex-shrink: 0; }
</style>
