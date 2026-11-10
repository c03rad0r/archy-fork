<template>
  <BaseModal
    :show="!!state"
    :contained="!!scope"
    title="Confirm with your password"
    z-index="z-[20000]"
    trap-focus
    @close="cancel"
  >
    <form id="fresh-authorization-form" class="space-y-4" @submit.prevent="submit">
      <p class="text-sm text-white/80">{{ state?.title }}</p>
      <dl v-if="state?.details.length" class="text-sm space-y-2">
        <div v-for="detail in state.details" :key="detail.label" class="flex flex-wrap gap-x-2">
          <dt class="text-white/60">{{ detail.label }}:</dt>
          <dd class="text-white break-all">{{ detail.value }}</dd>
        </div>
      </dl>
      <p class="text-xs text-white/60">This authorizes only the operation you just requested. Cancel to change its details.</p>
      <div>
        <label for="fresh-authorization-password" class="block text-sm text-white/80 mb-1">Node password</label>
        <input
          id="fresh-authorization-password" ref="passwordInput" v-model="password"
          type="password" autocomplete="current-password" required :disabled="state?.busy"
          class="w-full rounded-lg bg-white/10 border border-white/20 p-3 text-white"
        />
      </div>
      <div>
        <label for="fresh-authorization-code" class="block text-sm text-white/80 mb-1">Authenticator code (if enabled)</label>
        <input
          id="fresh-authorization-code" v-model="code" type="text" inputmode="numeric"
          autocomplete="one-time-code" maxlength="6" :disabled="state?.busy"
          class="w-full rounded-lg bg-white/10 border border-white/20 p-3 text-white"
        />
        <p class="mt-1 text-xs text-white/60">If you just used a code, wait for the next one.</p>
      </div>
      <p v-if="state?.error" role="alert" class="text-sm text-red-400">{{ state.error }}</p>
    </form>
    <template #footer>
      <div class="flex gap-2">
        <button type="button" class="flex-1 rounded-lg bg-white/10 px-4 py-2.5 text-white" @click="cancel">Cancel</button>
        <button
          type="submit" form="fresh-authorization-form" :disabled="!password || state?.busy"
          class="flex-1 glass-button rounded-lg px-4 py-2.5 disabled:opacity-50"
        >{{ state?.busy ? 'Checking…' : 'Authorize' }}</button>
      </div>
    </template>
  </BaseModal>
</template>

<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, watch } from 'vue'
import BaseModal from '@/components/BaseModal.vue'
import {
  freshAuthorizationState, cancelFreshAuthorizationForScope, type FreshAuthorizationScope,
  registerFreshAuthorizationUI, submitFreshAuthorization,
} from '@/services/freshAuthorization'

const props = defineProps<{ scope?: FreshAuthorizationScope }>()
const state = computed(() => freshAuthorizationState.value?.scope === props.scope ? freshAuthorizationState.value : null)
const cancel = () => cancelFreshAuthorizationForScope(props.scope)
const password = ref('')
const code = ref('')
const passwordInput = ref<HTMLInputElement | null>(null)
let unregister = registerFreshAuthorizationUI(props.scope)
watch(() => props.scope, scope => {
  unregister()
  unregister = registerFreshAuthorizationUI(scope)
}, { flush: 'sync' })
onBeforeUnmount(() => unregister())
watch(() => state.value?.requestId, async (requestId) => {
  password.value = ''
  code.value = ''
  if (requestId) {
    await nextTick()
    if (state.value?.requestId === requestId) passwordInput.value?.focus()
  }
}, { flush: 'sync' })

function submit() {
  const current = state.value
  if (!password.value || !current || current.busy) return
  const proof = submitFreshAuthorization(password.value, code.value.trim(), current.requestId, props.scope)
  // Do not retain proof in the form while the request or original operation runs.
  password.value = ''
  code.value = ''
  void proof
}
</script>
