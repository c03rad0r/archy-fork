<template>
  <!-- Mobile: cap at 72% of the LIVE visible viewport (not dvh — see
       syncViewportHeightVar in main.ts) so the tx list doesn't fill the screen. -->
  <BaseModal :show="show" :title="selectedTx ? `${kindLabel(selectedTx)} transaction` : direction === 'outgoing' ? 'Outgoing transactions' : t('transactions.title')" max-width="max-w-2xl" content-class="transaction-modal max-h-[calc(var(--visual-viewport-height,100dvh)*0.72)] md:max-h-[90vh] flex flex-col" @close="close">
    <template #title-leading>
      <button v-if="selectedTx" type="button" class="transaction-back-button glass-button rounded-lg shrink-0 flex items-center justify-center" aria-label="Back to transactions" @click="selectedTx = null">
        <svg class="w-5 h-5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m14 6-6 6 6 6" /></svg>
      </button>
    </template>
    <section v-if="selectedTx" aria-label="Transaction details">
      <dl class="space-y-5">
        <div v-for="field in detailFields" :key="field.label" class="transaction-detail-field">
          <div class="min-w-0"><dt class="text-xs text-white/50 mb-1">{{ field.label }}</dt><dd class="text-sm text-white/90 break-words [overflow-wrap:anywhere]" :class="{ 'font-mono': field.copy }">{{ field.value }}</dd></div>
          <button v-if="field.copy" class="glass-button rounded-lg px-4 py-2 text-sm" :aria-label="`Copy ${field.label}`" @click="copyDetail(field)">{{ copiedField === field.label ? 'Copied' : 'Copy' }}</button>
        </div>
      </dl>
      <p v-if="copyError" role="alert" class="text-sm text-red-300 mt-4">{{ copyError }}</p>
    </section>
    <div v-else data-no-parent-swipe class="transaction-list-panel" @touchstart.passive="startFilterSwipe" @touchend.passive="endFilterSwipe" @touchcancel="filterSwipe = null">
        <!-- Rail filter: instant ecash micro-payments pile up fast and bury
             on-chain/Lightning rows; chips keep the standard txs reachable.
             Sticky inside the modal's scroll region so the tabs stay pinned
             while the transactions scroll. Only the buttons have a visual
             surface; the rail has no fill, blur, border or shadow. -->
        <div ref="filterHeaderRef" v-if="transactions.length > 0" :class="{ 'transaction-pills-scrolled': contentUnderHeader, 'pills-more-left': moreFiltersLeft, 'pills-more-right': moreFiltersRight }" class="transaction-filter-pills sticky top-0 z-10 -mx-2 px-2 pb-2 mb-1 flex gap-1.5 flex-nowrap overflow-x-auto bg-transparent">
          <button
            v-for="f in filters"
            :key="f.key"
            :aria-pressed="activeFilter === f.key"
            class="shrink-0 whitespace-nowrap px-2.5 py-1 rounded-full text-xs transition-colors"
            :class="activeFilter === f.key
              ? 'bg-orange-500/25 text-orange-200 border border-orange-400/40'
              : 'bg-white/5 text-white/50 border border-white/10 hover:text-white/80'"
            @click="activeFilter = f.key"
          >
            {{ f.label }}<span v-if="countFor(f.key)" class="text-white/35"> · {{ countFor(f.key) }}</span>
          </button>
        </div>

        <div v-if="transactions.length === 0" class="flex items-center justify-center py-12">
          <p class="text-white/40 text-sm">{{ t('transactions.noTransactionsYet') }}</p>
        </div>

        <div v-else-if="filteredTransactions.length === 0" class="flex items-center justify-center py-12">
          <p class="text-white/40 text-sm">No {{ activeFilter }} transactions</p>
        </div>

        <!-- Must NOT be its own scroll container: BaseModal's slot wrapper is the
             scroller, and modal-scroll-locked gives every .overflow-y-auto inside
             the overlay overscroll-behavior:contain — a nested scroller with no
             overflow then swallows touch scrolling entirely (phones only; wheel
             latches onto the scrollable ancestor and never sees the bug). -->
        <div v-else class="-mx-2 px-2 divide-y divide-white/5">
          <div
            v-for="tx in filteredTransactions"
            :key="(tx.kind || 'onchain') + tx.tx_hash + tx.time_stamp"
            class="transaction-row grid grid-cols-[minmax(0,1fr)_auto] items-center gap-3 py-3 hover:bg-white/5 rounded-lg px-2 transition-colors cursor-pointer"
            @click="openTransaction(tx)"
          >
            <div class="flex items-center gap-3 min-w-0 flex-1">
              <div
                class="w-8 h-8 rounded-full flex items-center justify-center shrink-0"
                :class="tx.direction === 'incoming'
                  ? (tx.num_confirmations === 0 ? 'bg-yellow-500/15' : 'bg-green-500/15')
                  : 'bg-red-500/10'"
              >
                <svg
                  class="w-4 h-4"
                  :class="tx.direction === 'incoming'
                    ? (tx.num_confirmations === 0 ? 'text-yellow-400' : 'text-green-400')
                    : 'text-red-400'"
                  fill="none" stroke="currentColor" viewBox="0 0 24 24"
                >
                  <path v-if="tx.direction === 'incoming'" stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M19 14l-7 7m0 0l-7-7m7 7V3" />
                  <path v-else stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M5 10l7-7m0 0l7 7m-7-7v18" />
                </svg>
              </div>
              <div class="min-w-0 flex-1">
                <div class="flex flex-wrap items-center gap-2">
                  <button type="button" @click.stop="openTransaction(tx)" :aria-label="`View ${kindLabel(tx) || 'on-chain'} transaction ${tx.tx_hash}`"
                    class="text-sm font-medium whitespace-nowrap text-left"
                    :class="tx.direction === 'incoming' ? 'text-green-400' : 'text-red-400'"
                  >
                    {{ tx.direction === 'incoming' ? '+' : '-' }}{{ displayAmount(tx).toLocaleString() }} sats
                  </button>
                  <span
                    v-if="isOnchain(tx)"
                    class="text-[10px] px-1.5 py-0.5 rounded-full font-medium"
                    :class="tx.num_confirmations === 0
                      ? 'bg-yellow-500/15 text-yellow-400'
                      : tx.num_confirmations < 3
                        ? 'bg-green-500/15 text-green-400'
                        : 'bg-white/10 text-white/50'"
                  >
                    {{ tx.num_confirmations === 0 ? t('transactions.unconfirmed') : t('transactions.confirmations', { count: tx.num_confirmations }) }}
                  </span>
                  <span
                    v-else
                    class="text-[10px] px-1.5 py-0.5 rounded-full font-medium"
                    :class="tx.kind === 'lightning' ? 'bg-yellow-500/15 text-yellow-400' : tx.kind === 'cashu' ? 'bg-purple-500/15 text-purple-400' : tx.kind === 'ark' ? 'bg-teal-500/15 text-teal-400' : 'bg-blue-500/15 text-blue-400'"
                  >
                    {{ kindLabel(tx) }}
                  </span>
                </div>
                <div class="flex flex-wrap items-center gap-x-2 gap-y-1 mt-1 min-w-0">
                  <p class="text-[11px] text-white/40 font-mono truncate w-full">{{ tx.tx_hash }}</p>
                  <span v-if="feeFor(tx)" class="text-[10px] text-white/35 shrink-0">fee {{ feeFor(tx).toLocaleString() }} sats</span>
                  <span v-if="tx.label && tx.kind !== 'lightning'" class="text-[11px] text-white/50 min-w-0 break-words [overflow-wrap:anywhere]">{{ tx.label }}</span>
                </div>
                <details v-if="tx.fee_bump_history?.length" class="mt-1 text-[11px] text-white/50" @click.stop>
                  <summary class="cursor-pointer">Fee history</summary>
                  <p>Original fee {{ tx.total_fees.toLocaleString() }} sats</p>
                  <button v-for="bump in tx.fee_bump_history" :key="bump.tx_hash" type="button"
                    class="block max-w-full truncate text-left hover:text-white/80"
                    @click.stop="txExplorer.openTx(bump.tx_hash)">
                    {{ bump.status === 'replaced' ? 'Replaced bump' : 'Fee bump' }} · {{ bump.fee_sats.toLocaleString() }} sats · {{ bump.status }} · {{ bump.tx_hash }}
                  </button>
                </details>
              </div>
            </div>
            <div class="flex items-center gap-2 shrink-0">
              <button v-if="isOnchain(tx) && tx.direction === 'outgoing' && (tx.num_confirmations === 0 || (tx.fee_bump_txid && tx.fee_bump_confirmations === 0))" type="button"
                class="px-2 py-1 rounded-md border border-orange-400/25 text-orange-200 text-[11px] hover:bg-orange-500/15"
                :aria-label="`Bump transaction ${tx.tx_hash}`" @click.stop="bumpTxid = tx.fee_bump_txid || tx.tx_hash">Bump</button>
              <span class="hidden sm:inline text-[11px] text-white/40">{{ formatTxTime(tx.time_stamp) }}</span>
              <svg v-if="isOnchain(tx)" class="w-3.5 h-3.5 text-white/30" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M10 6H6a2 2 0 00-2 2v10a2 2 0 002 2h10a2 2 0 002-2v-4M14 4h6m0 0v6m0-6L10 14" />
              </svg>
            </div>
          </div>
        </div>
    </div>
  </BaseModal>
  <BumpFeeModal :show="show && !!bumpTxid" :txid="bumpTxid" @close="bumpTxid = ''" @updated="emit('updated')" />
