<template>
  <div class="pb-6">
  <!-- Hardware Wallet Detected Banner -->
  <div v-if="detectedHwWallets.length > 0" class="mb-6 alert-warning flex items-center gap-3">
    <div class="w-8 h-8 rounded-lg bg-orange-500/20 flex items-center justify-center flex-shrink-0">
      <svg class="w-5 h-5 text-orange-400" fill="none" stroke="currentColor" viewBox="0 0 24 24">
        <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M12 15v2m-6 4h12a2 2 0 002-2v-6a2 2 0 00-2-2H6a2 2 0 00-2 2v6a2 2 0 002 2zm10-10V7a4 4 0 00-8 0v4h8z" />
      </svg>
    </div>
    <div class="flex-1 min-w-0">
      <p class="text-sm font-medium text-orange-400">{{ t('web5.hardwareWalletDetected') }}</p>
      <p class="text-xs text-white/60">
        {{ detectedHwWallets.map(d => `${d.type}${d.product ? ' (' + d.product + ')' : ''}`).join(', ') }}
      </p>
    </div>
  </div>

    <!-- Connected Nodes + Node Visibility -->
    <div class="grid grid-cols-1 xl:grid-cols-2 gap-6 mb-6">
      <Web5ConnectedNodes ref="connectedNodesRef" @toast="showToast" />
      <Web5NodeVisibility :showStagger="showStagger" ref="nodeVisibilityRef" @toast="showToast" />
    </div>

    <!-- Identities + Nostr Relays -->
    <div class="grid grid-cols-1 xl:grid-cols-2 gap-6 mb-6">
      <Web5Identities ref="identitiesRef" :showStagger="showStagger" @toast="showToast" />
      <Web5NostrRelays ref="nostrRelaysRef" :showStagger="showStagger" />
    </div>

    <!-- Monitoring + Federation -->
    <div class="grid grid-cols-1 xl:grid-cols-2 gap-6 mb-8">
      <Web5Monitoring />
      <Web5Federation />
    </div>

    <section class="glass-card p-6 mb-6 grid grid-cols-1 md:grid-cols-[1fr_auto] gap-5" aria-label="Networking Profits preview">
      <div class="flex items-center gap-3"><Web5CardIcon kind="profits" /><div><h2 class="web5-card-title">Networking Profits</h2><p class="text-sm text-white/60 mt-1">Earnings from content and routing.</p></div></div>
      <p v-if="profitsBreakdown?.availability === 'forward_verified'" class="text-xs text-white/50 md:col-span-2">Verified earnings since tracking began. Earlier earnings aren’t included.</p>
      <p v-if="(profitsBreakdown?.unknown_sats ?? 0) > 0" class="text-xs text-white/50 md:col-span-2">{{ formatProfitSats(profitsBreakdown?.unknown_sats) }} awaiting verification.</p>
      <p v-if="profitsUnavailable" class="text-white/60 md:row-start-2 md:col-span-2">Earnings are temporarily unavailable.</p>
      <div v-else-if="profitsBreakdown?.availability === 'migration_required'" class="md:row-start-2 md:col-span-2">
        <template v-if="knownProfit(previousEarnings)"><p class="text-sm text-white/60">Previously recorded earnings</p><p class="text-2xl text-orange-400 mt-1">{{ formatProfitSats(previousEarnings) }}</p><p class="text-xs text-white/50 mt-1">Unverified · separate from verified earnings.</p></template>
        <p v-else class="text-sm text-white/60">No recorded earnings yet.</p>
      </div>
      <dl v-else class="grid grid-cols-1 md:grid-cols-3 gap-5 md:row-start-2 md:col-span-2">
        <div><dt class="text-sm text-white/60">{{ profitsBreakdown?.history_complete === false ? 'Verified earnings' : 'Total earned' }}</dt><dd class="text-2xl text-orange-400 mt-1">{{ networkingProfitsDisplay }}</dd></div>
        <div><dt class="text-sm text-white/60">Content sales</dt><dd class="text-xl mt-1">{{ profitsBreakdown ? formatProfitSats(confirmedContentSales) : '…' }}</dd></div>
        <div><dt class="text-sm text-white/60">Routing fees</dt><dd class="text-xl mt-1">{{ profitsBreakdown ? formatProfitSats(profitsBreakdown.routing_fees_sats) : '…' }}</dd></div>
      </dl>
      <RouterLink to="/dashboard/web5/networking-profits" class="glass-button px-4 py-2 rounded-lg text-sm text-center md:col-start-2 md:row-start-1 md:self-center">View earnings</RouterLink>
    </section>

    <!-- Send/Receive Modals hidden — wallet card removed -->
    <!-- <Web5SendReceiveModals ref="sendReceiveRef" @toast="showToast" @balancesChanged="reloadBalances" /> -->

    <!-- Identity Toast -->
    <Transition name="content-fade">
      <div v-if="identityToastVisible" class="fixed bottom-24 md:bottom-8 left-1/2 -translate-x-1/2 z-50 px-4 py-2 rounded-lg bg-black/80 backdrop-blur-md border border-white/10 text-white text-sm shadow-lg">
        {{ identityToastText }}
      </div>
    </Transition>
  </div>
