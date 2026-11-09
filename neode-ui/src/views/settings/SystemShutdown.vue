<script setup lang="ts">
import { nextTick, ref } from 'vue'
import { rpcClient } from '@/api/rpc-client'
import BaseModal from '@/components/BaseModal.vue'

const confirming = ref(false)
const password = ref('')
const busy = ref(false)
const requested = ref(false)
const error = ref('')
const passwordInput = ref<HTMLInputElement | null>(null)

async function openConfirmation() {
  if (busy.value || requested.value) return
  password.value = ''
  error.value = ''
  confirming.value = true
  await nextTick()
  passwordInput.value?.focus()
}

function cancel() {
  if (busy.value) return
  confirming.value = false
  password.value = ''
  error.value = ''
}

async function shutdown() {
  if (!confirming.value || busy.value || requested.value || !password.value) return
  busy.value = true
  error.value = ''
  try {
    const result = await rpcClient.call<{ shutdown_requested: boolean }>({
      method: 'system.shutdown', params: { confirm: true, password: password.value },
    })
    if (result.shutdown_requested !== true) throw new Error('Shutdown was not acknowledged.')
    requested.value = true
    confirming.value = false
  } catch (e) {
    error.value = e instanceof Error ? e.message : 'Could not confirm the shutdown request. Check the node before retrying.'
  } finally {
    password.value = ''
    busy.value = false
  }
}
</script>

<template>
  <section class="glass-card px-6 py-6 mb-6" aria-labelledby="shutdown-title">
    <div class="flex flex-col md:flex-row md:items-center md:justify-between gap-3">
      <div>
        <h2 id="shutdown-title" class="text-xl font-semibold text-white/96 mb-1">Power off</h2>
        <p class="text-sm text-white/60">Shut down this node and let running apps stop gracefully.</p>
      </div>
      <button class="glass-button px-6 py-2 rounded-lg text-sm w-full md:w-auto shrink-0"
        :disabled="busy || requested" @click="openConfirmation">
        {{ requested ? 'Shutdown requested' : 'Power off' }}
      </button>
    </div>
    <p v-if="requested" role="status" class="text-sm text-white/70 mt-4">
      Shutdown requested. Wait until the machine is off before disconnecting power.
      Use its power button to start it again.
    </p>
  </section>

  <BaseModal :show="confirming" title="Power off this node?" trap-focus z-index="z-[3100]" @close="cancel">
      <form @submit.prevent="shutdown">
        <p class="text-sm text-white/60 mb-4">Apps and connections will become unavailable. You will need physical access to turn the node back on.</p>
        <label for="shutdown-password" class="block text-sm text-white/80 mb-2">Confirm your password</label>
        <input id="shutdown-password" ref="passwordInput" v-model="password" type="password"
          autocomplete="current-password" :disabled="busy" required
          class="w-full px-3 py-2 rounded-lg bg-white/10 text-white border border-white/20 focus:border-orange-500 focus:ring-1 focus:ring-orange-500 mb-4" />
        <p v-if="error" role="alert" class="text-sm text-red-400 mb-3">{{ error }}</p>
        <div class="flex gap-3 justify-end">
          <button type="button" class="glass-button" :disabled="busy" @click="cancel">Cancel</button>
          <button type="submit" class="glass-button glass-button-danger px-6" :disabled="busy || !password">
            {{ busy ? 'Requesting shutdown…' : 'Confirm power off' }}
          </button>
        </div>
      </form>
  </BaseModal>
</template>