</template>

<script setup lang="ts">
import { ref, computed, watch, nextTick } from 'vue'
import { useI18n } from 'vue-i18n'
import BaseModal from '@/components/BaseModal.vue'
import BumpFeeModal from '@/components/BumpFeeModal.vue'
import { safeClipboardWrite } from '@/views/web5/utils'
import { useStickyAppsHeader } from '@/composables/useStickyAppsHeader'
import { useTxExplorer } from '@/composables/useTxExplorer'

interface WalletTransaction {
  tx_hash: string
  payment_hash?: string
  mint_url?: string
  peer?: string
  status?: string
  amount_sats: number
  direction: 'incoming' | 'outgoing'
  num_confirmations: number
  time_stamp: number
  total_fees: number
  bump_fee_sats?: number
  fee_bump_txid?: string
  fee_bump_confirmations?: number
  fee_bump_history?: Array<{ tx_hash: string; fee_sats: number; status: string }>
  dest_addresses: string[]
  label: string
  block_height: number
  // Which rail the transaction happened on; absent = onchain (older backends)
  kind?: 'onchain' | 'lightning' | 'cashu' | 'fedimint' | 'ark'
}

const props = defineProps<{
  show: boolean
  transactions: WalletTransaction[]
  initialTransaction?: WalletTransaction | null
  direction?: 'incoming' | 'outgoing'
}>()

