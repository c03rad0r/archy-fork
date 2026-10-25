<script setup lang="ts">
import { ref, computed, onMounted } from 'vue'
import { rpcClient } from '@/api/rpc-client'
import { useToast } from '@/composables/useToast'

// Routstr over the FIPS mesh. Selling: this node's Routstr Provider app answers
// paid requests from mesh peers (off by default). Buying: AIUI's Routstr
// requests go to one chosen peer instead of the public aggregator, paid from
// the Routstr AI budget above.
interface ProviderSettings {
  provider: string
  openai_model: string
  routstr_peer?: string
}

const toast = useToast()
const loading = ref(true)
const error = ref('')
const selling = ref(false)
const savingSell = ref(false)
const ownNpub = ref<string | null>(null)
const provider = ref<ProviderSettings | null>(null)
const peerDraft = ref('')
const savingPeer = ref(false)
const peerError = ref('')

const savedPeer = computed(() => provider.value?.routstr_peer ?? '')
const peerDraftValid = computed(() => {
  const value = peerDraft.value.trim()
  return value === '' || /^npub1[02-9ac-hj-np-z]{58}$/.test(value)
})

async function refresh() {
  loading.value = true
  error.value = ''
  try {
    const [sell, ai] = await Promise.all([
      rpcClient.call<{ value: { enabled: boolean } | null }>({ method: 'system.settings.get', params: { key: 'routstr_selling' } }),
      rpcClient.call<{ value: ProviderSettings }>({ method: 'system.settings.get', params: { key: 'ai_provider' } }),
    ])
    selling.value = sell.value?.enabled === true
    provider.value = ai.value
    peerDraft.value = ai.value.routstr_peer ?? ''
    if (!ownNpub.value) {
      try {
        const s = await rpcClient.call<{ npub?: string }>({ method: 'fips.status', dedup: true, maxRetries: 1 })
        ownNpub.value = s.npub ?? null
      } catch { /* the mesh address is a hint only */ }
    }
  } catch (e) {
    error.value = e instanceof Error ? e.message : 'Failed to load mesh AI settings'
  } finally {
    loading.value = false
  }
}

async function setSelling(enabled: boolean) {
  savingSell.value = true
  try {
    await rpcClient.call({ method: 'system.settings.set', params: { key: 'routstr_selling', value: JSON.stringify({ enabled }) } })
    selling.value = enabled
    toast.success(enabled ? 'Selling AI to mesh peers' : 'Stopped selling AI to mesh peers')
  } catch (e) {
    toast.error(e instanceof Error ? e.message : 'Could not change selling')
  } finally {
    savingSell.value = false
  }
}

async function savePeer(value: string) {
  if (!provider.value) return
  peerError.value = ''
  const routstr_peer = value.trim()
  if (routstr_peer && !/^npub1[02-9ac-hj-np-z]{58}$/.test(routstr_peer)) {
    peerError.value = 'Enter the seller node’s mesh address: npub1… (63 characters).'
    return
  }
  savingPeer.value = true
  try {
    const next = { ...provider.value, routstr_peer }
    await rpcClient.call({ method: 'system.settings.set', params: { key: 'ai_provider', value: JSON.stringify(next) } })
    provider.value = next
    peerDraft.value = routstr_peer
    toast.success(routstr_peer ? 'Routstr now buys from this mesh peer' : 'Routstr uses the public network again')
  } catch (e) {
    peerError.value = e instanceof Error ? e.message : 'Could not save the peer'
  } finally {
    savingPeer.value = false
  }
}

function copyNpub() {
  if (!ownNpub.value) return
  navigator.clipboard?.writeText(ownNpub.value).then(
    () => toast.success('Mesh address copied'),
    () => toast.error('Copy failed'),
  )
}

onMounted(refresh)
</script>

