<template>
  <section :class="toolbar ? 'shrink-0 z-30' : compact ? 'shrink-0 border-b border-white/10 px-3 py-2' : 'glass-card p-6'">
    <div class="flex items-center justify-between gap-3">
      <button v-if="!open" type="button" class="glass-button px-3 py-2 text-sm" @click="reveal">{{ toolbar ? 'Login details' : 'Show login details' }}</button>
      <template v-else>
        <span v-if="!toolbar" class="text-sm font-medium text-white/80">Login details</span>
        <button type="button" class="glass-button px-3 py-2 text-sm" @click="hide">Hide login details</button>
      </template>
    </div>
    <div v-if="open" :class="toolbar ? 'absolute right-3 top-full mt-2 w-[min(32rem,calc(100vw-2rem))] rounded-xl border border-white/20 bg-[#171521] p-4 shadow-2xl' : 'mt-3'" aria-live="polite">
      <p v-if="loading" class="text-sm text-white/60">Waiting for authorization…</p>
      <p v-else-if="error" role="alert" class="text-sm text-red-300">{{ error }}</p>
      <template v-else>
        <p v-if="!credentials.length" class="text-sm text-white/60">No saved login details are available for this app.</p>
        <div v-else class="grid gap-3 sm:grid-cols-2">
          <div v-for="credential in credentials" :key="credential.label" class="min-w-0 rounded-lg border border-white/10 p-2">
            <div class="flex items-center justify-between gap-2">
              <span class="text-xs text-white/70">{{ credential.label }}</span>
              <button type="button" class="glass-button px-2 py-1 text-xs" :aria-label="`Copy ${credential.label}`" @click="copy(credential)">{{ copied === credential.label ? 'Copied' : 'Copy' }}</button>
            </div>
            <input :aria-label="credential.label" :type="credential.sensitive ? 'password' : 'text'" :value="credential.value" readonly autocomplete="off" class="mt-1 w-full bg-transparent font-mono text-sm text-white" />
          </div>
        </div>
        <p v-if="copyError" role="alert" class="text-sm text-red-300">{{ copyError }}</p>
        <p v-if="credentials.length" class="mt-2 text-xs text-white/50">Keep this open to copy each field into the app. Hide it when you’re finished.</p>
      </template>
    </div>
  </section>
</template>

<script setup lang="ts">
import { onBeforeUnmount, ref, watch } from 'vue'
import { fetchPackageCredentials } from '@/api/packageCredentials'
import { useAuthStore } from '@/stores/auth'
import type { AppCredential } from '@/types/api'

const props = defineProps<{ appId: string; compact?: boolean; toolbar?: boolean }>()
const auth = useAuthStore()
const open = ref(false)
const loading = ref(false)
const credentials = ref<AppCredential[]>([])
const error = ref('')
const copied = ref('')
const copyError = ref('')
let controller: AbortController | null = null

function hide() {
  controller?.abort()
  controller = null
  credentials.value = []
  open.value = false
  loading.value = false
  copied.value = ''
  copyError.value = ''
  error.value = ''
}
async function reveal() {
  if (loading.value || auth.sessionClosed) return
  hide()
  const request = new AbortController()
  controller = request
  open.value = true
  loading.value = true
  try {
    const result = await fetchPackageCredentials(props.appId, { signal: request.signal })
    if (controller === request && !auth.sessionClosed) credentials.value = result.credentials ?? []
  } catch (cause) {
    if (controller === request) error.value = cause instanceof Error ? cause.message : 'Could not show login details'
  } finally {
    if (controller === request) loading.value = false
  }
}
async function copy(credential: AppCredential) {
  copyError.value = ''
  try {
    try { await navigator.clipboard.writeText(credential.value) } catch {
      const previous = document.activeElement as HTMLElement | null
      const input = document.createElement('textarea')
      input.value = credential.value
      input.style.position = 'fixed'
      input.style.opacity = '0'
      document.body.appendChild(input)
      try {
        input.select()
        if (!document.execCommand('copy')) throw new Error('Select the field and copy it manually')
      } finally { input.remove(); previous?.focus() }
    }
    if (open.value && credentials.value.includes(credential)) copied.value = credential.label
  } catch (cause) { copyError.value = cause instanceof Error ? cause.message : 'Could not copy this field' }
}
watch(() => props.appId, hide)
watch(() => auth.sessionClosed, closed => { if (closed) hide() })
onBeforeUnmount(hide)
</script>