const emit = defineEmits<{ close: []; updated: [] }>()
const bumpTxid = ref('')
const selectedTx = ref<WalletTransaction | null>(null)
const filterHeaderRef = ref<HTMLElement | null>(null)
const { contentUnderHeader } = useStickyAppsHeader(filterHeaderRef)
const moreFiltersLeft = ref(false)
const moreFiltersRight = ref(false)
function updateFilterEdges() {
  const el = filterHeaderRef.value
  moreFiltersLeft.value = !!el && el.scrollLeft > 1
  moreFiltersRight.value = !!el && el.scrollWidth - el.clientWidth - el.scrollLeft > 1
}
watch(filterHeaderRef, (el, _old, cleanup) => {
  if (!el) return
  const observer = new ResizeObserver(updateFilterEdges)
  observer.observe(el)
  el.addEventListener('scroll', updateFilterEdges, { passive: true })
  updateFilterEdges()
  cleanup(() => { observer.disconnect(); el.removeEventListener('scroll', updateFilterEdges) })
}, { flush: 'post' })
watch(() => props.transactions, () => nextTick(updateFilterEdges))
const copiedField = ref('')
const copyError = ref('')
watch(() => props.show, open => { selectedTx.value = open ? props.initialTransaction ?? null : null; copiedField.value = ''; copyError.value = '' }, { immediate: true })
watch(selectedTx, () => { copiedField.value = ''; copyError.value = '' })
const detailFields = computed(() => {
  const tx = selectedTx.value
  if (!tx) return []
  const fields = [
    { label: 'Amount', value: `${displayAmount(tx).toLocaleString()} sats`, copy: false },
    { label: 'Direction', value: tx.direction === 'incoming' ? 'Received' : 'Sent', copy: false },
    { label: 'Date', value: tx.time_stamp ? new Date(tx.time_stamp * 1000).toLocaleString() : 'Not available', copy: false },
    { label: tx.kind === 'lightning' ? 'Payment hash' : tx.kind === 'ark' ? 'Ark operation ID' : 'Transaction reference', value: tx.payment_hash || tx.tx_hash, copy: true },
    { label: 'Fee', value: `${feeFor(tx).toLocaleString()} sats`, copy: false },
  ]
  if (tx.status) fields.push({ label: 'Status', value: tx.status, copy: false })
  if (tx.label) fields.push({ label: 'Description', value: tx.label, copy: false })
  if (tx.mint_url) fields.push({ label: 'Mint', value: tx.mint_url, copy: true })
  if (tx.peer) fields.push({ label: 'Peer', value: tx.peer, copy: true })
  if (tx.dest_addresses?.length) fields.push({ label: 'Destination', value: tx.dest_addresses.join('\n'), copy: true })
  return fields.filter(field => field.value)
})
async function copyDetail(field: { label: string; value: string }) {
  try { await safeClipboardWrite(field.value); copiedField.value = field.label; copyError.value = '' }
  catch { copyError.value = 'Could not copy. Select the value to copy it manually.' }
}
function openTransaction(tx: WalletTransaction) {
  if (isOnchain(tx)) openInMempool(tx)
  else selectedTx.value = tx
}
const { t } = useI18n()

