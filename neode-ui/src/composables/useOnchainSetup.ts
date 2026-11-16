import { computed, reactive } from 'vue'
import { useAppStore } from '@/stores/app'
import { bitcoinSyncAvailable, bitcoinSynced } from './useBitcoinSync'

// Shared across Send and Receive, including while an install RPC is pending.
export const walletNodeRequests = reactive<Record<string, boolean>>({})
export function useOnchainSetup() {
  const store = () => useAppStore()
  const bitcoinId = computed(() => ['bitcoin-knots', 'bitcoin-core', 'bitcoin'].find(id => store().packages?.[id] || walletNodeRequests[id]))
  const ready = computed(() => !!bitcoinId.value && store().packages?.[bitcoinId.value]?.state === 'running'
    && store().packages?.lnd?.state === 'running' && bitcoinSyncAvailable.value && bitcoinSynced.value)
  return { bitcoinId, ready }
}
