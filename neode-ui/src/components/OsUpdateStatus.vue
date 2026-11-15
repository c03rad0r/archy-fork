<script setup lang="ts">
import { computed } from 'vue'
import { osUpdatePresentation, type HostOsInfo } from '@/utils/osUpdateStatus'

const props = defineProps<{ status?: unknown; host?: HostOsInfo | null; showHostInfo?: boolean; checking?: boolean; error?: string }>()
defineEmits<{ refresh: [] }>()
const view = computed(() => osUpdatePresentation(props.status))
</script>

<template>
  <section class="glass-card p-6 mb-6" data-testid="os-update-status" aria-live="polite">
    <h2 class="text-lg font-semibold text-white mb-2">Debian packages &amp; kernel</h2>
    <p class="text-sm text-white/70 mb-4">Application updates replace Archipelago. Debian package updates are handled separately by the OS updater. Installing a kernel does not activate it: the running kernel changes after a reboot and must then be verified.</p>
    <p class="text-sm font-medium text-white">{{ view.label }}</p>
    <dl class="grid grid-cols-1 sm:grid-cols-2 gap-3 mt-4 text-sm">
      <div><dt class="text-white/60">Installed OS</dt><dd class="text-white break-words">{{ host?.available && host.os ? host.os : view.installedOs }}</dd></div>
      <div><dt class="text-white/60">Installed target kernel</dt><dd class="text-white break-words">{{ view.installedKernel }}</dd></div>
      <div><dt class="text-white/60">Running kernel</dt><dd class="text-white break-words">{{ host?.available && host.running_kernel ? host.running_kernel : view.runningKernel }}</dd></div>
      <div><dt class="text-white/60">Reboot required</dt><dd class="text-white">{{ view.rebootRequired }}</dd></div>
      <div><dt class="text-white/60">Post-boot verification</dt><dd class="text-white">{{ view.postBootVerified }}</dd></div>
    </dl>
    <p class="text-xs text-white/70 mt-3">{{ view.action }}</p>
    <div v-if="showHostInfo" class="mt-5 border-t border-white/10 pt-4">
      <p class="text-sm text-white/80">Available Debian package updates (cached):
        <strong>{{ host?.available && typeof host.cached_package_updates === 'number' ? host.cached_package_updates : 'Unknown' }}</strong>
      </p>
      <p class="text-xs text-white/60 mt-1">Reads the node’s existing package lists. This check does not download new lists, install packages or restart the node.</p>
      <p v-if="error" class="text-sm text-red-300 mt-2" role="alert">{{ error }}</p>
      <div class="mt-3 flex sm:justify-end">
        <button class="glass-button w-full sm:w-auto px-4 py-2 text-sm disabled:opacity-50" :disabled="checking" @click="$emit('refresh')">
          {{ checking ? 'Checking…' : 'Check package cache' }}
        </button>
      </div>
    </div>
  </section>
</template>
