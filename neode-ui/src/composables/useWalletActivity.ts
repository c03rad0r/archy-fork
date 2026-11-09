import { computed, ref, watch } from 'vue'
interface ActivityTransaction { tx_hash: string; kind?: string; direction: string; time_stamp: number; amount_sats: number; num_confirmations: number }
/** Pending on-chain entries retire at three confirmations; instant receipts
 * retire only after the user closes their activity panel. */
export function useWalletActivity<T extends ActivityTransaction>(history: () => T[], direction: 'incoming' | 'outgoing', storageKey: string) {
  let firstRun = true
  let saved: string[] = []
  try {
    const raw = localStorage.getItem(storageKey)
    if (raw !== null) { const parsed: unknown = JSON.parse(raw); if (Array.isArray(parsed)) { saved = parsed.filter((x): x is string => typeof x === 'string'); firstRun = false } }
  } catch { /* in-memory acknowledgements still work */ }
  const seen = ref(new Set(saved))
  const show = ref(false)
  const onchain = (tx: T) => !tx.kind || tx.kind === 'onchain'
  const key = (tx: T) => tx.tx_hash || `${tx.kind ?? 'onchain'}:${tx.time_stamp}:${tx.amount_sats}`
  function persist() {
    seen.value = new Set([...seen.value].slice(-300))
    try { localStorage.setItem(storageKey, JSON.stringify([...seen.value])) } catch { /* storage unavailable */ }
  }
  watch(history, txs => {
    if (!firstRun || !txs.some(tx => tx.direction === direction)) return
    firstRun = false
    const cutoff = Math.floor(Date.now() / 1000) - 300
    for (const tx of txs) if (tx.direction === direction && !onchain(tx) && tx.time_stamp < cutoff) seen.value.add(key(tx))
    persist()
  }, { immediate: true })
  const transactions = computed(() => history().filter(tx => tx.direction === direction && (onchain(tx) ? tx.num_confirmations < 3 : !seen.value.has(key(tx)))))
  function toggle() {
    if (show.value) { for (const tx of transactions.value) if (!onchain(tx)) seen.value.add(key(tx)); persist() }
    show.value = !show.value
  }
  return { show, transactions, count: computed(() => transactions.value.length), toggle }
}
