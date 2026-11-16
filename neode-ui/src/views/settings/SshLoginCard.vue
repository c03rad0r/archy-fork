<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { rpcClient } from '@/api/rpc-client'

interface SshKey { label: string; fingerprint: string }
interface SshAccess { owner: string; password_login: boolean; keys: SshKey[] }
const status = ref<SshAccess | null>(null)
const loading = ref(true)
const saving = ref(false)
const error = ref('')
const label = ref('')
const publicKey = ref('')

async function refresh() {
  loading.value = true
  error.value = ''
  try {
    status.value = await rpcClient.call<SshAccess>({ method: 'system.ssh-access.get' })
  } catch (e) {
    error.value = e instanceof Error ? e.message : 'Could not read SSH login settings'
  } finally { loading.value = false }
}

async function change(method: string, params: Record<string, unknown>) {
  saving.value = true
  error.value = ''
  try {
    status.value = await rpcClient.call<SshAccess>({ method, params, timeout: 30_000 })
    return true
  } catch (e) {
    error.value = e instanceof Error ? e.message : 'SSH settings were not changed'
    return false
  } finally { saving.value = false }
}

async function addKey() {
  if (await change('system.ssh-access.add-key', { public_key: publicKey.value.trim(), label: label.value.trim() })) {
    publicKey.value = ''
    label.value = ''
  }
}
onMounted(refresh)
</script>

<template>
  <section class="glass-card px-6 py-6 mb-6 min-w-0" aria-labelledby="ssh-login-title">
    <h2 id="ssh-login-title" class="text-xl font-semibold text-white/96">SSH login</h2>
    <p class="text-sm text-white/60 mt-1">Manage login for this node’s owner account. SSH over mesh controls network access separately.</p>
    <p v-if="loading" class="text-sm text-white/60 mt-3">Loading SSH settings…</p>
    <div v-if="error" role="alert" class="text-sm text-red-300 mt-3 break-words">
      {{ error }}
      <button v-if="!status" class="underline ml-2" :disabled="loading" @click="refresh">Retry</button>
    </div>
    <template v-if="status">
      <p class="mt-4 text-sm text-white/80">SSH username: <code>{{ status.owner }}</code></p>
      <div class="flex flex-wrap items-center justify-between gap-3 mt-4">
        <div>
          <h3 class="font-medium text-white">Password login</h3>
          <p class="text-sm text-white/60">Uses {{ status.owner }}’s operating-system password.</p>
        </div>
        <button type="button" role="switch" :aria-checked="status.password_login" aria-label="Password SSH login"
          class="glass-button px-4 py-2 text-sm" :disabled="saving"
          @click="change('system.ssh-access.set-password', { enabled: !status.password_login })">
          {{ status.password_login ? 'Enabled — disable' : 'Disabled — enable' }}
        </button>
      </div>
      <h3 class="mt-6 font-medium text-white">Public SSH keys</h3>
      <p class="text-sm text-white/60 mt-1">Keys added here work for {{ status.owner }}. Existing keys added outside this page are preserved.</p>
      <p v-if="!status.keys.length" class="text-sm text-white/50 mt-3">No keys added here yet.</p>
      <ul v-else class="mt-3 space-y-3">
        <li v-for="key in status.keys" :key="key.fingerprint" class="flex items-start gap-3">
          <div class="min-w-0 flex-1">
            <p class="text-sm text-white">{{ key.label || 'SSH key' }}</p>
            <code class="block text-xs text-white/60 break-all">{{ key.fingerprint }}</code>
          </div>
          <button type="button" class="glass-button px-3 py-2 text-sm" :disabled="saving"
            :aria-label="`Remove SSH key ${key.label || key.fingerprint}`"
            @click="change('system.ssh-access.remove-key', { fingerprint: key.fingerprint })">Remove</button>
        </li>
      </ul>
      <form class="mt-4 space-y-3" @submit.prevent="addKey">
        <label class="block text-sm text-white/80" for="ssh-key-label">Key label</label>
        <input id="ssh-key-label" v-model="label" maxlength="80" placeholder="My laptop" :disabled="saving"
          class="w-full min-w-0 bg-white/10 border border-white/20 rounded-lg p-2 text-white" />
        <label class="block text-sm text-white/80" for="ssh-public-key">Public key (.pub)</label>
        <textarea id="ssh-public-key" v-model="publicKey" rows="3" maxlength="3000" required
          placeholder="ssh-ed25519 AAAA…" :disabled="saving" spellcheck="false"
          class="w-full min-w-0 bg-white/10 border border-white/20 rounded-lg p-2 text-sm font-mono text-white" />
        <button type="submit" class="glass-button px-4 py-2 text-sm" :disabled="saving || !publicKey.trim()">
          {{ saving ? 'Saving…' : 'Add public key' }}
        </button>
      </form>
    </template>
  </section>
</template>
