<script setup lang="ts">
import { ref, reactive, onMounted } from 'vue'
import { rpcClient } from '@/api/rpc-client'
import { useToast } from '@/composables/useToast'

// What this node sells over the mesh: inference servers Routstr forwards to
// (this node's Local Llama, or an OpenAI-compatible server on the LAN such as
// a DGX Spark) and, per server, which models at what price. Routstr holds the
// record; the backend (routstr.selling.*) only drives its admin API.
interface Offer {
  model_id: string
  name: string
  context_length: number
  max_completion_tokens: number
  prompt_usd_per_million: number
  completion_usd_per_million: number
  enabled: boolean
  quote_sats?: number | null
}

interface Server {
  id: string
  url: string
  local: boolean
  has_key: boolean
  offers: Offer[]
}

interface ServerModel {
  id: string
  context_length: number | null
}

interface Row extends Offer {
  server_context: number | null
}

interface RelayCheck {
  url: string
  accepted: boolean
  holds_listing: boolean
  error?: string
}

// The node's Nostr listing (routstr.selling.set-listing): a public Routstr
// provider announcement naming this node's FIPS address.
interface Listing {
  enabled: boolean
  event_id?: string
  npub?: string
  endpoint?: string
  checked_at?: number
  relays: RelayCheck[]
}

interface Editor {
  loading: boolean
  error: string
  rows: Row[]
  saving: boolean
}

const toast = useToast()
const loading = ref(true)
const error = ref('')
const servers = ref<Server[]>([])
const satsPerUsd = ref<number | null>(null)
const editors = reactive<Record<string, Editor>>({})

const newUrl = ref('')
const newKey = ref('')
const adding = ref(false)
const addError = ref('')
const confirmRemove = ref<string | null>(null)
const listing = ref<Listing>({ enabled: false, relays: [] })
const listingBusy = ref(false)
const listingError = ref('')
const confirmPublish = ref(false)

const DEFAULT_CONTEXT = 8192
const DEFAULT_ANSWER = 1024
const HIGH_QUOTE_SATS = 100

async function load() {
  loading.value = true
  error.value = ''
  try {
    const res = await rpcClient.call<{ servers?: Server[]; sats_per_usd?: number | null; listing?: Listing }>({ method: 'routstr.selling.get', timeout: 30_000 })
    servers.value = res.servers ?? []
    satsPerUsd.value = res.sats_per_usd ?? null
    listing.value = res.listing ?? { enabled: false, relays: [] }
  } catch (e) {
    error.value = e instanceof Error ? e.message : 'Could not load what this node sells'
  } finally {
    loading.value = false
  }
}

function hostOf(url: string) {
  try { return new URL(url).host } catch { return url }
}

function serverLabel(server: Server) {
  return server.local ? 'This node (Local Llama)' : hostOf(server.url)
}

async function edit(server: Server) {
  editors[server.id] = { loading: true, error: '', rows: [], saving: false }
  // The reactive copy: writes to it re-render; a cancel mid-load drops it.
  const editor = editors[server.id]!
  try {
    const res = await rpcClient.call<{ models: ServerModel[] }>({ method: 'routstr.selling.server-models', params: { id: server.id }, timeout: 30_000 })
    editor.rows = res.models.map((model) => {
      const offer = server.offers.find(o => o.model_id === model.id)
      const context = offer?.context_length ?? Math.min(model.context_length ?? DEFAULT_CONTEXT, DEFAULT_CONTEXT)
      return {
        model_id: model.id,
        name: offer?.name ?? model.id,
        context_length: context,
        max_completion_tokens: offer?.max_completion_tokens ?? Math.min(DEFAULT_ANSWER, context),
        prompt_usd_per_million: offer?.prompt_usd_per_million ?? 0,
        completion_usd_per_million: offer?.completion_usd_per_million ?? 0,
        enabled: offer?.enabled ?? false,
        quote_sats: offer?.quote_sats ?? null,
        server_context: model.context_length,
      }
    })
  } catch (e) {
    editor.error = e instanceof Error ? e.message : 'Could not reach the server'
  } finally {
    editor.loading = false
  }
}

