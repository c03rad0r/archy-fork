<template>
  <section class="mb-4 space-y-3" :aria-label="lightning ? 'Lightning wallet setup' : 'Bitcoin wallet setup'">
    <div>
      <h3 class="text-base font-medium">{{ lightning ? 'Set up your Lightning wallet' : 'Set up your Bitcoin wallet' }}</h3>
      <p class="text-sm text-white/60 mt-1">Choose Bitcoin Knots or Bitcoin Core to verify the blockchain, then add LND to power this wallet. <template v-if="lightning">Once the nodes are ready, Lightning payments also need a funded channel.</template><template v-else>No Lightning channel is needed for on-chain payments.</template></p>
    </div>
    <div v-for="node in visibleNodes" :key="node.id" class="rounded-xl border border-white/10 bg-white/5 p-3" :data-node="node.id">
      <div class="flex items-center gap-3">
        <img :src="node.icon" alt="" class="w-10 h-10 shrink-0 object-contain rounded-lg bg-white/5 p-1" />
        <div class="flex-1 min-w-0">
          <h4 class="text-sm font-medium">{{ node.name }}</h4>
          <p class="text-xs text-white/60 mt-1" role="status">{{ label(node.id) }}</p>
        </div>
        <button v-if="!state(node.id)" class="glass-button glass-button-warning px-3 py-2 rounded-lg text-sm" :disabled="!!walletNodeRequests[node.id] || (node.id === 'lnd' && !bitcoinId)" @click="chooseInstall(node.id, node.name)">Install</button>
        <button v-else-if="['stopped', 'exited', 'installed'].includes(state(node.id))" class="glass-button px-3 py-2 rounded-lg text-sm" :disabled="!!walletNodeRequests[node.id]" @click="start(node.id, node.name)">Start</button>
      </div>
      <template v-if="node.id !== 'lnd' && state(node.id) === 'running' && bitcoinSyncAvailable">
        <progress class="w-full h-2 mt-3 accent-orange-400" :value="bitcoinSyncPercent" max="100" :aria-label="`${node.name} block sync`" />
        <p class="text-xs text-white/60 mt-1">{{ bitcoinSyncPercent.toFixed(1) }}% · Block {{ bitcoinBlockHeight.toLocaleString() }}<span v-if="!bitcoinSynced && bitcoinSyncEtaText"> · About {{ bitcoinSyncEtaText }} remaining</span></p>
      </template>
    </div>
    <p class="text-xs text-white/60" role="status">{{ remaining }}</p>
    <p v-if="error" class="alert-error text-sm" role="alert">{{ error }}</p>
  </section>
  <InstallVersionModal v-if="installChoice" :show="true" :app-id="installChoice.id" :app="installChoice" z-index="z-[3600]" @close="installChoice = null" @confirm="confirmInstall" />
</template>
<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import InstallVersionModal from '@/components/InstallVersionModal.vue'
import { rpcClient } from '@/api/rpc-client'
import { useAppStore } from '@/stores/app'
import { useToast } from '@/composables/useToast'
import { useOnchainSetup, walletNodeRequests } from '@/composables/useOnchainSetup'
import { acquireBitcoinSync, bitcoinSyncAvailable, bitcoinSynced, bitcoinSyncPercent, bitcoinBlockHeight, bitcoinSyncEtaText } from '@/composables/useBitcoinSync'
defineProps<{ lightning?: boolean }>()
const store = useAppStore()
const toast = useToast()
const { bitcoinId } = useOnchainSetup()
const error = ref('')
watch(() => store.packages, packages => {
  for (const id of Object.keys(walletNodeRequests)) if (packages?.[id]) delete walletNodeRequests[id]
}, { deep: true, immediate: true })
const nodes = [{ id: 'bitcoin-knots', name: 'Bitcoin Knots', icon: '/assets/img/app-icons/bitcoin-knots.webp' }, { id: 'bitcoin-core', name: 'Bitcoin Core', icon: '/assets/img/app-icons/bitcoin-core.svg' }, { id: 'lnd', name: 'LND', icon: '/assets/img/app-icons/lnd.png' }]
const visibleNodes = computed(() => nodes.filter(n => n.id === 'lnd' || !bitcoinId.value || n.id === bitcoinId.value || (bitcoinId.value === 'bitcoin' && n.id === 'bitcoin-core')))
function state(id: string) { return store.packages?.[id === 'bitcoin-core' && bitcoinId.value === 'bitcoin' ? 'bitcoin' : id]?.state || '' }
function label(id: string) {
  const s = state(id)
  if (walletNodeRequests[id] && !s) return 'Installing…'
  if (s === 'running') return id === 'lnd' ? 'Running' : bitcoinSyncAvailable.value ? bitcoinSynced.value ? 'Blockchain synced' : 'Syncing blocks…' : 'Checking block sync…'
  const progress = store.packages?.[id]?.['install-progress']
  if (progress?.message && s === 'installing') return progress.message
  if (s) return s.charAt(0).toUpperCase() + s.slice(1).replace(/-/g, ' ') + (['installing', 'starting'].includes(s) ? '…' : '')
  return id === 'lnd' ? 'Wallet and Lightning node' : 'Bitcoin node · choose one'
}
const remaining = computed(() => !bitcoinId.value ? 'First, choose one Bitcoin node.' : !store.packages?.lnd ? 'Next, install LND. Your Bitcoin node can sync in the background.' : 'Waiting for both nodes to run and Bitcoin to finish syncing. You can close this and carry on.')
const installChoice = ref<{ id: string; title: string; icon?: string } | null>(null)
function chooseInstall(id: string, name: string) {
  if (walletNodeRequests[id] || state(id)) return
  if (id === 'lnd') void install(id, name)
  else installChoice.value = { id, title: name, icon: nodes.find(n => n.id === id)?.icon }
}
function confirmInstall(version: string, prune?: boolean) {
  const choice = installChoice.value
  installChoice.value = null
  if (choice) void install(choice.id, choice.title, version, prune)
}
async function install(id: string, name: string, version = 'latest', prune?: boolean) {
  if (walletNodeRequests[id] || state(id) || (id !== 'lnd' && bitcoinId.value)) return
  walletNodeRequests[id] = true
  error.value = ''
  try {
    if (id === 'lnd') await store.installPackage(id, '', version)
    else await rpcClient.call({ method: 'package.install', params: { id, version, ...(prune === undefined ? {} : { prune }) }, timeout: 600000 })
    toast.success(`${name} installation started`)
  } catch (e) { walletNodeRequests[id] = false; error.value = e instanceof Error ? e.message : 'Installation failed. Please try again.'; toast.error(error.value) }
  finally { if (state(id)) walletNodeRequests[id] = false }
}
async function start(id: string, name: string) {
  walletNodeRequests[id] = true
  error.value = ''
  try { await store.startPackage(id); toast.info(`${name} is starting`) }
  catch (e) { error.value = e instanceof Error ? e.message : 'Could not start node'; toast.error(error.value) }
  finally { walletNodeRequests[id] = false }
}
let release: (() => void) | undefined
onMounted(() => { release = acquireBitcoinSync() })
onUnmounted(() => release?.())
</script>
