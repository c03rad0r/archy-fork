<template>
  <div class="text-center" role="status" aria-live="polite" data-testid="signer-code-prompt">
    <p class="text-base text-white/90 mb-3">{{ t('signer.code.check') }}</p>
    <p
      class="text-5xl font-mono font-semibold tracking-[0.3em] text-orange-300 mb-4 select-all"
      data-testid="signer-code"
      :aria-label="t('signer.code.aria', { digits: code.split('').join(' ') })"
    >{{ code }}</p>
    <p class="text-base text-white/90 mb-3 -mt-2">{{ t('signer.code.then') }}</p>
    <p class="text-sm text-white/80 mb-2">{{ t('signer.code.minute') }}</p>
    <p class="text-sm font-medium text-orange-200">{{ t('signer.code.deny') }}</p>
  </div>
</template>

<script setup lang="ts">
import { useI18n } from 'vue-i18n'

defineProps<{ code: string }>()
const { t } = useI18n()
</script>
