// In-memory AI setup for local UAT. Never calls a provider or spends funds.
// The caller supplies its visitor-scoped state; no API key is retained.
export function aiSetupRpc(method, params = {}, state, wallet = {}) {
  const ai = state.aiSetup ??= {
    settings: { provider: 'auto', openai_model: '', routstr_peer: '' },
    claude_configured: false, openai_configured: false,
    allowance_sats: 0, spent_sats: 0,
  }
  if (method === 'wallet.ecash-lnaddress') {
    ai.topUp ??= { started: Date.now(), claimed: false }
    return { address: 'preview@node.invalid', demo: true }
  }
  if (method === 'wallet.ecash-lnaddress-claim') {
    const topUp = ai.topUp
    if (!topUp || Date.now() - topUp.started < 8000) return { received_sats: 0, failed_count: 0 }
    const received = topUp.claimed ? 0 : 1000
    if (!topUp.claimed) {
      wallet.ecash_sats = (wallet.ecash_sats ?? 0) + received
      wallet.ecash_tokens = (wallet.ecash_tokens ?? 0) + 1
      topUp.claimed = true
      topUp.receiptAt = Math.floor(Date.now() / 1000)
    }
    return { received_sats: received, failed_count: 0, receipt_id: topUp.started, receipt_sats: 1000, receipt_at: topUp.receiptAt }
  }
  const remaining = () => Math.max(0, ai.allowance_sats - ai.spent_sats)
  if (method === 'system.settings.get' && params.key === 'ai_provider_status') {
    return { value: { schema: 1, settings: { ...ai.settings },
      claude_configured: ai.claude_configured, openai_configured: ai.openai_configured,
      local_ready: false, routstr_remaining_sats: remaining() } }
  }
  if (method === 'system.settings.get' && params.key === 'ai_provider') return { value: { ...ai.settings } }
  if (method === 'system.settings.set') {
    if (params.key === 'ai_provider') {
      const value = typeof params.value === 'string' ? JSON.parse(params.value) : params.value
      if (!value || !['auto', 'local', 'routstr', 'claude', 'openai'].includes(value.provider)) throw new Error('Invalid AI provider')
      ai.settings = { provider: value.provider, openai_model: String(value.openai_model ?? ''), routstr_peer: String(value.routstr_peer ?? '') }
      return { success: true }
    }
    if (['claude_api_key', 'openai_api_key'].includes(params.key)) {
      ai[params.key === 'claude_api_key' ? 'claude_configured' : 'openai_configured'] = Boolean(String(params.value ?? '').trim())
      return { success: true }
    }
  }
  if (method === 'assistant.budget-set') {
    if (!Number.isSafeInteger(params.allowance_sats) || params.allowance_sats < 0) throw new Error('Allowance must be a non-negative whole number of sats')
    ai.allowance_sats = params.allowance_sats
  }
  if (method === 'assistant.budget-get' || method === 'assistant.budget-set') {
    return { allowance_sats: ai.allowance_sats, spent_sats: ai.spent_sats, remaining_sats: remaining() }
  }
  return undefined
}