<template>
  <div class="glass-card px-6 py-6 mb-6">
    <h2 class="text-xl font-semibold text-white/96">AI over the mesh</h2>
    <p class="text-sm text-white/60 mt-1 mb-5">
      Sell this node’s local AI to other nodes on the FIPS mesh, or buy AI from one of them.
      Payments are ecash; the unused part of each payment is returned.
    </p>

    <div v-if="loading" class="text-sm text-white/50 py-3">Loading…</div>
    <div v-else-if="error" class="text-sm text-red-300 py-3">
      {{ error }}
      <button class="ml-2 underline min-h-[44px]" @click="refresh">Retry</button>
    </div>
    <template v-else>
      <section class="rounded-lg bg-white/5 px-4 py-4 mb-4">
        <div class="flex flex-wrap items-start justify-between gap-3">
          <div class="min-w-0 flex-1">
            <div class="flex items-center gap-3">
              <h3 class="text-base font-medium text-white/90">Sell to mesh peers</h3>
              <span
                class="text-xs font-mono px-2 py-0.5 rounded"
                :class="selling ? 'bg-emerald-500/20 text-emerald-300' : 'bg-white/10 text-white/50'"
              >{{ selling ? 'on' : 'off' }}</span>
            </div>
            <p class="text-sm text-white/60 mt-1">
              Needs the Routstr Provider and Local Llama apps. Mesh peers can use only the
              model list and chat; earnings go to this node’s ecash wallet.
            </p>
          </div>
          <button
            class="path-action-button path-action-button--continue px-4 py-2 text-sm shrink-0 min-h-[44px]"
            :disabled="savingSell"
            @click="setSelling(!selling)"
          >{{ savingSell ? 'Saving…' : selling ? 'Stop selling' : 'Start selling' }}</button>
        </div>
        <div v-if="ownNpub" class="mt-3 flex flex-wrap items-center gap-2 text-sm">
          <span class="text-white/50">Buyers enter this node’s mesh address:</span>
          <code class="font-mono text-white/80 break-all">{{ ownNpub }}</code>
          <button class="underline text-white/70 min-h-[44px]" @click="copyNpub">Copy</button>
        </div>
      </section>

      <section class="rounded-lg bg-white/5 px-4 py-4">
        <h3 class="text-base font-medium text-white/90">Buy from a mesh peer</h3>
        <p class="text-sm text-white/60 mt-1 mb-3">
          {{ savedPeer
            ? 'AI chat’s Routstr requests go to this peer over the mesh only.'
            : 'Empty: Routstr uses the public network.' }}
          Spending is limited by the Routstr AI budget.
        </p>
        <label class="block text-sm text-white/60 mb-1" for="routstr-peer">Seller’s mesh address</label>
        <div class="flex flex-wrap items-center gap-3">
          <input
            id="routstr-peer"
            v-model="peerDraft"
            type="text"
            spellcheck="false"
            autocomplete="off"
            placeholder="npub1…"
            class="flex-1 min-w-0 bg-white/5 border border-white/10 rounded-lg px-4 py-2.5 text-sm text-white font-mono placeholder-white/30 focus:outline-none focus:border-white/30 transition-colors"
            :aria-invalid="!peerDraftValid"
            @keydown.enter="savePeer(peerDraft)"
          />
          <button
            class="px-4 py-2 glass-button rounded-lg text-sm font-medium disabled:opacity-50 min-h-[44px]"
            :disabled="savingPeer || peerDraft.trim() === savedPeer"
            @click="savePeer(peerDraft)"
          >{{ savingPeer ? 'Saving…' : 'Save' }}</button>
          <button
            v-if="savedPeer"
            class="px-4 py-2 glass-button rounded-lg text-sm font-medium disabled:opacity-50 min-h-[44px]"
            :disabled="savingPeer"
            @click="savePeer('')"
          >Use public network</button>
        </div>
        <div v-if="peerError || !peerDraftValid" class="mt-3 alert-error text-sm">
          {{ peerError || 'Enter the seller node’s mesh address: npub1… (63 characters).' }}
        </div>
      </section>
    </template>
  </div>
</template>
