<script setup lang="ts">
import { computed, onBeforeUnmount, onDeactivated, onMounted, ref, useId, watch } from 'vue'
import { useRouter } from 'vue-router'
import { rpcClient } from '@/api/rpc-client'
import { HardwareInventory, type HardwareListing } from '@/utils/hardwareListings'
import DeviceModel from '@/components/DeviceModel.vue'
import BaseModal from '@/components/BaseModal.vue'

const props = withDefaults(defineProps<{ expanded?: boolean; standalone?: boolean; routeOnBuy?: boolean; kind?: 'router' | 'phone' | 'lora' }>(), { expanded: false, kind: 'router' })
const emit = defineEmits<{ open: []; close: [] }>()
const titleId = useId()
const router = useRouter()
const productPaths = { router: '/dashboard/server/openwrt/products', phone: '/dashboard/setup/non-surveillance-phone/products', lora: '/dashboard/mesh/products' }

const relayUrls = ref<string[]>([])
const DEV_ROUTER_LISTINGS: HardwareListing[] = [
  { id: 'dev-beryl-ax', pubkey: 'archipelago-demo-seller', title: 'GL.iNet Beryl AX (GL-MT3000)', summary: 'Wi‑Fi 6 travel router with OpenWrt, WireGuard and mesh-ready firmware.', content: '', location: 'London, UK', status: 'active', image: '/assets/img/router-mockups/beryl-ax.webp', price: { amount: '89', currency: 'EUR' }, relay: 'development mock' },
  { id: 'dev-flint-2', pubkey: 'openwrt-demo-seller', title: 'GL.iNet Flint 2', summary: 'Dual 2.5G Ethernet OpenWrt router for a home gateway or node controller.', content: '', location: 'Berlin, DE', status: 'active', image: '/assets/img/router-mockups/flint-2.webp', price: { amount: '159', currency: 'EUR' }, relay: 'development mock' },
  { id: 'dev-nano-pi', pubkey: 'community-demo-seller', title: 'NanoPi R5S OpenWrt gateway', summary: 'Compact RK3568 gateway with three Ethernet ports and community support.', content: '', location: 'Amsterdam, NL', status: 'active', image: '/assets/img/router-mockups/nanopi-r5s.webp', price: { amount: '74', currency: 'EUR' }, relay: 'development mock' },
]
const DEV_PHONE_LISTINGS: HardwareListing[] = [
  { id: 'dev-pixel-9', pubkey: 'privacy-demo-seller', title: 'Pixel 9 · GrapheneOS ready', summary: 'Unlocked Pixel with a long update runway and a fresh install path.', content: '', location: 'London, UK', status: 'active', image: '/assets/img/phone-mockups/pixel-9.webp', price: { amount: '499', currency: 'EUR' }, relay: 'development mock' },
  { id: 'dev-pixel-9a', pubkey: 'mobile-demo-seller', title: 'Pixel 9a · unlocked', summary: 'Compact everyday Pixel. Check the bootloader can be unlocked before buying.', content: '', location: 'Berlin, DE', status: 'active', image: '/assets/img/phone-mockups/pixel-9a.webp', price: { amount: '339', currency: 'EUR' }, relay: 'development mock' },
  { id: 'dev-pixel-10', pubkey: 'phone-demo-seller', title: 'Pixel 10 · GrapheneOS ready', summary: 'A newer Pixel for private, independent mobile computing.', content: '', location: 'Amsterdam, NL', status: 'active', image: '/assets/img/phone-mockups/pixel-10.webp', price: { amount: '699', currency: 'EUR' }, relay: 'development mock' },
]
const DEV_LORA_LISTINGS: HardwareListing[] = [
  { id: 'dev-t-deck', pubkey: 'demo-radio-seller', title: 'LILYGO T-Deck', summary: 'Handheld LoRa device with a screen and keyboard. Check firmware support and radio region with the seller.', content: '', location: 'London, UK', status: 'active', image: '', price: { amount: '89', currency: 'EUR' }, relay: 'development mock' },
  { id: 'dev-t-echo', pubkey: 'demo-radio-seller', title: 'LILYGO T-Echo', summary: 'Compact e-paper LoRa handheld. Confirm the exact hardware revision and firmware before buying.', content: '', location: 'Berlin, DE', status: 'active', image: '', price: { amount: '65', currency: 'EUR' }, relay: 'development mock' },
  { id: 'dev-heltec', pubkey: 'demo-radio-seller', title: 'Heltec V3', summary: 'Small LoRa development board. Ask the seller about enclosure, antenna and supported firmware.', content: '', location: 'Amsterdam, NL', status: 'active', image: '', price: { amount: '29', currency: 'EUR' }, relay: 'development mock' },
]
const hardwareCopy = computed(() => props.kind === 'phone'
  ? { eyebrow: 'Private mobile', title: 'Ready for a phone that answers to you?', message: 'Choose an unlockable Pixel. Install GrapheneOS. Lock the bootloader for verified boot.', buy: 'Buy phone', listings: 'Pixel phones for sale', plural: 'Pixel phones', singular: 'Pixel phone' }
  : props.kind === 'lora'
  ? { eyebrow: 'LoRa mesh', title: 'Take your conversations off-grid', message: 'Find a LoRa device from your configured relays. Choose hardware and firmware supported by your mesh, with the right radio band for your region.', buy: 'Buy LoRa device', listings: 'LoRa devices for sale', plural: 'LoRa devices', singular: 'LoRa device' }
  : { eyebrow: 'OpenWrt gateway', title: 'Not got an OpenWrt router?', message: 'Browse community-published router listings from Nostr marketplaces. We’ll add Archipelago checkout after discovery is in place.', buy: 'Buy router', listings: 'OpenWrt routers for sale', plural: 'OpenWrt routers', singular: 'OpenWrt router' })
