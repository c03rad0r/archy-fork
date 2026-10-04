<template>
  <div data-testid="signer-login-panel">
    <SignerCodePrompt v-if="approval.phase.value === 'waiting'" :code="approval.code.value" />

    <!-- Cancelled, but the node may still be asking the signer -->
    <div v-if="approval.waitingInBackground.value" class="text-center space-y-1 mb-3" role="status" data-testid="signer-still-asking">
      <p class="text-sm font-medium text-orange-200">{{ t('signer.login.cancelled') }}</p>
      <p class="text-sm text-white/75">{{ t('signer.login.cancelledWatching') }}</p>
    </div>

    <!-- An approval that arrived after the owner cancelled: the page stays put -->
    <div v-if="lateApproved" class="space-y-3 text-center mb-3" role="alert" data-testid="signer-late-approved">
      <p class="text-sm text-orange-200">{{ t('signer.login.lateApproved') }}</p>
      <button
        class="w-full glass-button glass-button-warning px-6 py-3 rounded-lg font-medium"
        data-testid="signer-late-continue"
        @click="emit('continue')"
      >{{ t('signer.login.continueDashboard') }}</button>
      <button
        class="w-full text-white/80 text-sm hover:text-white transition-colors py-2"
        data-testid="signer-late-signout"
        @click="emit('signout')"
      >{{ t('signer.login.signOut') }}</button>
    </div>

    <button
      v-if="approval.phase.value === 'waiting' || approval.phase.value === 'approved'"
      :disabled="approval.phase.value === 'approved'"
      class="w-full text-white/75 text-sm hover:text-white transition-colors py-2 mt-2"
      data-testid="signer-cancel"
      @click="emit('cancel')"
    >{{ t('common.cancel') }}</button>
    <button
      v-else-if="!lateApproved"
      :disabled="disabled || approval.phase.value === 'starting' || approval.waitingInBackground.value"
      class="w-full glass-button px-6 py-3 rounded-lg font-medium transition-all hover:bg-black/70 hover:border-white/30 disabled:opacity-50 disabled:cursor-not-allowed"
      :class="{ 'glass-button-warning': warning }"
      data-testid="signer-login-button"
      @click="emit('start')"
    >{{ approval.phase.value === 'starting' ? t('signer.login.asking') : label }}</button>
    <p v-if="showOr" class="mt-3 text-center text-sm text-white/65">{{ t('signer.login.orPassword') }}</p>
  </div>
</template>

<script setup lang="ts">
import { useI18n } from 'vue-i18n'
import SignerCodePrompt from '@/components/signer/SignerCodePrompt.vue'
import type { useSignerApproval } from '@/composables/useSignerApproval'
import type { LoginFinish } from '@/api/signer-login'

defineProps<{
  approval: ReturnType<typeof useSignerApproval<LoginFinish>>
  label: string
  disabled?: boolean
  warning?: boolean
  showOr?: boolean
  lateApproved?: boolean
}>()
const emit = defineEmits<{ start: []; cancel: []; continue: []; signout: [] }>()
const { t } = useI18n()
</script>
