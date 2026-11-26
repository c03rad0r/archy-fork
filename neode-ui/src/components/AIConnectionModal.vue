<template>
  <BaseModal :manage-history="false" :show="show" title="Connect your AI" max-width="max-w-md" :trap-focus="true" @close="close">
    <template #header>
      <ol v-if="mode === 'routstr'" aria-label="Setup progress" class="flex gap-2 mb-6">
        <li v-for="(label, index) in ['Fund', 'Limit', 'Connect']" :key="label" :aria-current="step === index + 1 ? 'step' : undefined" class="flex-1">
          <div class="h-1 rounded-full mb-2" :class="step >= index + 1 ? 'bg-orange-400' : 'bg-white/10'" />
          <span class="text-xs" :class="step === index + 1 ? 'text-white' : 'text-white/40'">{{ index + 1 }}. {{ label }}</span>
        </li>
      </ol>
    </template>
    <p v-if="loading" role="status" class="text-sm text-white/60 mb-3">Checking this node…</p>
    <p v-if="error" role="alert" class="text-sm text-amber-200 mb-3">{{ error }}</p>
    <section v-if="mode === null" aria-label="AI providers" class="space-y-3">
      <p class="text-sm text-white/60">Choose how to connect your AI.</p>
      <button v-for="choice in choices" :key="choice.id" class="glass-button w-full rounded-xl px-4 py-3 text-left text-sm text-white" :disabled="loading || saving" @click="choose(choice.id)">{{ choice.label }}</button>
      <button v-if="status?.local_ready" class="glass-button w-full rounded-xl px-4 py-3 text-left text-sm text-white" :disabled="loading || saving" @click="useLocal">Local AI</button>
    </section>
    <div v-if="mode === 'routstr'" class="space-y-4">
      <section v-if="step === 1" aria-labelledby="ai-fund-title" class="space-y-4">
        <div v-show="!fundingSuccess"><p class="sr-only">Step 1 of 3</p><h4 id="ai-fund-title" ref="stepHeading" tabindex="-1" class="text-xl font-medium text-white outline-none">Add funds for AI</h4><p class="text-sm text-white/60 mt-2">Routstr uses ecash to pay for AI.</p></div>
        <p v-show="!fundingSuccess" class="text-sm text-white/80">Ecash balance: {{ balance === null ? 'Unavailable' : balance.toLocaleString() + ' sats' }}</p>
        <AISetupTopUp :auto-start="balance === 0 || fundingRequested" :active="show && step === 1 && mode === 'routstr'" @received="onTopUpReceived" @continue="nextFromFunds" />
        <details v-if="!fundingSuccess && (visibleChoices.length > 1 || status?.local_ready)" class="text-sm text-white/60">
          <summary class="cursor-pointer py-2">Use an existing AI connection</summary>
          <div class="flex flex-wrap gap-2 mt-2">
            <button v-for="choice in visibleChoices.filter(c => c.id !== 'routstr')" :key="choice.id" class="glass-button flex-1 rounded-lg px-3 py-2 text-white" @click="choose(choice.id)">{{ choice.label }}</button>
            <button v-if="status?.local_ready" class="glass-button flex-1 rounded-lg px-3 py-2 text-white" :disabled="saving" @click="useLocal">Use local AI</button>
          </div>
        </details>
      </section>
      <section v-else-if="step === 2" aria-labelledby="ai-limit-title" class="space-y-4">
        <div><p class="sr-only">Step 2 of 3</p><h4 id="ai-limit-title" ref="stepHeading" tabindex="-1" class="text-xl font-medium text-white outline-none">Set a spending limit</h4><p class="text-sm text-white/60 mt-2">Choose the maximum total sats AI can spend. You can change this in Settings.</p></div>
        <label for="ai-setup-allowance" class="block text-sm text-white/80">Spending limit (sats)</label>
        <div class="flex gap-2" aria-label="Spending limit presets">
          <button v-for="amount in [5000, 10000, 100000]" :key="amount" type="button" class="glass-button flex-1 rounded-lg px-2 py-2 text-sm text-white" :aria-pressed="allowanceDraft === String(amount)" :disabled="saving || budgetLoading" @click="allowanceDraft = String(amount)">{{ amount.toLocaleString() }}</button>
        </div>
        <input id="ai-setup-allowance" v-model="allowanceDraft" inputmode="numeric" type="text" placeholder="e.g. 1000" class="input-glass w-full" :disabled="saving || budgetLoading" @keydown.enter="saveAllowance" />
        <p v-if="budgetLoading" role="status" class="text-sm text-white/50">Checking your allowance…</p>
        <p v-if="spent > 0" class="text-sm text-white/60">{{ spent.toLocaleString() }} sats already spent. This history is kept.</p>
        <p class="text-xs text-white/50">This sets a limit. It does not make a payment.</p>
      </section>
      <section v-else aria-labelledby="ai-connect-title" class="space-y-4">
        <div><p class="sr-only">Step 3 of 3</p><h4 id="ai-connect-title" ref="stepHeading" tabindex="-1" class="text-xl font-medium text-white outline-none">Ready to connect</h4><p class="text-sm text-white/60 mt-2">Connect to Routstr, then choose a model in chat.</p></div>
        <dl class="rounded-xl bg-white/5 p-4 text-sm space-y-3">
          <div class="flex justify-between gap-3"><dt class="text-white/50">Connection</dt><dd class="text-white">Routstr</dd></div>
          <div class="flex justify-between gap-3"><dt class="text-white/50">Ecash balance</dt><dd class="text-white">{{ balance?.toLocaleString() ?? 'Unavailable' }}{{ balance === null ? '' : ' sats' }}</dd></div>
          <div class="flex justify-between gap-3"><dt class="text-white/50">Available allowance</dt><dd class="text-white">{{ status?.routstr_remaining_sats.toLocaleString() ?? '0' }} sats</dd></div>
        </dl>
        <p class="text-xs text-white/50">Prices and privacy depend on the model you choose. Connecting does not send a payment.</p>
      </section>
    </div>
    <form v-if="mode === 'claude' || mode === 'openai'" class="space-y-3" @submit.prevent="save">
      <p class="text-xs text-white/60">{{ mode === 'openai' ? 'Use an OpenAI API key with API billing. Choose a chat model your project can access.' : 'Use your Anthropic API key. Usage is billed to that API account.' }}</p>
      <p v-if="configured" class="text-sm text-white/70" role="status">Your {{ mode === 'claude' ? 'Claude' : 'OpenAI' }} API key from Settings is ready to use.</p>
      <button v-if="configured && !replacingKey" type="button" class="glass-button rounded-lg px-4 py-2 text-sm text-white w-full" @click="replacingKey = true">Change API key</button>
      <template v-if="status && (!configured || replacingKey)">
        <label class="block text-sm text-white/80" for="ai-connection-key">{{ mode === 'openai' ? 'OpenAI' : 'Claude' }} API key</label>
        <input id="ai-connection-key" v-model="key" type="password" autocomplete="off" spellcheck="false" class="input-glass w-full" placeholder="Paste API key" :disabled="saving" />
      </template>
      <template v-if="mode === 'openai'">
        <label class="block text-sm text-white/80" for="ai-connection-model">Model ID</label>
        <input id="ai-connection-model" v-model="model" type="text" spellcheck="false" class="input-glass w-full" placeholder="Enter your OpenAI model ID" :disabled="saving" />
      </template>
      <button class="glass-button rounded-lg px-4 py-2 text-sm text-white w-full" :disabled="saving || loading || (!key.trim() && !configured) || (mode === 'openai' && !model.trim())">{{ saving ? 'Saving…' : configured && !key.trim() ? (mode === 'claude' ? 'Use Claude' : 'Use OpenAI') : 'Save and continue' }}</button>
    </form>

    <template v-if="mode !== null && !(mode === 'routstr' && step === 1 && fundingSuccess)" #footer>
      <div v-if="mode === 'routstr'" class="flex items-center justify-between gap-3">
        <button class="rounded-lg px-3 py-2 text-sm text-white/70 hover:bg-white/10" :disabled="saving" @click="step === 1 ? close() : back()">{{ step === 1 ? 'Not now' : 'Back' }}</button>
        <button v-if="step === 1" class="glass-button rounded-lg px-5 py-3 text-sm text-white" :disabled="loading || saving" @click="nextFromFunds">Next</button>
        <button v-else-if="step === 2" class="glass-button rounded-lg px-5 py-3 text-sm text-white" :disabled="saving || budgetLoading" @click="saveAllowance">{{ saving ? 'Saving…' : 'Save and continue' }}</button>
        <button v-else class="glass-button rounded-lg px-5 py-3 text-sm text-white" :disabled="saving || loading" @click="continueRoutstr">{{ saving ? 'Connecting…' : 'Use Routstr' }}</button>
      </div>
      <button v-else class="w-full rounded-lg px-3 py-2 text-sm text-white/70 hover:bg-white/10" :disabled="saving" @click="providerPicker ? showProviders() : choose('routstr')">Back</button>
    </template>
  </BaseModal>
