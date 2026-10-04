<template>
  <div class="space-y-4" data-testid="linked-signer-offer">
    <template v-if="!started">
      <p class="text-sm text-green-300" role="status">{{ t('signer.link.linkedBody', { name: identity.name }) }}</p>
      <form v-if="askPassword" class="space-y-4" @submit.prevent="enrol">
        <div>
          <label for="offer-signer-password" class="block text-sm font-medium text-white/80 mb-2">{{ t('signer.settings.password') }}</label>
          <input
            id="offer-signer-password"
            v-model="password"
            type="password"
            required
            autocomplete="current-password"
            class="w-full px-3 py-2 rounded-lg bg-white/10 text-white border border-white/20 focus:border-orange-500 focus:ring-1 focus:ring-orange-500"
          />
        </div>
        <p v-if="error" class="text-sm text-red-400" role="alert">{{ error }}</p>
        <div class="flex gap-3">
          <button
            type="submit"
            :disabled="!password"
            class="flex-1 px-4 py-2 rounded-lg glass-button glass-button-warning font-medium disabled:opacity-50 disabled:cursor-not-allowed"
          >{{ t('common.continue') }}</button>
          <button type="button" class="px-4 py-2 rounded-lg glass-button font-medium" @click="emit('close')">{{ t('signer.link.notNow') }}</button>
        </div>
      </form>
      <div v-else class="flex gap-3">
        <button
          type="button"
          class="flex-1 px-4 py-2 rounded-lg glass-button glass-button-warning font-medium"
          data-testid="use-signer-to-log-in"
          @click="askPassword = true"
        >{{ t('signer.link.useToLogin') }}</button>
        <button type="button" class="px-4 py-2 rounded-lg glass-button font-medium" data-testid="linked-signer-not-now" @click="emit('close')">{{ t('signer.link.notNow') }}</button>
      </div>
    </template>
    <template v-else>
      <SignerEnrolProgress :approval="approval" />
      <button
        type="button"
        class="w-full px-4 py-2 rounded-lg bg-white/10 text-white font-medium hover:bg-white/20 transition-colors"
        data-testid="linked-signer-offer-close"
        @click="cancelOrClose"
      >{{ busy ? t('common.cancel') : (done ? t('signer.settings.done') : t('signer.settings.close')) }}</button>
    </template>
  </div>
</template>

<script setup lang="ts">
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { signerApi, type EnrolFinish, type LinkedIdentity } from '@/api/signer-login'
import { useSignerApproval } from '@/composables/useSignerApproval'
import SignerEnrolProgress from '@/components/signer/SignerEnrolProgress.vue'

/** Offered right after a signer is linked: the same enrolment Settings uses,
 *  for the identity that was just created. The password is held in memory only
 *  and cleared once the enrolment has gone through (Try again needs it). */
const props = defineProps<{ identity: LinkedIdentity }>()
const emit = defineEmits<{ close: [] }>()
const { t } = useI18n()

const askPassword = ref(false)
const password = ref('')
const error = ref('')
const started = ref(false)

const approval = useSignerApproval<EnrolFinish>(
  () => signerApi.enrolStart(props.identity.id, password.value),
  (attemptId, signal) => signerApi.enrolFinish(attemptId, signal),
  'enrolled',
  { enrol: true },
)

const busy = computed(() => approval.phase.value === 'waiting' || approval.phase.value === 'starting')
const done = computed(() => approval.phase.value === 'approved' || approval.late.value?.ok === true)

async function enrol() {
  if (!password.value) return
  started.value = true
  error.value = ''
  const res = await approval.run()
  if (res) password.value = ''
  else if (approval.phase.value === 'failed' && !approval.reachedWaiting.value) {
    // Refused before the signer was asked (wrong password, busy): back to the form.
    started.value = false
    error.value = approval.error.value
  }
}

/** Cancel while the signer is being asked only hides the prompt; close ends it. */
function cancelOrClose() {
  if (busy.value) {
    approval.cancel()
    return
  }
  approval.reset()
  emit('close')
}
</script>
