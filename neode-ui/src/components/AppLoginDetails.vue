<template>
  <section v-if="eligible" :class="toolbar ? 'shrink-0 z-30' : compact ? 'shrink-0 border-b border-white/10 px-3 py-2' : 'glass-card p-6'">
    <div v-if="!initiallyOpen" class="flex items-center justify-between gap-3">
      <span v-if="open && !toolbar" class="text-sm font-medium text-white/80">Login details</span>
      <button type="button" class="glass-button inline-flex items-center justify-center px-3 py-2 text-sm" :class="toolbar ? 'min-h-11 min-w-11 md:min-h-0 md:min-w-0' : ''" :aria-label="open ? 'Hide login details' : toolbar ? 'Login details' : 'Show login details'" :aria-expanded="open" @click="open ? hide() : reveal()">
        <svg v-if="toolbar" class="h-6 w-6 md:hidden" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" aria-hidden="true"><circle cx="12" cy="8" r="3" /><path d="M5 21v-2a7 7 0 0 1 14 0v2" stroke-linecap="round" /></svg>
        <span :class="toolbar ? 'sr-only md:not-sr-only' : ''">{{ open ? 'Hide login details' : toolbar ? 'Login details' : 'Show login details' }}</span>
      </button>
    </div>
    <div v-if="open" :class="toolbar ? ['absolute right-3 w-[calc(100%-1.5rem)] max-w-lg max-h-[calc(100dvh-120px)] overflow-y-auto rounded-xl border border-white/20 bg-[#171521] p-4 pt-12 shadow-2xl', placement === 'above' ? 'bottom-full mb-2' : 'top-full mt-2'] : initiallyOpen ? 'relative' : 'relative mt-3 pt-10'" aria-live="polite">
      <button v-if="!initiallyOpen" type="button" aria-label="Close login details" class="absolute right-2 top-2 flex h-9 w-9 items-center justify-center rounded-lg text-white/70 hover:bg-white/10" @click="hide">
        <svg class="h-5 w-5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="m6 6 12 12M18 6 6 18" stroke-linecap="round" /></svg>
      </button>
      <p v-if="loading" class="text-sm text-white/60">Loading login details…</p>
      <div v-else-if="error" role="alert" class="text-sm text-red-300">
        <p>{{ error }}</p>
        <a v-if="dashboardHref" :href="dashboardHref" class="glass-button mt-2 inline-block px-3 py-2">Open app details on the dashboard</a>
        <button v-else type="button" class="glass-button mt-2 px-3 py-2" @click="reveal">Try again</button>
      </div>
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
        <p v-if="credentials.length && !initiallyOpen" class="mt-2 text-xs text-white/50">Keep this open to copy each field into the app. Hide it when you’re finished.</p>
      </template>
    </div>
  </section>
</template>

<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { hasAppCredentialDetails } from '@/views/apps/appCredentials'
import { appLaunchPolicyLoaded, ensureAppLaunchPolicy } from '@/views/discover/curatedApps'
import { fetchPackageCredentials } from '@/api/packageCredentials'
import { useAuthStore } from '@/stores/auth'
import type { AppCredential } from '@/types/api'

const props = defineProps<{ appId: string; compact?: boolean; toolbar?: boolean; initiallyOpen?: boolean; placement?: 'above' | 'below' }>()
const emit = defineEmits<{ empty: [] }>()
const auth = useAuthStore()
const eligible = computed(() => hasAppCredentialDetails(props.appId, props.toolbar))
const open = ref(false)
const loading = ref(false)
const credentials = ref<AppCredential[]>([])
const error = ref('')
const dashboardHref = ref('')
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
  dashboardHref.value = ''
}
async function reveal() {
  if (!eligible.value || loading.value || auth.sessionClosed) return
  hide()
  const request = new AbortController()
  controller = request
  open.value = true
  loading.value = true
  try {
    const result = await fetchPackageCredentials(props.appId, { signal: request.signal })
    if (controller === request && !auth.sessionClosed) {
      credentials.value = result.credentials ?? []
      if (props.initiallyOpen && credentials.value.length === 0) emit('empty')
    }
  } catch (cause) {
    if (controller !== request || auth.sessionClosed) return
    const message = cause instanceof Error ? cause.message : 'Could not show login details'
    if (message === 'Native signing and Cloud registration from app origins require the dashboard consent bridge') {
      error.value = 'Open this app on the main dashboard to view its login details.'
      const url = new URL(window.location.origin)
      if (url.port && ['http:', 'https:'].includes(url.protocol)) {
        url.port = ''
        url.pathname = '/dashboard/apps/' + encodeURIComponent(props.appId)
        dashboardHref.value = url.href
      }
    } else {
      error.value = message
    }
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
watch(() => props.appId, () => { if (!auth.sessionClosed && !appLaunchPolicyLoaded()) void ensureAppLaunchPolicy() }, { immediate: true })
watch(() => [props.appId, props.initiallyOpen] as const, () => {
  hide()
  if (props.initiallyOpen) void reveal()
}, { immediate: true })
watch(eligible, allowed => { if (!allowed) hide() })
watch(() => auth.sessionClosed, closed => { if (closed) hide() })
onBeforeUnmount(hide)
</script>