</template>
<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue'
import { useModalHistory } from '@/composables/useModalHistory'
import { rpcClient } from '@/api/rpc-client'
import BaseModal from './BaseModal.vue'
import AISetupTopUp from './AISetupTopUp.vue'

type Choice = 'claude' | 'openai' | 'routstr'
interface ProviderStatus {
  schema: number
  settings: { provider: 'auto' | 'local' | 'routstr' | 'claude' | 'openai'; openai_model: string; routstr_peer?: string }
  claude_configured: boolean
  openai_configured: boolean
  local_ready: boolean | null
  routstr_remaining_sats: number
}
const props = defineProps<{ show: boolean }>()
const emit = defineEmits<{ close: []; configured: [provider: Choice | 'auto' | 'local', model?: string, available?: ('claude' | 'openai' | 'local')[]] }>()
const choices: { id: Choice; label: string }[] = [{ id: 'routstr', label: 'Routstr · sats' }, { id: 'claude', label: 'Claude API' }, { id: 'openai', label: 'OpenAI API' }]
const visibleChoices = computed(() => choices.filter(choice => choice.id === 'routstr' || (choice.id === 'claude' ? status.value?.claude_configured : status.value?.openai_configured)))
// Keep one browser Back entry while switching between connection, funding and scan.
useModalHistory(computed(() => props.show), close)
const mode = ref<Choice | null>('routstr')
const providerPicker = ref(false)
const fundingRequested = ref(false)
function showProviders() { providerPicker.value = true; fundingRequested.value = false; key.value = ''; replacingKey.value = false; error.value = ''; mode.value = null }
const key = ref('')
const replacingKey = ref(false)
const model = ref('')
const status = ref<ProviderStatus | null>(null)
const balance = ref<number | null>(null)
const error = ref('')
const loading = ref(false)
const saving = ref(false)
const step = ref(1)
const fundingSuccess = ref(false)
function onTopUpReceived() { fundingSuccess.value = true; void refreshBalance() }
const stepHeading = ref<HTMLElement | null>(null)
let flowEpoch = 0
watch(step, async () => { await nextTick(); stepHeading.value?.focus() })
const allowanceDraft = ref('')
const spent = ref(0)
const budgetLoading = ref(false)
let budgetLoaded = false
function back() { fundingSuccess.value = false; error.value = ''; step.value = Math.max(1, step.value - 1) }
async function loadBudget() {
  if (budgetLoaded) return
  budgetLoading.value = true
  const epoch = flowEpoch
  try {
    const budget = await rpcClient.call<{ allowance_sats: number; spent_sats: number; remaining_sats: number }>({ method: 'assistant.budget-get' })
    if (epoch !== flowEpoch || !props.show) return
    if (!Number.isSafeInteger(budget.allowance_sats) || !Number.isSafeInteger(budget.spent_sats)) throw new Error('Invalid budget')
    spent.value = budget.spent_sats
    allowanceDraft.value = budget.allowance_sats > 0 ? String(budget.allowance_sats) : ''
    budgetLoaded = true
  } catch { error.value = 'Could not check the spending limit. Go back and try again.' }
  finally { budgetLoading.value = false }
}
async function nextFromFunds() {
  if (saving.value) return
  saving.value = true; error.value = ''
  const epoch = flowEpoch
  try {
    const current = await refreshBalance()
    if (epoch !== flowEpoch || !props.show) return
    if (current === null) { error.value = 'Could not check the ecash balance. Try again when this node is reachable.'; return }
    if (current <= 0) { error.value = 'Add ecash to this node before continuing.'; return }
    step.value = 2
    await loadBudget()
  } finally { saving.value = false }
}
async function saveAllowance() {
  if (saving.value || budgetLoading.value) return
  error.value = ''
  if (!budgetLoaded) { await loadBudget(); if (!budgetLoaded) return }
  const text = allowanceDraft.value.trim()
  const value = Number(text)
  if (!/^\d+$/.test(text) || !Number.isSafeInteger(value) || value <= spent.value) {
    error.value = spent.value > 0 ? `Set a limit above the ${spent.value} sats already spent.` : 'Enter a spending limit of at least 1 sat.'
    return
  }
  saving.value = true
  const epoch = flowEpoch
  try {
    await rpcClient.call({ method: 'assistant.budget-set', params: { allowance_sats: value } })
    const state = await refresh()
    if (!state || epoch !== flowEpoch || !props.show) return
    if (state.routstr_remaining_sats <= 0) { error.value = 'No allowance remains. Increase the spending limit.'; return }
    step.value = 3
  } catch { error.value = 'Could not save the spending limit. Try again.' }
  finally { saving.value = false }
}
const configured = computed(() => mode.value === 'claude' ? status.value?.claude_configured : status.value?.openai_configured)
function availableProviders(): ('claude' | 'openai' | 'local')[] {
  const result: ('claude' | 'openai' | 'local')[] = []
  if (status.value?.claude_configured) result.push('claude')
  if (status.value?.openai_configured) result.push('openai')
  if (status.value?.local_ready === true) result.push('local')
  return result
}
let refreshPromise: Promise<ProviderStatus | null> | null = null
async function refresh(): Promise<ProviderStatus | null> {
  if (refreshPromise) return refreshPromise
  loading.value = true
  refreshPromise = (async () => {
    try {
      const response = await rpcClient.call<{ value: ProviderStatus | null }>({ method: 'system.settings.get', params: { key: 'ai_provider_status' }, timeout: 8000 })
      if (response.value?.schema !== 1) throw new Error('AI connection setup needs the matching node update.')
      status.value = response.value
      if (!model.value) model.value = response.value.settings.openai_model || ''
      return response.value
    } catch {
      error.value = 'Could not check AI connections. Try again when this node is reachable.'
      return null
    } finally { loading.value = false; refreshPromise = null }
  })()
  return refreshPromise
}
async function checkNeeded(): Promise<boolean> {
  const state = await refresh()
  if (!state) return false // An unavailable status endpoint is not proof of missing configuration.
  if (state.settings.provider === 'openai') return !state.openai_configured
  if (state.settings.provider === 'claude') return !state.claude_configured
  if (state.settings.provider === 'local') return state.local_ready === false
  if (state.settings.provider === 'routstr' || (state.local_ready === false && !state.claude_configured)) {
    if (state.routstr_remaining_sats <= 0) return true
    await refreshBalance()
    return balance.value === 0
  }
  return false
}
let balanceRequest = 0
async function refreshBalance(): Promise<number | null> {
  const request = ++balanceRequest
  balance.value = null
  let value: number | null = null
  try {
    const result = await rpcClient.call<{ balance_sats: number }>({ method: 'wallet.ecash-balance', timeout: 8000 })
    value = Number.isFinite(result.balance_sats) ? result.balance_sats : null
  } catch { /* An outage is unknown, not an empty wallet. */ }
  // Funding/scan can finish while an earlier balance read is still pending.
  if (request !== balanceRequest) return null
  balance.value = value
  return value
}
function choose(choice: Choice) { fundingSuccess.value = false; key.value = ''; replacingKey.value = false; error.value = ''; mode.value = choice; if (choice === 'routstr') { step.value = 1; void refreshBalance() } }
function close() { key.value = ''; emit('close') }
async function save() {
  if ((mode.value !== 'claude' && mode.value !== 'openai') || saving.value) return
  const provider = mode.value
  saving.value = true; error.value = ''
  try {
    if (key.value.trim()) {
      await rpcClient.call({ method: 'system.settings.set', params: { key: `${provider}_api_key`, value: key.value.trim() } })
      key.value = ''
      if (status.value) status.value[provider === 'claude' ? 'claude_configured' : 'openai_configured'] = true
    } else if (!configured.value) return
    await rpcClient.call({ method: 'system.settings.set', params: { key: 'ai_provider', value: JSON.stringify({ provider, openai_model: model.value.trim(), routstr_peer: status.value?.settings.routstr_peer ?? '' }) } })
    emit('configured', provider, provider === 'openai' ? model.value.trim() : undefined, availableProviders()); close()
  } catch { error.value = 'Could not save the connection. Check the key and model, then retry.' }
  finally { saving.value = false }
}
async function useLocal() {
  error.value = ''
  try {
    await rpcClient.call({ method: 'system.settings.set', params: { key: 'ai_provider', value: JSON.stringify({ provider: 'local', openai_model: model.value, routstr_peer: status.value?.settings.routstr_peer ?? '' }) } })
    emit('configured', 'local', undefined, availableProviders()); close()
  } catch { error.value = 'Could not select local AI. Try again.' }
}
async function continueRoutstr() {
  if (saving.value) return
  saving.value = true; error.value = ''
  const epoch = flowEpoch
  try {
    const [state, currentBalance] = await Promise.all([refresh(), refreshBalance()])
    if (!state || epoch !== flowEpoch || !props.show) return
    if (state.routstr_remaining_sats <= 0) { error.value = 'Set a spending allowance before using Routstr.'; step.value = 2; return }
    if (currentBalance === null) { error.value = 'Could not check the ecash balance. Try again when this node is reachable.'; return }
    if (currentBalance <= 0) { error.value = 'Add ecash to this node before using Routstr.'; step.value = 1; return }
    await rpcClient.call({ method: 'system.settings.set', params: { key: 'ai_provider', value: JSON.stringify({ provider: 'routstr', openai_model: model.value, routstr_peer: state.settings.routstr_peer ?? '' }) } })
    if (epoch !== flowEpoch || !props.show) return
    emit('configured', 'routstr', undefined, availableProviders()); close()
  } catch { error.value = 'Could not select Routstr. Try again.' }
  finally { saving.value = false }
}
watch(() => props.show, open => {
  flowEpoch++
  if (open) { fundingSuccess.value = false; step.value = 1; budgetLoaded = false; error.value = ''; void refresh(); if (mode.value === 'routstr') void refreshBalance() }
  else { key.value = ''; replacingKey.value = false }
})
async function syncSelection() { const state = await refresh(); if (state) emit('configured', state.settings.provider, state.settings.provider === 'openai' ? state.settings.openai_model : undefined, availableProviders()) }
defineExpose({ checkNeeded, syncSelection, showProviders, showRoutstr: () => { providerPicker.value = false; fundingRequested.value = true; choose('routstr') } })
</script>
