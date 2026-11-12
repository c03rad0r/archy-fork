import { computed, ref } from 'vue'

// Browser storage is isolated by origin (the node) and browser profile (the
// dashboard user). A new notice version asks for a new acknowledgement.
export const BETA_FUNDS_NOTICE_KEY = 'archipelago:beta-funds-notice:v1'
const ACKNOWLEDGED = 'acknowledged'
const revision = ref(0)
let sessionAcknowledged = false

if (typeof window !== 'undefined') {
  window.addEventListener('storage', event => {
    if (event.key === BETA_FUNDS_NOTICE_KEY) revision.value++
  })
}

export function readBetaFundsAcknowledgement(): boolean {
  try { return localStorage.getItem(BETA_FUNDS_NOTICE_KEY) === ACKNOWLEDGED }
  catch { return false }
}

export function useBetaFundsNotice() {
  const acknowledged = computed(() => {
    revision.value
    return sessionAcknowledged || readBetaFundsAcknowledgement()
  })

  function acknowledge(): void {
    // Storage can be unavailable in private browsing. Let this action proceed
    // once, then ask again on the next visit rather than blocking the wallet.
    try { localStorage.setItem(BETA_FUNDS_NOTICE_KEY, ACKNOWLEDGED) } catch { /* session only */ }
    sessionAcknowledged = true
    revision.value++
  }

  return { acknowledged, acknowledge }
}