function closeEditor(id: string) {
  delete editors[id]
}

// What a buyer sends up front per message, as Routstr computes it
// (`_calculate_usd_max_costs`): the context's prompt tokens plus a full
// answer. Needs Routstr's exchange rate, read off a priced model.
function previewQuote(row: Row): number | null {
  if (!satsPerUsd.value) return null
  const ctx = Number(row.context_length)
  const answer = Number(row.max_completion_tokens)
  const prompt = Number(row.prompt_usd_per_million) / 1e6
  const completion = Number(row.completion_usd_per_million) / 1e6
  if (!(ctx > 0 && answer > 0)) return null
  const usd = ctx <= answer ? ctx * Math.max(prompt, completion) : (ctx - answer) * prompt + answer * completion
  return Math.ceil(usd * satsPerUsd.value) + 1
}

async function save(server: Server) {
  const editor = editors[server.id]
  if (!editor) return
  editor.saving = true
  editor.error = ''
  try {
    const offers = editor.rows.map(({ server_context: _ctx, quote_sats: _quote, ...offer }) => ({
      ...offer,
      context_length: Number(offer.context_length),
      max_completion_tokens: Number(offer.max_completion_tokens),
      prompt_usd_per_million: Number(offer.prompt_usd_per_million),
      completion_usd_per_million: Number(offer.completion_usd_per_million),
    }))
    const res = await rpcClient.call<{ servers?: Server[]; sats_per_usd?: number | null; listing?: Listing }>({ method: 'routstr.selling.set-offers', params: { id: server.id, offers }, timeout: 180_000 })
    servers.value = res.servers ?? []
    satsPerUsd.value = res.sats_per_usd ?? null
    if (res.listing) listing.value = res.listing
    closeEditor(server.id)
    toast.success('Saved what this node sells')
  } catch (e) {
    editor.error = e instanceof Error ? e.message : 'Could not save'
  } finally {
    editor.saving = false
  }
}

async function addServer() {
  addError.value = ''
  const url = newUrl.value.trim()
  if (!/^https?:\/\//i.test(url)) {
    addError.value = 'Enter the server’s address, e.g. http://192.168.1.50:8000/v1'
    return
  }
  adding.value = true
  try {
    const res = await rpcClient.call<{ id: string }>({ method: 'routstr.selling.add-server', params: { url, api_key: newKey.value.trim() || undefined }, timeout: 60_000 })
    newUrl.value = ''
    newKey.value = ''
    toast.success('Server connected; choose the models to sell')
    await load()
    const server = servers.value.find(s => s.id === res.id)
    if (server) await edit(server)
  } catch (e) {
    addError.value = e instanceof Error ? e.message : 'Could not connect to the server'
  } finally {
    adding.value = false
  }
}

async function removeServer(server: Server) {
  if (confirmRemove.value !== server.id) {
    confirmRemove.value = server.id
    return
  }
  confirmRemove.value = null
  try {
    await rpcClient.call({ method: 'routstr.selling.remove-server', params: { id: server.id }, timeout: 30_000 })
    closeEditor(server.id)
    toast.success(`Stopped selling from ${hostOf(server.url)}`)
    await load()
  } catch (e) {
    toast.error(e instanceof Error ? e.message : 'Could not remove the server')
  }
}

// Publishing is public, so the first press only asks for confirmation.
async function setListing(enabled: boolean) {
  if (enabled && !listing.value.enabled && !confirmPublish.value) {
    confirmPublish.value = true
    return
  }
  confirmPublish.value = false
  listingBusy.value = true
  listingError.value = ''
  try {
    listing.value = await rpcClient.call<Listing>({ method: 'routstr.selling.set-listing', params: { enabled }, timeout: 180_000 })
    const held = listing.value.relays.filter(r => r.holds_listing).length
    toast.success(enabled
      ? `Listing published; ${held} of ${listing.value.relays.length} relays have it`
      : 'Asked relays to delete the listing')
  } catch (e) {
    listingError.value = e instanceof Error ? e.message : 'Could not reach the relays'
  } finally {
    listingBusy.value = false
  }
}

