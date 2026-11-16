import { computed, onUnmounted, ref, watch, type Ref } from 'vue'
import { rpcClient } from '@/api/rpc-client'

interface Channel { active?: boolean; status?: string; local_balance?: number }
interface Channels { channels: Channel[]; total_outbound: number }

/** Live while Send is visible. A transient read failure retains a verified ready
 * state; a successful newer response always replaces it. Never sends funds. */
export function useLightningSendStatus(active: Ref<boolean>) {
  const ready = ref(false)
  const known = ref(false)
  const checking = ref(false)
  const error = ref('')
  const reason = ref('Checking your Lightning channels…')
  let timer: ReturnType<typeof setTimeout> | undefined
  let generation = 0
  let disposed = false
  let pending = false
  let controller: AbortController | undefined
  function stop() { generation++; clearTimeout(timer); controller?.abort() }
  async function refresh() {
    if (!active.value || disposed || pending) return
    clearTimeout(timer)
    pending = true; checking.value = true
    const run = generation
    controller = new AbortController()
    try {
      const result = await rpcClient.call<Channels>({ method: 'lnd.listchannels', timeout: 15000, maxRetries: 1, signal: controller.signal })
      if (run !== generation || !active.value || disposed) return
      if (!Array.isArray(result?.channels) || !Number.isFinite(result.total_outbound) || result.total_outbound < 0) throw new Error('Invalid channel status')
      const online = result.channels.filter(c => c.active !== false && (!c.status || c.status === 'active'))
      // Totals may include inactive channels; don't let their balance make a
      // separate, empty inbound channel look sendable. Older replies may omit
      // individual balances, in which case the verified total is the fallback.
      const onlineFunds = online.some(c => c.local_balance === undefined ? result.total_outbound > 0 : c.local_balance > 0)
      ready.value = result.total_outbound > 0 && onlineFunds
      known.value = true; error.value = ''
      reason.value = ready.value ? 'Lightning is ready to send.'
        : result.channels.some(c => c.status === 'pending_open') ? 'Your channel is waiting for confirmations. Sending unlocks automatically when it is active.'
        : online.length ? 'Your channels have no outbound balance yet. Receive funds or fund an outbound channel to send.'
        : result.channels.length ? 'Waiting for a channel to come online. We will keep checking.'
        : 'Set up a channel to start using Lightning.'
    } catch {
      if (run === generation && active.value && !disposed) error.value = ready.value
        ? 'Could not refresh channel status. Showing the last verified state; sending will check again.'
        : 'Could not check your channels. Retry below; this does not mean you need another channel.'
    } finally {
      pending = false; checking.value = false
      if (active.value && !disposed) timer = setTimeout(() => void refresh(), 5000)
    }
  }
  watch(active, enabled => { stop(); if (enabled) void refresh() }, { immediate: true })
  onUnmounted(() => { disposed = true; stop() })
  return { ready, checking, error, message: computed(() => error.value || (known.value ? reason.value : 'Checking your Lightning channels…')), refresh }
}