</template>

<script lang="ts">
let web5AnimationDone = false
</script>

<script setup lang="ts">
import Web5CardIcon from './Web5CardIcon.vue'
import { ref, computed, onActivated, onMounted } from 'vue'
import { useI18n } from 'vue-i18n'
import { rpcClient } from '@/api/rpc-client'
import { useCachedResource } from '@/composables/useCachedResource'
import type { ProfitsData, HwWalletDevice } from './types'

import { RouterLink } from 'vue-router'
// import Web5Wallet from './Web5Wallet.vue'  // hidden for now
// import Web5Domains from './Web5Domains.vue'  // hidden for now
import Web5NostrRelays from './Web5NostrRelays.vue'
import Web5NodeVisibility from './Web5NodeVisibility.vue'
import Web5ConnectedNodes from './Web5ConnectedNodes.vue'
// import Web5SharedContent from './Web5SharedContent.vue'  // hidden for now
import Web5Identities from './Web5Identities.vue'
// import Web5CredentialsSummary from './Web5CredentialsSummary.vue'  // hidden for now
import Web5Monitoring from './Web5Monitoring.vue'
import Web5Federation from './Web5Federation.vue'
// import Web5SendReceiveModals from './Web5SendReceiveModals.vue'  // wallet hidden

const { t } = useI18n()

const showStagger = !web5AnimationDone

// Child refs
// const domainsRef = ref(null)  // hidden for now
const nostrRelaysRef = ref<InstanceType<typeof Web5NostrRelays> | null>(null)
const nodeVisibilityRef = ref<InstanceType<typeof Web5NodeVisibility> | null>(null)
const connectedNodesRef = ref<InstanceType<typeof Web5ConnectedNodes> | null>(null)
const identitiesRef = ref<InstanceType<typeof Web5Identities> | null>(null)
// const credentialsRef = ref(null)  // hidden for now
// const sharedContentRef = ref(null)  // hidden for now
// const sendReceiveRef = ref(null)  // wallet hidden

// --- Toast ---
const identityToastText = ref('')
const identityToastVisible = ref(false)
let identityToastTimer: ReturnType<typeof setTimeout> | undefined

function showToast(text: string) {
  identityToastText.value = text
  identityToastVisible.value = true
  clearTimeout(identityToastTimer)
  identityToastTimer = setTimeout(() => { identityToastVisible.value = false }, 2000)
}

// --- Networking Profits ---
// Schema 2 deliberately returns null while legacy earnings are unverified.
// Keep that unavailable state distinct from a confirmed zero.
type ProfitsResponse = { [K in keyof ProfitsData]: ProfitsData[K] | null } & { availability?: string; history_complete?: boolean; unknown_sats?: number | null; content_file_sale_sats?: number | null; fixed_film_sale_sats?: number | null; legacy_reported?: { total_sats?: number | null } | null }
const profitsRes = useCachedResource<ProfitsResponse>({
  key: 'web5.networking-profits',
  fetcher: (signal) => rpcClient.call<ProfitsResponse>({ method: 'wallet.networking-profits', signal, dedup: true, maxRetries: 1 }),
  persist: false, // routing/content-sale profit totals — financial data (T-02-01)
})
const profitsBreakdown = computed<ProfitsResponse | null>(() =>
  profitsRes.data.value ?? null)
