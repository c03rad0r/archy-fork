<script setup lang="ts">
import { computed } from 'vue'
import { osUpdatePresentation } from '@/utils/osUpdateStatus'

const props = defineProps<{ status?: unknown }>()
const view = computed(() => osUpdatePresentation(props.status))
</script>

<template>
  <section class="glass-card p-6 mb-6" data-testid="os-update-status" aria-live="polite">
    <h2 class="text-lg font-semibold text-white mb-2">Debian packages &amp; kernel</h2>
    <p class="text-sm font-medium text-white">{{ view.label }}</p>
    <dl class="grid grid-cols-1 sm:grid-cols-2 gap-3 mt-4 text-sm">
      <div><dt class="text-white/60">Installed OS</dt><dd class="text-white break-words">{{ view.installedOs }}</dd></div>
      <div><dt class="text-white/60">Installed target kernel</dt><dd class="text-white break-words">{{ view.installedKernel }}</dd></div>
      <div><dt class="text-white/60">Running kernel</dt><dd class="text-white break-words">{{ view.runningKernel }}</dd></div>
      <div><dt class="text-white/60">Reboot required</dt><dd class="text-white">{{ view.rebootRequired }}</dd></div>
      <div><dt class="text-white/60">Post-boot verification</dt><dd class="text-white">{{ view.postBootVerified }}</dd></div>
    </dl>
    <p class="text-xs text-white/70 mt-3">{{ view.action }}</p>
  </section>
</template>