function relayStatus(relay: RelayCheck) {
  if (listing.value.enabled) {
    if (relay.holds_listing) return 'Has the listing'
    return relay.accepted ? 'Accepted, not found when checked' : `Refused${relay.error ? `: ${relay.error}` : ''}`
  }
  return relay.holds_listing ? 'Still shows the listing' : 'Listing gone'
}

function relayOk(relay: RelayCheck) {
  return listing.value.enabled ? relay.holds_listing : !relay.holds_listing
}

function checkedAt() {
  return listing.value.checked_at ? new Date(listing.value.checked_at * 1000).toLocaleString() : ''
}

function sold(server: Server) {
  return server.offers.filter(o => o.enabled)
}

onMounted(load)
</script>

<template>
  <div class="mt-4 rounded-lg bg-white/5 px-4 py-3">
    <h4 class="text-sm font-medium text-white/80">What you sell</h4>
    <p class="text-xs text-white/50 mt-1">
      Models from this node’s Local Llama or from an AI server on your network (for example a DGX Spark).
      Prices are US dollars per million tokens; buyers pay in sats at the current rate.
    </p>

    <div v-if="loading" class="text-sm text-white/50 py-3">Loading…</div>
    <div v-else-if="error" class="text-sm text-red-300 py-3">
      {{ error }}
      <button class="ml-2 underline min-h-[44px]" @click="load">Retry</button>
    </div>
    <template v-else>
      <ul class="mt-3 space-y-3">
        <li v-for="server in servers" :key="server.id" class="rounded-lg bg-white/5 px-4 py-3">
          <div class="flex flex-wrap items-start justify-between gap-3">
            <div class="min-w-0">
              <div class="text-sm text-white/90">{{ serverLabel(server) }}</div>
              <div v-if="!server.local" class="text-xs font-mono text-white/50 break-all">
                {{ server.url }}<template v-if="server.has_key"> · API key set</template>
              </div>
              <div v-if="sold(server).length === 0" class="text-xs text-white/50 mt-1">Not selling any model</div>
              <div v-for="offer in sold(server)" :key="offer.model_id" class="text-xs text-white/60 mt-1">
                {{ offer.name }} · ${{ offer.prompt_usd_per_million }} / ${{ offer.completion_usd_per_million }} per million tokens<template v-if="offer.quote_sats != null"> · {{ offer.quote_sats }} sats up front per message</template>
              </div>
              <p v-if="!server.local && server.url.startsWith('http://')" class="text-xs text-orange-300 mt-1">
                Plain http: prompts and answers cross your network unencrypted.
              </p>
            </div>
            <div class="flex gap-2 shrink-0">
              <button
                v-if="!editors[server.id]"
                class="px-4 py-2 glass-button rounded-lg text-sm font-medium min-h-[44px]"
                @click="edit(server)"
              >Choose models</button>
              <button
                v-if="!server.local"
                class="px-4 py-2 glass-button rounded-lg text-sm font-medium min-h-[44px]"
                @click="removeServer(server)"
              >{{ confirmRemove === server.id ? 'Confirm remove' : 'Remove' }}</button>
            </div>
          </div>

          <div v-if="editors[server.id]" class="mt-3">
            <div v-if="editors[server.id]?.loading" class="text-sm text-white/50">Asking the server for its models…</div>
            <template v-else>
              <div v-for="(row, i) in editors[server.id]?.rows" :key="row.model_id" class="rounded-lg bg-white/5 px-3 py-3 mb-2">
                <label class="flex items-center gap-2 text-sm text-white/90 min-h-[44px]">
                  <input v-model="row.enabled" type="checkbox" class="w-5 h-5" :aria-label="`Sell ${row.model_id}`" />
                  <span class="font-mono break-all">{{ row.model_id }}</span>
                </label>
                <div class="grid grid-cols-1 sm:grid-cols-2 gap-3 mt-2">
                  <label class="text-xs text-white/60" :for="`name-${server.id}-${i}`">Name buyers see
                    <input :id="`name-${server.id}-${i}`" v-model="row.name" type="text" maxlength="80"
                      class="mt-1 w-full bg-white/5 border border-white/10 rounded-lg px-3 py-2 text-sm text-white focus:outline-none focus:border-white/30" />
                  </label>
                  <label class="text-xs text-white/60" :for="`ctx-${server.id}-${i}`">Context (tokens)
                    <input :id="`ctx-${server.id}-${i}`" v-model.number="row.context_length" type="number" min="512"
                      :max="row.server_context ?? undefined" :disabled="server.local"
                      class="mt-1 w-full bg-white/5 border border-white/10 rounded-lg px-3 py-2 text-sm text-white font-mono focus:outline-none focus:border-white/30 disabled:opacity-60" />
                    <span v-if="server.local" class="block mt-1 text-white/40">Set by Local Llama</span>
                    <span v-else-if="row.server_context" class="block mt-1 text-white/40">Server allows up to {{ row.server_context }}</span>
                  </label>
                  <label class="text-xs text-white/60" :for="`answer-${server.id}-${i}`">Longest answer (tokens)
                    <input :id="`answer-${server.id}-${i}`" v-model.number="row.max_completion_tokens" type="number" min="16"
                      class="mt-1 w-full bg-white/5 border border-white/10 rounded-lg px-3 py-2 text-sm text-white font-mono focus:outline-none focus:border-white/30" />
                  </label>
                  <div class="grid grid-cols-2 gap-2">
                    <label class="text-xs text-white/60" :for="`in-${server.id}-${i}`">$ per 1M prompt
                      <input :id="`in-${server.id}-${i}`" v-model.number="row.prompt_usd_per_million" type="number" min="0" step="0.01"
                        class="mt-1 w-full bg-white/5 border border-white/10 rounded-lg px-3 py-2 text-sm text-white font-mono focus:outline-none focus:border-white/30" />
                    </label>
                    <label class="text-xs text-white/60" :for="`out-${server.id}-${i}`">$ per 1M answer
                      <input :id="`out-${server.id}-${i}`" v-model.number="row.completion_usd_per_million" type="number" min="0" step="0.01"
                        class="mt-1 w-full bg-white/5 border border-white/10 rounded-lg px-3 py-2 text-sm text-white font-mono focus:outline-none focus:border-white/30" />
                    </label>
                  </div>
                </div>
                <p v-if="previewQuote(row) != null" class="text-xs mt-2" :class="(previewQuote(row) ?? 0) > HIGH_QUOTE_SATS ? 'text-orange-300' : 'text-white/50'">
                  Buyers send about {{ previewQuote(row) }} sats up front per message; the unused part comes back.
                  <template v-if="(previewQuote(row) ?? 0) > HIGH_QUOTE_SATS"> That may exceed buyers’ budgets; a smaller context or answer limit lowers it.</template>
                </p>
              </div>
              <div v-if="editors[server.id]?.error" class="alert-error text-sm mb-2">{{ editors[server.id]?.error }}</div>
              <div class="flex flex-wrap gap-2">
                <button
                  class="path-action-button path-action-button--continue px-4 py-2 text-sm min-h-[44px]"
                  :disabled="editors[server.id]?.saving || editors[server.id]?.rows.length === 0"
                  @click="save(server)"
                >{{ editors[server.id]?.saving ? 'Saving…' : 'Save' }}</button>
                <button class="px-4 py-2 glass-button rounded-lg text-sm font-medium min-h-[44px]" @click="closeEditor(server.id)">Cancel</button>
              </div>
            </template>
          </div>
        </li>
      </ul>
      <p v-if="servers.length === 0" class="text-sm text-white/60 mt-3">Install Routstr Provider to sell AI.</p>

      <div v-if="servers.length > 0" class="mt-4 rounded-lg bg-white/5 px-4 py-3">
        <h5 class="text-sm text-white/80">Announce on Nostr</h5>
        <p class="text-xs text-white/50 mt-1">
          Lists the models and prices above on Routstr’s public relays, so other mesh nodes can find this node.
          Anyone can see this node’s mesh address, mints and prices; only nodes on the FIPS mesh can buy.
        </p>
        <p v-if="listing.enabled" class="text-xs text-white/60 mt-2">
          Published<template v-if="checkedAt()">, checked {{ checkedAt() }}</template>. Saving prices publishes again.
          <span v-if="listing.endpoint" class="block font-mono text-white/40 break-all mt-1">{{ listing.endpoint }}</span>
        </p>
        <ul v-if="listing.relays.length" class="mt-2 space-y-1" aria-label="Relays">
          <li v-for="relay in listing.relays" :key="relay.url" class="text-xs flex flex-wrap gap-x-2">
            <span class="font-mono text-white/60 break-all">{{ relay.url }}</span>
            <span :class="relayOk(relay) ? 'text-green-300' : 'text-orange-300'">{{ relayStatus(relay) }}</span>
          </li>
        </ul>
        <p v-if="confirmPublish" class="text-xs text-orange-300 mt-2">
          This publishes to public relays. Press again to confirm.
        </p>
        <div v-if="listingError" class="mt-2 alert-error text-sm">{{ listingError }}</div>
        <div class="flex flex-wrap gap-2 mt-3">
          <button
            class="px-4 py-2 glass-button rounded-lg text-sm font-medium disabled:opacity-50 min-h-[44px]"
            :disabled="listingBusy"
            @click="setListing(true)"
          >{{ listingBusy ? 'Talking to relays…' : listing.enabled ? 'Publish again' : confirmPublish ? 'Confirm publish' : 'Publish listing' }}</button>
          <button
            v-if="listing.enabled"
            class="px-4 py-2 glass-button rounded-lg text-sm font-medium disabled:opacity-50 min-h-[44px]"
            :disabled="listingBusy"
            @click="setListing(false)"
          >Withdraw listing</button>
        </div>
      </div>

      <div class="mt-4">
        <h5 class="text-sm text-white/80">Add a server on your network</h5>
        <p class="text-xs text-white/50 mt-1">Any OpenAI-compatible server: llama.cpp, vLLM, Ollama or NVIDIA NIM. Use its LAN address and port.</p>
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3 mt-2">
          <label class="text-xs text-white/60" for="sell-server-url">Address
            <input id="sell-server-url" v-model="newUrl" type="text" spellcheck="false" autocomplete="off"
              placeholder="http://192.168.1.50:8000/v1"
              class="mt-1 w-full bg-white/5 border border-white/10 rounded-lg px-3 py-2 text-sm text-white font-mono placeholder-white/30 focus:outline-none focus:border-white/30"
              @keydown.enter="addServer" />
          </label>
          <label class="text-xs text-white/60" for="sell-server-key">API key (if the server needs one)
            <input id="sell-server-key" v-model="newKey" type="password" autocomplete="off"
              class="mt-1 w-full bg-white/5 border border-white/10 rounded-lg px-3 py-2 text-sm text-white font-mono focus:outline-none focus:border-white/30" />
          </label>
        </div>
        <button
          class="mt-3 px-4 py-2 glass-button rounded-lg text-sm font-medium disabled:opacity-50 min-h-[44px]"
          :disabled="adding || newUrl.trim() === ''"
          @click="addServer"
        >{{ adding ? 'Connecting…' : 'Connect' }}</button>
        <div v-if="addError" class="mt-3 alert-error text-sm">{{ addError }}</div>
      </div>
    </template>
  </div>
</template>