type FilterKey = 'all' | 'onchain' | 'lightning' | 'ecash' | 'ark'
// The Ark chip only appears once an Ark transaction exists — most nodes
// don't run the barkd sidecar.
const filters = computed<Array<{ key: FilterKey; label: string }>>(() => [
  { key: 'all', label: 'All' },
  { key: 'onchain', label: 'On-chain' },
  { key: 'lightning', label: '⚡ Lightning' },
  { key: 'ecash', label: 'Ecash' },
  ...(props.transactions.some(tx => tx.kind === 'ark') ? [{ key: 'ark' as const, label: 'Ark' }] : []),
])
const activeFilter = ref<FilterKey>('all')
let filterSwipe: { x: number; y: number; time: number } | null = null
function startFilterSwipe(event: TouchEvent) {
  filterSwipe = null
  // The horizontally scrolling filter rail keeps ownership of its gestures.
  if (event.touches.length !== 1 || (event.target instanceof Element && event.target.closest('.transaction-filter-pills'))) return
  const touch = event.touches[0]!
  filterSwipe = { x: touch.clientX, y: touch.clientY, time: event.timeStamp }
}
function endFilterSwipe(event: TouchEvent) {
  const start = filterSwipe
  filterSwipe = null
  const touch = event.changedTouches[0]
  if (!start || !touch || event.touches.length || event.timeStamp - start.time > 700) return
  const dx = touch.clientX - start.x
  const dy = touch.clientY - start.y
  if (Math.abs(dx) < 50 || Math.abs(dx) < Math.abs(dy) * 1.5) return
  const index = filters.value.findIndex(filter => filter.key === activeFilter.value)
  const next = filters.value[index + (dx < 0 ? 1 : -1)]
  if (next) activeFilter.value = next.key
}

function matchesFilter(tx: WalletTransaction, f: FilterKey): boolean {
  if (props.direction && tx.direction !== props.direction) return false
  if (f === 'all') return true
  if (f === 'onchain') return isOnchain(tx)
  if (f === 'lightning') return tx.kind === 'lightning'
  if (f === 'ark') return tx.kind === 'ark'
  return tx.kind === 'cashu' || tx.kind === 'fedimint'
}

const filteredTransactions = computed(() => props.transactions.filter(tx => matchesFilter(tx, activeFilter.value)))
function countFor(f: FilterKey): number {
  if (f === 'all') return 0
  return props.transactions.filter(tx => matchesFilter(tx, f)).length
}