function knownProfit(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value)
}
function formatProfitSats(value: unknown): string {
  return knownProfit(value) ? `${value.toLocaleString()} sats` : '—'
}
const confirmedContentSales = computed(() => {
  const p = profitsBreakdown.value
  if (!p) return null
  return knownProfit(p.content_file_sale_sats) && knownProfit(p.fixed_film_sale_sats)
    ? p.content_file_sale_sats + p.fixed_film_sale_sats : p.content_sales_sats
})
const previousEarnings = computed(() => profitsBreakdown.value?.legacy_reported?.total_sats)
const profitsUnavailable = computed(() =>
  (!profitsBreakdown.value && !!profitsRes.error.value) ||
  (!!profitsBreakdown.value && profitsBreakdown.value.availability !== 'migration_required' && !knownProfit(profitsBreakdown.value.total_sats)))
const networkingProfitsDisplay = computed(() => {
  if (!profitsBreakdown.value) return '...'
  const sats = profitsBreakdown.value.total_sats
  if (!knownProfit(sats)) return '—'
  if (sats === 0) return '0 sats'
  if (sats < 100000) return `${sats.toLocaleString()} sats`
  const btc = sats / 100_000_000
  return `\u20BF${btc.toFixed(8).replace(/0+$/, '').replace(/\.$/, '')}`
})

// Hardware wallets
const detectedHwWallets = ref<HwWalletDevice[]>([])

async function detectHardwareWallets() {
  try {
    const res = await rpcClient.detectUsbDevices()
    detectedHwWallets.value = res.devices || []
  } catch {
    detectedHwWallets.value = []
  }
}

// Every-entry: none of these child components use useCachedResource
// internally (confirmed by reading Web5ConnectedNodes.vue/Web5Identities.vue/
// Web5NodeVisibility.vue/Web5NostrRelays.vue — all are plain functions
// exposed via defineExpose), so under KeepAlive these must run again on every
// reactivation or peers/requests/identities/visibility/relays go stale for
// the rest of the session after the first visit.
function armWeb5Live() {
  connectedNodesRef.value?.loadPeers()
  connectedNodesRef.value?.loadReceivedMessages()
  connectedNodesRef.value?.loadConnectionRequests()
  identitiesRef.value?.loadIdentities()
  nodeVisibilityRef.value?.loadVisibility()
  // domainsRef.value?.loadDomainNames()  // hidden for now
  nostrRelaysRef.value?.loadNostrRelays()
  // credentialsRef.value?.loadCredentials()  // hidden for now
  // sharedContentRef.value?.loadContentItems()  // hidden for now

  // Profits resources fetch themselves on first use (and skip the
  // fetch entirely when the cached value is still fresh).
  detectHardwareWallets()

  // Shared content loaded by the component itself via expose
  // The SharedContent component manages its own loadContentItems
}
// Vue fires onActivated immediately after onMounted on a KeepAlive-wrapped
// component's first mount, which would otherwise double every load in
// armWeb5Live() on first mount. onMounted's call counts as the first
// activation's arm; onActivated only re-arms on a genuine later
// reactivation.
let web5FreshMount = true
onActivated(() => {
  if (web5FreshMount) { web5FreshMount = false; return }
  armWeb5Live()
})

onMounted(() => {
  // Once-per-session: the intro-stagger flag and the authoritative DID
  // lookup. Neither needs to re-run on a later reactivation — the DID is
  // stable for the life of the identity and the stagger animation must fire
  // exactly once.
  web5AnimationDone = true

  // Also arms the every-entry loaders directly here: onActivated is a no-op
  // outside a <KeepAlive> boundary, so a bare mount (a unit test, or any
  // future non-KeepAlive usage) must not silently skip them.
  armWeb5Live()
})

</script>
