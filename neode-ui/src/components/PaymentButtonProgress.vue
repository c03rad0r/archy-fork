<template>
  <span class="inline-flex max-w-full items-center justify-center gap-2" role="status" :aria-label="success ? 'Payment complete' : label">
    <svg v-if="success" class="h-5 w-5 shrink-0" viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <path d="m5 12 4 4L19 6" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round" />
    </svg>
    <svg v-else class="h-5 w-5 shrink-0 animate-spin motion-reduce:animate-none" viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <circle cx="12" cy="12" r="9" stroke="currentColor" stroke-opacity=".28" stroke-width="2" />
      <path d="M12 3a9 9 0 0 1 9 9" stroke="currentColor" stroke-width="2" stroke-linecap="round" />
    </svg>
    <span>{{ success ? 'Paid' : label }}</span>
  </span>
</template>
<script setup lang="ts">
withDefaults(defineProps<{ label?: string; success?: boolean; awaitingBlock?: boolean }>(), {
  label: 'Processing payment…',
  success: false,
  awaitingBlock: false,
})
</script>