function close() {
  bumpTxid.value = ''
  emit('close')
}

// Only on-chain transactions exist in mempool; Lightning/ecash rows don't link
function isOnchain(tx: WalletTransaction): boolean {
  return !tx.kind || tx.kind === 'onchain'
}

function feeFor(tx: WalletTransaction): number {
  return tx.direction === 'outgoing' ? (tx.total_fees || 0) + (tx.bump_fee_sats || 0) : 0
}

/** Outgoing rows show the amount the RECIPIENT got (gross minus fee); the fee
 *  itself is broken out on its own tag. Incoming rows are untouched. */
function displayAmount(tx: WalletTransaction): number {
  const gross = Math.abs(tx.amount_sats)
  const fee = isOnchain(tx) && tx.direction === 'outgoing' ? (tx.total_fees || 0) : 0
  return fee > 0 && gross > fee ? gross - fee : gross
}

function kindLabel(tx: WalletTransaction): string {
  if (tx.kind === 'lightning') return '⚡ Lightning'
  if (tx.kind === 'cashu') return 'Cashu'
  if (tx.kind === 'fedimint') return 'Fedimint'
  if (tx.kind === 'ark') return 'Ark'
  return ''
}

const txExplorer = useTxExplorer()
function openInMempool(tx: WalletTransaction) {
  if (!isOnchain(tx)) return
  // Local Mempool app when running (overlaid above this modal); external
  // explorer with consent otherwise (pruned nodes can't run Mempool).
  txExplorer.openTx(tx.tx_hash)
}

function formatTxTime(timestamp: number): string {
  if (!timestamp) return ''
  const date = new Date(timestamp * 1000)
  const now = new Date()
  const diffMs = now.getTime() - date.getTime()
  const diffMins = Math.floor(diffMs / 60000)
  if (diffMins < 1) return t('transactions.justNow')
  if (diffMins < 60) return t('transactions.minutesAgo', { count: diffMins })
  const diffHours = Math.floor(diffMins / 60)
  if (diffHours < 24) return t('transactions.hoursAgo', { count: diffHours })
  const diffDays = Math.floor(diffHours / 24)
  if (diffDays < 7) return t('transactions.daysAgo', { count: diffDays })
  return date.toLocaleDateString()
}
</script>

<style>
/* Cooperate with BaseModal's safe-area cap instead of competing with it. */
@media (max-width: 767px) {
  .transaction-modal { --modal-max-height: calc(var(--visual-viewport-height, 100dvh) * 0.72); }
}
</style>

<style scoped>
.transaction-filter-pills button { transition: background-color 180ms ease, color 180ms ease; }
.transaction-pills-scrolled button { background: rgba(10,10,10,.9); backdrop-filter: blur(12px); }
.transaction-pills-scrolled button[aria-pressed="true"] { background: rgba(249,115,22,.9); color: #0a0a0a; }
.transaction-pills-scrolled button[aria-pressed="true"] span { color: inherit; }
.transaction-detail-field { display: grid; grid-template-columns: minmax(0,1fr) auto; gap: 16px; align-items: center; }
@media (max-width: 920px) {
 .transaction-detail-field { grid-template-columns: minmax(0,1fr); }
 .transaction-detail-field button { width: 100%; }
}
@media (max-width: 480px) {
 .transaction-row { grid-template-columns: minmax(0,1fr); }
 .transaction-row > :last-child { justify-content: flex-end; }
}
</style>

<style scoped>
.transaction-filter-pills { scrollbar-width: none; mask-image: linear-gradient(to right,var(--pill-left,#000),#000 16px,#000 calc(100% - 16px),var(--pill-right,#000)); }
.transaction-filter-pills::-webkit-scrollbar { display: none; }
.pills-more-left { --pill-left: transparent; }
.pills-more-right { --pill-right: transparent; }
.transaction-filter-pills button { min-height: 28px !important; height: 28px; padding: 4px 10px; line-height: 18px; font-size: 12px; }
</style>

<style scoped>
.transaction-back-button, .transaction-back-button:hover { width: 40px; height: 40px; min-height: 40px; padding: 0; transform: none !important; }
</style>