const devListings = computed(() => props.kind === 'phone' ? DEV_PHONE_LISTINGS : props.kind === 'lora' ? DEV_LORA_LISTINGS : DEV_ROUTER_LISTINGS)
const topicTags = computed(() => props.kind === 'phone' ? ['pixel'] : props.kind === 'lora' ? ['lora', 'meshcore', 'meshtastic', 't-deck', 'heltec'] : ['openwrt', 'router', 'gl-inet', 'beryl', 'flint'])
const open = ref(false)
const carousel = ref<HTMLElement>()
const listings = ref<HardwareListing[]>([])
const loading = ref(false)
const error = ref('')
const selected = ref<HardwareListing | null>(null)
let requestId = 0
let sockets: WebSocket[] = []

function closeSockets() {
  sockets.forEach(socket => socket.close())
  sockets = []
}
async function search() {
  const run = ++requestId
  closeSockets(); loading.value = true; error.value = ''
  // A fresh relay lookup must not present a previous search as current inventory.
  listings.value = []
  selected.value = null
  let configuredUrls: string[] = []
  let configurationFailed = false
  try {
    const configured = await rpcClient.call<{ relays?: Array<{ url?: string; enabled?: boolean }> }>({ method: 'nostr.list-relays', params: {} })
    configuredUrls = (configured.relays ?? [])
      .filter(relay => relay.enabled !== false && typeof relay.url === 'string' && /^wss?:\/\//.test(relay.url))
      .map(relay => relay.url!.replace(/\/$/, ''))
  } catch {
    configurationFailed = true
  }
  if (run !== requestId) return
  relayUrls.value = configuredUrls
  if (!relayUrls.value.length) {
    if (import.meta.env.DEV) {
      listings.value = devListings.value
      loading.value = false
      return
    }
    loading.value = false
    error.value = configurationFailed
      ? 'Unable to load configured Nostr relays. Close and reopen discovery to try again.'
      : 'No Archipelago Nostr relays are configured. Add a relay in Settings → Nostr Relays and try again.'
    return
  }
  const subscription = `archy-${props.kind}-${run}`
  const found = new HardwareInventory()
  let completedRelays = 0
  await Promise.all(relayUrls.value.map(relay => new Promise<void>(resolve => {
    let settled = false
    const finish = () => { if (!settled) { settled = true; resolve() } }
    let socket: WebSocket
    try { socket = new WebSocket(relay) } catch { finish(); return }
    sockets.push(socket)
    const timer = window.setTimeout(() => { socket.close(); finish() }, 8000)
    socket.addEventListener('open', () => {
      if (run !== requestId || settled) return
      socket.send(JSON.stringify(['REQ', subscription, {
        kinds: [30402],
        '#t': topicTags.value,
        limit: 100,
      }, {
        // Include signed deletion requests; the inventory verifies author ownership.
        kinds: [30402, 5],
        limit: 200,
      }]))
    })
    socket.addEventListener('message', message => {
      try {
        if (typeof message.data !== 'string' || message.data.length > 262144) return
        const packet = JSON.parse(message.data) as [string, string, unknown]
        if (run !== requestId || settled || !Array.isArray(packet) || packet[1] !== subscription) return
        if (packet[0] === 'EVENT') {
          found.accept(packet[2], relay)
        }
        if (packet[0] === 'EOSE') { completedRelays++; window.clearTimeout(timer); socket.close(); finish() }
      } catch { /* Ignore malformed relay frames. */ }
    })
    socket.addEventListener('error', () => { window.clearTimeout(timer); finish() })
    socket.addEventListener('close', () => { window.clearTimeout(timer); finish() })
  })))
  if (run !== requestId) return
  const current = found.listings(props.kind)
  listings.value = current.length ? current : import.meta.env.DEV ? devListings.value : []
  loading.value = false
  if (!listings.value.length) error.value = completedRelays
    ? `No active ${hardwareCopy.value.singular} listings found on your configured relays.`
    : 'Configured Nostr relays did not complete discovery. Close and reopen to try again.'
}
function openShop() {
  if (props.routeOnBuy) { void router.push(productPaths[props.kind]); return }
  open.value = true
  if (import.meta.env.DEV) listings.value = devListings.value
  emit('open')
  void search()
}
function closeShop() { requestId++; open.value = false; selected.value = null; closeSockets(); emit('close') }
function moveCarousel(direction: number) {
  const list = carousel.value
  const card = list?.querySelector<HTMLElement>('.router-marketplace__card')
  if (list && card) list.scrollBy({ left: direction * (card.offsetWidth + 16), behavior: 'smooth' })
}
function formatPrice(item: HardwareListing) {
  if (!item.price) return 'Price on request'
  return `${item.price.amount} ${item.price.currency.toUpperCase()}${item.price.frequency ? ` / ${item.price.frequency}` : ''}`
}
watch(() => props.kind, () => { if (open.value) void search() })
onMounted(() => { if (props.standalone) openShop() })
onDeactivated(closeShop)
onBeforeUnmount(() => { requestId++; closeSockets() })
</script>

<template>
  <section class="router-marketplace lg:mt-0" :class="{ 'router-marketplace--expanded': props.expanded }" :aria-labelledby="titleId">
    <div class="glass-card p-5 md:p-6">
      <template v-if="!open">
        <p class="text-xs uppercase tracking-[.18em] text-white/40">{{ hardwareCopy.eyebrow }}</p>
        <h2 :id="titleId" class="text-base font-semibold text-white mt-1">{{ hardwareCopy.title }}</h2>
        <p class="text-sm text-white/55 mt-2 max-w-2xl">{{ hardwareCopy.message }}</p>
        <button type="button" class="glass-button router-marketplace__cta mt-4" @click="openShop">
          {{ hardwareCopy.buy }}
          <span aria-hidden="true">→</span>
        </button>
      </template>
      <template v-else>
      <div class="flex flex-wrap items-start justify-between gap-3 mb-2">
        <div>
          <h2 :id="titleId" class="text-base font-semibold text-white">{{ hardwareCopy.listings }}</h2>
          <p class="text-xs text-white/50 mt-1">{{ listings[0]?.relay === 'development mock' ? 'Development preview · conceptual images and sample prices' : 'Signed NIP-99 listings from your configured relays. Seller claims are not endorsed.' }}</p>
        </div>
        <div class="flex items-center gap-2" :class="{ 'hidden md:flex': props.standalone }">
          <button type="button" class="router-marketplace__nav" :disabled="loading || !listings.length" :aria-label="`Previous ${props.kind} listing`" @click="moveCarousel(-1)">‹</button>
          <button type="button" class="router-marketplace__nav" :disabled="loading || !listings.length" :aria-label="`Next ${props.kind} listing`" @click="moveCarousel(1)">›</button>
          <button v-if="!props.standalone" type="button" class="router-marketplace__close text-xs text-white/45 hover:text-white ml-2" @click="closeShop">Close</button>
        </div>
      </div>
      <div v-if="loading && !listings.length" class="relay-search" role="status" aria-live="polite">
        <div class="relay-search__signal" aria-hidden="true"><span></span><span></span><span></span><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5"><circle cx="10.5" cy="10.5" r="5.5"/><path d="m15 15 5 5"/></svg></div>
        <h3>Searching relays for products</h3>
        <p>Looking for {{ hardwareCopy.plural }} across your configured relays.</p>
      </div>
      <div v-else-if="error && !listings.length" class="text-sm text-white/50 py-5 text-center">{{ error }}</div>
      <div v-else ref="carousel" class="router-marketplace__results" tabindex="0" :aria-label="`${hardwareCopy.plural} listings carousel`">
        <article v-for="item in listings" :key="item.id" class="router-marketplace__card">
          <img v-if="item.image" :src="item.image" :alt="item.title" class="router-marketplace__image" loading="lazy" referrerpolicy="no-referrer" />
          <DeviceModel v-else-if="props.kind === 'lora' && item.relay === 'development mock'" :model="item.id === 'dev-t-deck' ? 't-deck' : item.id === 'dev-t-echo' ? 't-echo' : 'heltec-v3'" :label="item.title" :controls="false" />
          <div v-else class="router-marketplace__image router-marketplace__image--empty" aria-hidden="true">⌁</div>
          <div class="router-marketplace__details">
            <h3 class="text-sm font-medium text-white truncate">{{ item.title }}</h3>
            <p class="text-xs text-white/55 mt-1 line-clamp-1">{{ item.summary }}</p>
            <div class="flex flex-wrap gap-x-3 gap-y-1 mt-3 text-[11px] text-white/40">
              <span v-if="item.location">{{ item.location }}</span>
              <span>seller {{ item.pubkey.slice(0, 8) }}…</span>
            </div>
            <div class="router-marketplace__footer">
              <strong class="router-marketplace__price">{{ formatPrice(item) }}</strong>
              <div class="router-marketplace__actions">
                <button type="button" class="router-marketplace__action" :aria-label="`View ${item.title}`" @click="selected = item">View</button>
                <button type="button" class="router-marketplace__action router-marketplace__action--buy" :disabled="props.kind !== 'lora'" :title="props.kind === 'lora' ? 'View seller and purchase details' : 'Checkout is the next step'" @click="selected = item">Buy</button>
              </div>
            </div>
          </div>
        </article>
      </div>
      <div v-if="props.standalone" class="marketplace-mobile-controls md:hidden flex items-center justify-between gap-3 pt-2 shrink-0">
        <button type="button" class="router-marketplace__nav" :disabled="loading || !listings.length" :aria-label="`Previous ${props.kind} listing`" @click="moveCarousel(-1)">‹</button>
        <button type="button" class="router-marketplace__nav" :disabled="loading || !listings.length" :aria-label="`Next ${props.kind} listing`" @click="moveCarousel(1)">›</button>
      </div>
      </template>
    </div>
    <BaseModal :show="selected !== null" :title="selected?.title || 'Listing details'" content-class="[overflow-wrap:anywhere]" :trap-focus="true" @close="selected = null">
      <div v-if="selected" class="router-marketplace__listing">
        <p>{{ selected.content || selected.summary }}</p>
        <p>{{ formatPrice(selected) }}</p>
        <dl>
          <dt>Location</dt><dd>{{ selected.location || 'Not provided' }}</dd>
          <dt>Seller public key</dt><dd>{{ selected.pubkey }}</dd>
          <dt>Source relay</dt><dd>{{ selected.relay }}</dd>
          <dt>Event ID</dt><dd>{{ selected.id }}</dd>
        </dl>
        <p v-if="selected.signatureVerified">Signature verified for this public key, not the seller's identity, hardware claims or availability. Verify these with the seller. Archipelago does not process checkout here.</p>
        <p v-else>Development example only. This is not a real offer.</p>
        <p v-if="selected.signatureVerified && !selected.sourceUri">Source link unavailable. The signed listing cannot be linked exactly in a Nostr app.</p>
        <a v-if="selected.sourceUri" :href="selected.sourceUri" class="glass-button">Open listing in a Nostr app</a>
      </div>
    </BaseModal>
  </section>
</template>

<style scoped>
.relay-search { flex: 1; min-height: 240px; display: flex; flex-direction: column; align-items: center; justify-content: center; text-align: center; padding: 32px 16px; gap: 10px; }
.relay-search h3 { font-size: 16px; font-weight: 500; color: rgba(255,255,255,.9); }
.relay-search p { font-size: 13px; color: rgba(255,255,255,.5); max-width: 340px; }
.relay-search__signal { flex: 0 0 104px; aspect-ratio: 1; position: relative; width: 104px; height: 104px; display: grid; place-items: center; margin-bottom: 12px; }
.relay-search__signal svg { width: 28px; height: 28px; color: rgba(255,255,255,.8); }
.relay-search__signal span { position: absolute; inset: 8px; border: 1px solid rgba(255,255,255,.24); border-radius: 50%; animation: relay-search-pulse 3s ease-out infinite; }
.relay-search__signal span:nth-child(2) { animation-delay: -1s; }
.relay-search__signal span:nth-child(3) { animation-delay: -2s; }
@keyframes relay-search-pulse { from { transform: scale(.4); opacity: 0; } 25% { opacity: .8; } to { transform: scale(1.15); opacity: 0; } }
.router-marketplace__nav:disabled { opacity: .3; cursor: default; }
@media (prefers-reduced-motion: reduce) { .relay-search__signal span { animation: none; opacity: .5; } .relay-search__signal span:nth-child(2) { transform: scale(.7); } .relay-search__signal span:nth-child(3) { transform: scale(.4); } }

.router-marketplace { margin-top: 16px; }
.router-marketplace--expanded { grid-column: 1 / -1; width: 100%; min-width: 0; height: 100%; min-height: 0; margin-top: 0; }
.router-marketplace--expanded > .glass-card { height: 100%; min-height: 0; display: flex; flex-direction: column; padding: 14px; }
.router-marketplace--expanded .router-marketplace__results { flex: 1 1 0; min-height: 0; }
.router-marketplace__cta { display: inline-flex; align-items: center; gap: 10px; }
.router-marketplace__nav { display: grid; place-items: center; width: 44px; height: 44px; border: 1px solid rgba(255,255,255,.14); border-radius: 50%; color: rgba(255,255,255,.72); font-size: 18px; line-height: 1; }
.router-marketplace__nav:hover { background: rgba(255,255,255,.09); }
@media (max-width: 1023px) {
  .router-marketplace__cta { width: 100%; justify-content: center; }
  /* The dashboard's fixed mobile Back bar must not cover card actions. */
  .router-marketplace--expanded > .glass-card { padding-bottom: 64px; }
}
.router-marketplace__results { display: flex; align-items: stretch; gap: 16px; overflow-x: auto; overflow-y: hidden; overscroll-behavior-x: contain; scroll-snap-type: x mandatory; scrollbar-width: none; mask-image: linear-gradient(to right, #000 0%, #000 calc(100% - 52px), transparent 100%); }
.router-marketplace__results::-webkit-scrollbar { display: none; }
.router-marketplace__card { display: flex; flex: 0 0 88%; scroll-snap-align: start; flex-direction: column; gap: 12px; min-width: 0; min-height: 0; padding: 12px; border: 1px solid rgba(255,255,255,.09); border-radius: 11px; background: rgba(255,255,255,.035); }
.router-marketplace__details { display: flex; flex: 0 0 auto; min-width: 0; flex-direction: column; }
.router-marketplace__footer { margin-top: auto; padding-top: 8px; }
.router-marketplace__price { display: block; color: rgba(180,244,235,.9); font-size: 18px; }
.router-marketplace__actions { display: flex; gap: 8px; margin-top: 8px; }
.router-marketplace__listing { overflow-wrap: anywhere; white-space: pre-wrap; }
.router-marketplace__listing p, .router-marketplace__listing dl { margin-bottom: 1rem; }
.router-marketplace__listing dt { font-weight: 600; margin-top: .75rem; }
.router-marketplace__listing dd { margin: 0; }
.router-marketplace__close, .router-marketplace__action { min-height: 44px; min-width: 44px; }
.router-marketplace button:focus-visible, .router-marketplace a:focus-visible { outline: 2px solid #b4f4eb; outline-offset: 3px; }
.router-marketplace__action { flex: 1; padding: 8px 12px; border: 1px solid rgba(255,255,255,.14); border-radius: 8px; color: rgba(255,255,255,.55); font-size: 12px; }
.router-marketplace__action--buy { border-color: rgba(118,230,191,.35); color: rgba(180,244,235,.9); }
@media (min-width: 768px) {
  .router-marketplace__card { flex-basis: min(360px, 44%); }
}
.router-marketplace__image { width: 100%; height: 0; min-height: 0; flex: 1 1 0; object-fit: contain; border-radius: 8px; background: linear-gradient(135deg, rgba(112,214,205,.18), rgba(255,255,255,.04)); }
.router-marketplace__image--empty { display: grid; place-items: center; color: rgba(121,205,215,.6); font-size: 34px; }
</style>
