import { shallowRef } from 'vue'
import type { AppScreenshot } from '../../types/api'
import type { MarketplaceApp } from './types'
import { isStoreListedApp, normalizeStoreApps } from '../apps/serviceNames'

const R = 'source.archipelago-foundation.org/lfg2025'

// ---------- Dynamic catalog from registry ----------
export interface CatalogFeatured {
  id: string
  banner: string
  headline: string
  description: string
  tag: string
}

/** Registry-owned App Store ordering and promotions. Keeping this alongside
 * the app entries lets a catalog release change merchandising without an OS
 * or dashboard release. */
export interface CatalogPromotion {
  id: string
  banner: string
  eyebrow: string
  headline: string
  description: string
  tag: string
  /** Optional route within the installed app. Used by the Source promotion to
   * open the canonical Archipelago repository rather than a generic client. */
  path?: string
  launchLabel?: string
  installLabel?: string
  detailsLabel?: string
}

export interface CatalogStorefront {
  popular: string[]
  promotions: CatalogPromotion[]
}

export interface AppCatalog {
  version: number
  registry: string
  featured?: CatalogFeatured
  storefront?: CatalogStorefront
  apps: MarketplaceApp[]
}

/** Shape of the release-signed catalog (`releases/app-catalog.json`) served
 *  by the daemon at /api/app-catalog after release-root verification. `apps`
 *  is keyed by app id and each entry embeds the app's full manifest — the
 *  ports[] there (auth: gated/open/none) are what decides whether a port is
 *  fronted by the node's app gate (and therefore serves TLS on the same
 *  port) or published by the container as plain HTTP. */
export interface SignedAppCatalog {
  schema?: number
  updated?: string
  featured?: CatalogFeatured
  storefront?: CatalogStorefront
  apps: Record<string, SignedAppEntry>
}

export interface SignedAppEntry {
  version: string
  digest?: string
  image?: string
  manifest?: {
    app?: {
      id?: string
      name?: string
      version?: string
      description?: string
      category?: string
      container?: { image?: string; build?: { tag?: string } }
      dependencies?: (string | { app_id?: string; storage?: string; version?: string })[]
      credentials?: { prompt_before_launch?: boolean; items?: unknown[] }
      metadata?: { screenshots?: AppScreenshot[]; icon?: string; author?: string; repo?: string; launch?: { media_controls?: string; video_pip?: string; iframe_permissions?: unknown; requires_host_frame?: boolean; open_in_new_tab?: boolean } }
      ports?: { host?: number | string; container?: number | string; auth?: string }[]
    }
  }
}

/** Convert the signed catalog's keyed entries into store-listing apps.
 *  Pure — unit-tested against the live catalog's shape (Cuprate).
 *  Components and node internals never enter the listing: the signed catalog
 *  carries every manifest (including backends like mempool-api and the
 *  bundled UIs) because the node's update layer needs their pins, but the
 *  App Store publishes apps, not parts of apps. */
export function signedCatalogToApps(catalog: SignedAppCatalog): MarketplaceApp[] {
  const out: MarketplaceApp[] = []
  for (const [id, entry] of Object.entries(catalog.apps || {})) {
    if (!isStoreListedApp(id)) continue
    const app = entry.manifest?.app
    out.push({
      id,
      title: app?.name || id,
      version: entry.version || app?.version || '',
      description: app?.description || '',
      icon: app?.metadata?.icon || '/assets/icon/favico-black-v2.svg',
      author: app?.metadata?.author,
      screenshots: app?.metadata?.screenshots,
      dockerImage: entry.image || app?.container?.image || app?.container?.build?.tag || '',
      repoUrl: app?.metadata?.repo,
      category: app?.category,
      source: 'signed-catalog',
    })
  }
  return normalizeStoreApps(out)
}

/** The daemon-verified signed catalog, kept for synchronous port-auth lookups
 *  after fetchAppCatalog() has run. Test-hookable. */
const signedCatalogCache = shallowRef<SignedAppCatalog | null>(null)
const nodeCatalogCache = shallowRef<SignedAppCatalog | null>(null)
const nodeCatalogExpires = shallowRef(0)
let nodeCatalogExpiryTimer: ReturnType<typeof setTimeout> | null = null
let nodeCatalogRequest: Promise<SignedAppCatalog | null> | null = null
function scheduleNodeCatalogExpiry() {
  if (nodeCatalogExpiryTimer !== null) clearTimeout(nodeCatalogExpiryTimer)
  nodeCatalogExpiryTimer = null
  const remaining = nodeCatalogExpires.value - Date.now()
  if (remaining <= 0) { nodeCatalogExpires.value = 0; return }
  // Timers clamp at signed 32-bit milliseconds; a distant expiry must not
  // overflow into an immediate invalidation. Recheck wall time on wake.
  nodeCatalogExpiryTimer = setTimeout(scheduleNodeCatalogExpiry, Math.min(remaining, 2_147_483_647))
}
export function nodeAppIsAvailable(id: string): boolean {
  return nodeCatalogExpires.value > Date.now() && Boolean(nodeCatalogCache.value?.apps[id])
}
function verifiedLaunchEntry(id: string): SignedAppEntry | undefined {
  // Node-only app names never acquire authority from the public catalog.
  const entry = id.startsWith('node-demo-')
    ? (nodeAppIsAvailable(id) ? nodeCatalogCache.value?.apps[id] : undefined)
    : signedCatalogCache.value?.apps[id]
  return entry?.manifest?.app?.id === id ? entry : undefined
}
/** Resolve declared package dependencies against the complete verified catalog,
 * including components that are hidden from the Store listing. */
export function signedAppDependencies(id: string) {
  const manifest = verifiedLaunchEntry(id)?.manifest?.app
  if (!manifest) return undefined
  const result: { id: string; title: string; dockerImage: string }[] = []
  for (const dep of manifest.dependencies ?? []) {
    if (typeof dep !== 'object' || !dep?.app_id) continue
    const target = verifiedLaunchEntry(dep.app_id)
    const image = target?.image || target?.manifest?.app?.container?.image || ''
    result.push({
      id: dep.app_id,
      title: target?.manifest?.app?.name || dep.app_id,
      dockerImage: /@sha256:[a-f0-9]{64}$/i.test(image) ? image : '',
    })
  }
  return result
}
/** Presentation only. Secret access still requires backend consent and verified
 * installed-runtime admission; this never reads credential values from catalog. */
export function appCredentialPresentation(id: string): { promptBeforeLaunch: boolean } | undefined {
  const credentials = verifiedLaunchEntry(id)?.manifest?.app?.credentials
  if (!Array.isArray(credentials?.items) || credentials.items.length === 0) return undefined
  return { promptBeforeLaunch: credentials.prompt_before_launch === true }
}

/** Older package scanners expose the inspected image digest as manifest.version.
 * Accept that identity only when it matches the verified immutable image pin;
 * a tag, abbreviated digest or conflicting catalog field cannot substitute. */
function installedEntryMatches(entry: SignedAppEntry, installedVersion?: string): boolean {
  if (installedVersion === undefined || entry.version === installedVersion) return true
  const installedDigest = installedVersion.match(/^(?:sha256:)?([a-f0-9]{64})$/i)?.[1]?.toLowerCase()
  if (!installedDigest) return false
  const image = entry.image ?? entry.manifest?.app?.container?.image
  const pin = image?.match(/@sha256:([a-f0-9]{64})$/i)?.[1]?.toLowerCase()
  if (!pin || pin !== installedDigest) return false
  if (entry.digest !== undefined && entry.digest.toLowerCase() !== `sha256:${pin}`) return false
  const manifestImage = entry.manifest?.app?.container?.image
  return manifestImage === undefined || manifestImage.match(/@sha256:([a-f0-9]{64})$/i)?.[1]?.toLowerCase() === pin
}
function entryHasMediaBridge(entry: SignedAppEntry | undefined, installedVersion?: string): boolean {
  if (!entry || !installedEntryMatches(entry, installedVersion)) return false
  const launch = entry.manifest?.app?.metadata?.launch
  return launch?.media_controls === 'archipelago-v1' && launch.open_in_new_tab !== true
}
export function appHasMediaBridge(id: string, installedVersion?: string): boolean {
  return entryHasMediaBridge(verifiedLaunchEntry(id), installedVersion)
}
/** Retention only: ignore passive node expiry, never affirmative policy removal.
 * New admission must still use appHasMediaBridge and its expiry check. */
export function appMediaAdmissionIsRetained(id: string, installedVersion: string): boolean {
  const entry = (id.startsWith('node-demo-') ? nodeCatalogCache : signedCatalogCache).value?.apps[id]
  return entry?.manifest?.app?.id === id && entryHasMediaBridge(entry, installedVersion)
}
export function appRequiresHostFrame(id: string, installedVersion?: string): boolean {
  const entry = verifiedLaunchEntry(id)
  return Boolean(entry && installedEntryMatches(entry, installedVersion)
    && entry.manifest?.app?.metadata?.launch?.requires_host_frame === true
    && entry.manifest.app.metadata.launch.open_in_new_tab !== true)
}
/** Optional browser capabilities are granted only by verified installed policy.
 * Never interpolate arbitrary manifest text into an iframe allow attribute. */
export function appIframePermissions(id: string, installedVersion?: string): string {
  const entry = verifiedLaunchEntry(id)
  if (!installedVersion || !entry || !installedEntryMatches(entry, installedVersion)) return ''
  const launch = entry.manifest?.app?.metadata?.launch
  const permissions = launch?.iframe_permissions
  if (launch?.open_in_new_tab === true || !Array.isArray(permissions)) return ''
  const allowed = ['camera', 'microphone', 'display-capture', 'picture-in-picture', 'fullscreen']
  return allowed.filter(name => permissions.includes(name))
    .map(name => `${name} 'src'`).join('; ')
}

export function appHasVideoPip(id: string, installedVersion?: string): boolean {
  const entry = verifiedLaunchEntry(id)
  if (!installedVersion || !entry || !installedEntryMatches(entry, installedVersion)) return false
  const launch = entry.manifest?.app?.metadata?.launch
  return launch?.video_pip === 'archipelago-video-v1' && launch.requires_host_frame === true
    && launch.open_in_new_tab !== true
}

let launchPolicyRequest: Promise<boolean> | null = null
let policyGeneration = 0
// Both authenticated public-catalog readers share request-start ordering.
let publicPolicyRevision = 0
let policyAdmissionOpen = true
/** Logout closes admission until a fresh authenticated session is established. */
export function suspendAppLaunchPolicy(): void {
  policyAdmissionOpen = false
  clearAppLaunchPolicy()
}
export function resumeAppLaunchPolicy(): void {
  if (policyAdmissionOpen) return
  clearAppLaunchPolicy()
  policyAdmissionOpen = true
}
/** Logout owns invalidation, including requests still awaiting a response body. */
export function clearAppLaunchPolicy(): void {
  ++policyGeneration
  signedCatalogCache.value = null
  nodeCatalogCache.value = null
  nodeCatalogExpires.value = 0
  scheduleNodeCatalogExpiry()
  launchPolicyRequest = null
  nodeCatalogRequest = null
  cachedCatalog = null
  catalogFetchedAt = 0
  try { localStorage.removeItem('archy_catalog') } catch {}
}
export function appLaunchPolicyLoaded(): boolean { return signedCatalogCache.value !== null }
/** Read only the authenticated daemon-verified catalog; community fallback
 * metadata must never grant a native integration. */
export async function ensureAppLaunchPolicy(): Promise<boolean> {
  if (!policyAdmissionOpen) return false
  const generation = policyGeneration
  if (!launchPolicyRequest) launchPolicyRequest = (async () => {
    const revision = ++publicPolicyRevision
    try {
      const response = await fetch('/api/app-catalog', {credentials:'include',signal:AbortSignal.timeout(5000)})
      if (!response.ok) throw new Error('Unavailable launch policy')
      const value = await response.json() as SignedAppCatalog
      if (generation !== policyGeneration || revision !== publicPolicyRevision) return false
      if (!value.apps || typeof value.apps !== 'object' || Array.isArray(value.apps)) throw new Error('Invalid launch policy')
      signedCatalogCache.value = value
      return true
    } catch {
      if (generation === policyGeneration && revision === publicPolicyRevision) signedCatalogCache.value = null
      return false
    }
    finally { if (generation === policyGeneration) launchPolicyRequest = null }
  })()
  return await launchPolicyRequest
}

/** Resolve node-owned launch policy independently of the public storefront.
 * Home/companion launches must not depend on visiting Discover first. */
async function fetchNodeCatalog(): Promise<SignedAppCatalog | null> {
  if (!policyAdmissionOpen) return null
  if (nodeCatalogRequest) return nodeCatalogRequest
  const generation = policyGeneration
  nodeCatalogRequest = (async () => {
    try {
      const response = await fetch('/api/node-app-catalog', { credentials: 'include', signal: AbortSignal.timeout(5000) })
      const node = response.ok ? await response.json() : null
      if (generation !== policyGeneration) return null
      if (node?.scope !== 'single-node-demo' || !node.apps || Array.isArray(node.apps)
        || !Object.keys(node.apps).every(id => id.startsWith('node-demo-'))
        || !(Date.parse(node.expires_at) > Date.now())) throw new Error('Unavailable node catalog')
      nodeCatalogCache.value = node as SignedAppCatalog
      nodeCatalogExpires.value = Date.parse(node.expires_at)
      scheduleNodeCatalogExpiry()
      return nodeCatalogCache.value
    } catch {
      if (generation !== policyGeneration) return null
      nodeCatalogCache.value = null
      nodeCatalogExpires.value = 0
      scheduleNodeCatalogExpiry()
      return null
    } finally { if (generation === policyGeneration) nodeCatalogRequest = null }
  })()
  return nodeCatalogRequest
}

export async function ensureNodeAppAvailable(id: string): Promise<boolean> {
  const generation = policyGeneration
  if (!nodeAppIsAvailable(id)) await fetchNodeCatalog()
  return generation === policyGeneration && nodeAppIsAvailable(id)
}


/** Launch aliases → the catalog app id that OWNS the UI port.
 *
 *  The launcher knows apps by several historical names (`mempool-web`, `lnd`,
 *  `electrs`…); the signed catalog knows them by manifest id. Without this
 *  map the port-auth lookup below misses, `portIsGateFronted` answers false,
 *  and an HTTPS dashboard hands the app session an http:// frame URL — which
 *  the browser then blocks outright as mixed content. That is exactly how
 *  Mempool and IndeeHub “did not connect” over HTTPS while working fine over
 *  HTTP (2026-09-01). */
const CATALOG_APP_ID_ALIASES: Record<string, string> = {
  'mempool-web': 'archy-mempool-web',
  'mempool-electrs': 'electrs-ui',
  'electrs': 'electrs-ui',
  'archy-electrs-ui': 'electrs-ui',
  'lnd': 'lnd-ui',
  'archy-lnd-ui': 'lnd-ui',
  'bitcoin-knots': 'bitcoin-ui',
  'bitcoin-core': 'bitcoin-ui',
  'cuprate': 'cuprate-ui',
  'archy-cuprate-ui': 'cuprate-ui',
  'fedimintd': 'fedimint',
  'immich_server': 'immich',
}

/** Port auth for an app's host port, from the signed catalog's embedded
 *  manifest. `gated`/`open` = the node's app gate owns the port and serves
 *  TLS on it; `none`/`local` = container-published plain HTTP; null = app
 *  unknown to the signed catalog (legacy curated installs).
 *
 *  `reportedAuth` is the auth the daemon reports from the app's installed
 *  manifest (`lan-port-auth`). It only fills the gap for an app the catalog
 *  does not answer for, such as a sideloaded one; the catalog stays
 *  authoritative wherever it has an answer.
 *
 *  Resolution order: the app's own manifest, then its alias (the manifest
 *  that actually owns the UI port), then — only for ports no known id
 *  declares — a port-wide scan of the catalog. The scan must be UNANIMOUS:
 *  a host port that any app publishes as plain HTTP (`none`) must never be
 *  answered `gated`, or an https frame URL would point at a port that never
 *  serves TLS. */
export function portAuth(appId: string, hostPort: number | string, reportedAuth?: string | null): string | null {
  return catalogPortAuth(appId, hostPort) ?? reportedAuth ?? null
}

function catalogPortAuth(appId: string, hostPort: number | string): string | null {
  const apps = { ...signedCatalogCache.value?.apps, ...nodeCatalogCache.value?.apps }
  if (!apps) return null
  const alias: string | undefined = CATALOG_APP_ID_ALIASES[appId]
  const ids: string[] = alias === undefined || alias === appId ? [appId] : [appId, alias]
  for (const id of ids) {
    const ports = apps[id]?.manifest?.app?.ports
    if (!Array.isArray(ports)) continue
    const hit = ports.find(p => String(p.host) === String(hostPort))
    if (hit?.auth) return hit.auth
  }
  let found: string | null = null
  for (const entry of Object.values(apps)) {
    const ports = entry?.manifest?.app?.ports
    if (!Array.isArray(ports)) continue
    const hit = ports.find(p => String(p.host) === String(hostPort))
    if (!hit?.auth) continue
    if (found === null) found = hit.auth
    else if (found !== hit.auth) return null
  }
  return found
}

/** Whether an app's host port is fronted by the node's app gate (and so
 *  serves TLS alongside HTTP on the same port). Unknown apps are NOT —
 *  assuming TLS for a container-published port breaks it outright. */
export function portIsGateFronted(appId: string, hostPort: number | string, reportedAuth?: string | null): boolean {
  const auth = portAuth(appId, hostPort, reportedAuth)
  return auth === 'gated' || auth === 'open'
}

/** The auth the daemon reports for an installed app's launch port, when
 *  `port` is that port. */
export function reportedPortAuth(
  address: { 'lan-address': string | null, 'lan-port-auth'?: string | null } | undefined,
  port: number | string,
): string | null {
  const auth = address?.['lan-port-auth']
  if (!auth || !address['lan-address']) return null
  try {
    return new URL(address['lan-address']).port === String(port) ? auth : null
  } catch {
    return null
  }
}

export function __setSignedCatalogForTests(catalog: SignedAppCatalog | null) {
  signedCatalogCache.value = catalog
}

let cachedCatalog: AppCatalog | null = null
let catalogFetchedAt = 0
const CATALOG_TTL = 60 * 60 * 1000 // 1 hour cache

/** Bundled presentation copy may decorate authenticated app IDs. It cannot
 * add apps, image references, launch destinations, or other install authority. */
const CATALOG_URLS = [
  '/catalog.json',
]

/** Node demos are requested separately and never persisted in browser fallback
 * storage or the global release catalog. A copied catalog is rejected by the
 * daemon unless its release signature and exact node audience match. */
export async function fetchAppCatalog(): Promise<AppCatalog | null> {
  if (!policyAdmissionOpen) return null
  const generation = policyGeneration
  const [base, node] = await Promise.all([fetchBaseAppCatalog(), fetchNodeCatalog()])
  if (generation !== policyGeneration) return null
  if (!base || !node) return base
  const known = new Set(base.apps.map(app => app.id))
  const additions = signedCatalogToApps(node).filter(app => !known.has(app.id))
  const demoIds = new Set(additions.map(app => app.id))
  const promotions = (Array.isArray(node.storefront?.promotions) ? node.storefront.promotions : [])
    .filter((promotion: CatalogPromotion | null) => promotion && demoIds.has(promotion.id))
  return { ...base, apps: [...base.apps, ...additions], storefront: {
    popular: base.storefront?.popular ?? [],
    promotions: [...(base.storefront?.promotions ?? []), ...promotions],
  } }
}

/** A failed catalog request must remain an error, not a cached empty store. */
export async function fetchStoreApps(): Promise<MarketplaceApp[]> {
  const catalog = await fetchAppCatalog()
  if (!catalog) throw new Error('The App Store is temporarily unavailable. Please retry.')
  return catalog.apps
}

/** Fetch the daemon-verified catalog. Cache authenticated results in memory;
 * missing verification never falls back to unsigned or persisted install data. */
async function fetchBaseAppCatalog(): Promise<AppCatalog | null> {
  const generation = policyGeneration
  // Return cache if fresh
  if (cachedCatalog && Date.now() - catalogFetchedAt < CATALOG_TTL) return { ...cachedCatalog, apps: normalizeStoreApps(cachedCatalog.apps) }

  // The daemon-verified signed catalog first (release-root signature checked
  // server-side): it is what makes a newly published app appear without a
  // dashboard release. The community catalog supplies the featured banner
  // and curated copy for shared ids; signed-only ids join the listing as-is.
  let signedApps: MarketplaceApp[] = []
  let signedFeatured: CatalogFeatured | undefined
  let signedStorefront: CatalogStorefront | undefined
  let signedOk = false
  const revision = ++publicPolicyRevision
  try {
    const res = await fetch('/api/app-catalog', { credentials: 'include', signal: AbortSignal.timeout(20000) })
    if (!res.ok) throw new Error('Unavailable launch policy')
    const data = await res.json() as SignedAppCatalog
    if (generation !== policyGeneration) return null
    if (!data?.apps || typeof data.apps !== 'object' || Array.isArray(data.apps)) throw new Error('Invalid launch policy')
    if (revision === publicPolicyRevision) signedCatalogCache.value = data
    signedApps = signedCatalogToApps(data)
    signedFeatured = data.featured
    signedStorefront = data.storefront
    signedOk = signedApps.length > 0
  } catch {
    if (generation === policyGeneration && revision === publicPolicyRevision) signedCatalogCache.value = null
    // No unsigned community or persisted fallback may offer installable apps.
  }

  let community: AppCatalog | null = null
  if (generation !== policyGeneration || !signedOk) return null
  for (const url of CATALOG_URLS) {
    try {
      const res = await fetch(url, { credentials: 'include', signal: AbortSignal.timeout(20000) })
      if (!res.ok) continue
      const data = await res.json() as AppCatalog
      if (generation !== policyGeneration) return null
      if (!data.apps?.length) continue
      const registry = data.registry || R
      for (const app of data.apps) {
        if (app.dockerImage && !app.dockerImage.includes('/')) {
          app.dockerImage = `${registry}/${app.dockerImage}`
        }
      }
      community = data
      break
    } catch { /* try the next source */ }
  }

  if (generation !== policyGeneration) return null
  if (signedOk || community) {
    // Only presentation copy may decorate IDs already in the signed catalog.
    const byId = new Map<string, MarketplaceApp>()
    for (const app of signedApps) byId.set(app.id, app)
    for (const app of normalizeStoreApps(community?.apps ?? [])) {
      const existing = byId.get(app.id)
      if (existing) byId.set(app.id, { ...existing, title: app.title, description: app.description, icon: app.icon })
    }
    const merged: AppCatalog = {
      version: community?.version ?? 1,
      registry: community?.registry ?? R,
      featured: signedFeatured,
      storefront: signedStorefront,
      apps: normalizeStoreApps([...byId.values()]),
    }
    cachedCatalog = merged
    catalogFetchedAt = Date.now()
    return merged
  }

  return null
}

// ---------- Hardcoded fallback (used when catalog.json is unavailable) ----------
export function getCuratedAppList(): MarketplaceApp[] {
  return [
    { id: 'bitcoin-knots', title: 'Bitcoin Knots', version: '28.1.0', description: 'Run a full Bitcoin node. Validate and relay blocks and transactions on the Bitcoin network.', icon: '/assets/img/app-icons/bitcoin-knots.webp', author: 'Bitcoin Knots', dockerImage: `${R}/bitcoin-knots:latest`, repoUrl: 'https://github.com/bitcoinknots/bitcoin' },
    { id: 'bitcoin-core', title: 'Bitcoin Core', version: '28.4', description: 'Reference implementation of the Bitcoin protocol. Run a full node validating and relaying blocks on the Bitcoin network.', icon: '/assets/img/app-icons/bitcoin-core.svg', author: 'Bitcoin Core contributors', dockerImage: 'docker.io/bitcoin/bitcoin:28.4', repoUrl: 'https://github.com/bitcoin/bitcoin' },
    { id: 'btcpay-server', title: 'BTCPay Server', version: '2.4.2', description: 'Self-hosted Bitcoin payment processor. Accept Bitcoin payments without intermediaries or fees.', icon: '/assets/img/app-icons/btcpay-server.png', author: 'BTCPay Server Foundation', dockerImage: 'docker.io/btcpayserver/btcpayserver:2.4.2', repoUrl: 'https://github.com/btcpayserver/btcpayserver' },
    { id: 'lnd', title: 'LND', version: '0.18.4', description: 'Lightning Network Daemon. Fast and cheap Bitcoin payments through the Lightning Network.', icon: '/assets/img/app-icons/lnd.png', author: 'Lightning Labs', dockerImage: `${R}/lnd:v0.18.4-beta`, repoUrl: 'https://github.com/lightningnetwork/lnd' },
    { id: 'mempool', title: 'Mempool Explorer', version: '3.0.0', description: 'Self-hosted Bitcoin blockchain and mempool visualizer. Monitor transactions without revealing your addresses to third parties.', icon: '/assets/img/app-icons/mempool.webp', author: 'Mempool', dockerImage: `${R}/mempool-frontend:v3.0.0`, repoUrl: 'https://github.com/mempool/mempool' },
    { id: 'homeassistant', title: 'Home Assistant', version: '2024.1', description: 'Open-source home automation. Control smart home devices privately, on your own hardware.', icon: '/assets/img/app-icons/homeassistant.png', author: 'Home Assistant', dockerImage: `${R}/home-assistant:2024.1`, repoUrl: 'https://github.com/home-assistant/core' },
    { id: 'grafana', title: 'Grafana', version: '10.2.0', description: 'Analytics and monitoring platform. Dashboards for your node metrics and system health.', icon: '/assets/img/app-icons/grafana.png', author: 'Grafana Labs', dockerImage: `${R}/grafana:10.2.0`, repoUrl: 'https://github.com/grafana/grafana' },
    { id: 'searxng', title: 'SearXNG', version: '2024.1.0', description: 'Privacy-respecting metasearch engine. Search the internet without being tracked or profiled.', icon: '/assets/img/app-icons/searxng.png', author: 'SearXNG', dockerImage: `${R}/searxng:latest`, repoUrl: 'https://github.com/searxng/searxng' },
    { id: 'ollama', title: 'Ollama', version: '0.5.4', description: 'Run AI models locally. Llama, Mistral, and more — on your hardware, completely private.', icon: '/assets/img/app-icons/ollama.png', author: 'Ollama', dockerImage: `${R}/ollama:latest`, repoUrl: 'https://github.com/ollama/ollama' },
    { id: 'nextcloud', title: 'Nextcloud', version: '29', description: 'Your own private cloud. File sync, calendars, contacts — all on your hardware.', icon: '/assets/img/app-icons/nextcloud.webp', author: 'Nextcloud', dockerImage: `${R}/nextcloud:29`, repoUrl: 'https://github.com/nextcloud/server' },
    { id: 'vaultwarden', title: 'Vaultwarden', version: '1.30.0', description: 'Self-hosted password vault. Bitwarden-compatible with zero-knowledge encryption.', icon: '/assets/img/app-icons/vaultwarden.webp', author: 'Vaultwarden', dockerImage: `${R}/vaultwarden:1.30.0-alpine`, repoUrl: 'https://github.com/dani-garcia/vaultwarden' },
    { id: 'jellyfin', title: 'Jellyfin', version: '10.8.13', description: 'Free media server. Stream your movies, music, and photos to any device.', icon: '/assets/img/app-icons/jellyfin.webp', author: 'Jellyfin', dockerImage: `${R}/jellyfin:10.8.13`, repoUrl: 'https://github.com/jellyfin/jellyfin' },
    { id: 'photoprism', title: 'PhotoPrism', version: '240915', description: 'AI-powered photo management. Organize photos with facial recognition, privately.', icon: '/assets/img/app-icons/photoprism.svg', author: 'PhotoPrism', dockerImage: `${R}/photoprism:240915`, repoUrl: 'https://github.com/photoprism/photoprism' },
    { id: 'immich', title: 'Immich', version: '1.90.0', description: 'High-performance photo and video backup. Mobile-first with ML features.', icon: '/assets/img/app-icons/immich.png', author: 'Immich', dockerImage: `${R}/immich-server:release`, repoUrl: 'https://github.com/immich-app/immich' },
    { id: 'filebrowser', title: 'File Browser', version: '2.27.0', description: 'Web-based file manager. Browse, upload, and manage files on your server.', icon: '/assets/img/app-icons/file-browser.webp', author: 'File Browser', dockerImage: `${R}/filebrowser:v2.27.0`, repoUrl: 'https://github.com/filebrowser/filebrowser' },
    { id: 'nginx-proxy-manager', title: 'Nginx Proxy Manager', version: '2.12.1', description: 'Reverse proxy with SSL. Beautiful web interface for managing proxies.', icon: '/assets/img/app-icons/nginx.svg', author: 'Nginx Proxy Manager', dockerImage: `${R}/nginx-proxy-manager:latest`, repoUrl: 'https://github.com/NginxProxyManager/nginx-proxy-manager' },
    { id: 'portainer', title: 'Portainer', version: '2.19.4', description: 'Container management UI. Manage your containerized services through the web.', icon: '/assets/img/app-icons/portainer.webp', author: 'Portainer', dockerImage: `${R}/portainer:latest`, repoUrl: 'https://github.com/portainer/portainer' },
    { id: 'uptime-kuma', title: 'Uptime Kuma', version: '2.5.12', description: 'Self-hosted uptime monitoring. Track HTTP, TCP, DNS, and more.', icon: '/assets/img/app-icons/uptime-kuma.webp', author: 'Uptime Kuma', dockerImage: 'docker.io/louislam/uptime-kuma@sha256:8e4b6bef96417ec98a35dc103c99cc64fc229a01e584e56d95d9004d2003c02a', repoUrl: 'https://github.com/louislam/uptime-kuma' },
    { id: 'tailscale', title: 'Tailscale', version: '1.78.0', description: 'Zero-config VPN. Secure remote access with WireGuard mesh networking.', icon: '/assets/img/app-icons/tailscale.webp', author: 'Tailscale', dockerImage: `${R}/tailscale:stable`, repoUrl: 'https://github.com/tailscale/tailscale' },
    { id: 'netbird', title: 'NetBird', version: '0.71.2', description: 'Self-hosted WireGuard mesh VPN control plane with dashboard, embedded identity provider, management API, signal, relay, and STUN.', icon: '/assets/img/app-icons/netbird.svg', author: 'NetBird', dockerImage: 'docker.io/netbirdio/dashboard:v2.38.0', repoUrl: 'https://github.com/netbirdio/netbird' },
    { id: 'electrumx', title: 'ElectrumX', version: '1.18.0', description: 'Electrum protocol server. Index the blockchain for fast wallet lookups, privately.', icon: '/assets/img/app-icons/electrumx.png', author: 'Luke Childs', dockerImage: `${R}/electrumx:v1.18.0`, repoUrl: 'https://github.com/spesmilo/electrumx' },
    { id: 'fedimint', title: 'Fedimint Guardian', version: '0.10.0', description: 'Federated Bitcoin mint. Private, scalable Bitcoin through federated guardians.', icon: '/assets/img/app-icons/fedimint.png', author: 'Fedimint', dockerImage: `${R}/fedimintd:v0.10.0`, repoUrl: 'https://github.com/fedimint/fedimint' },
    { id: 'fedimint-clientd', title: 'Fedimint Client', version: '0.8.0', description: 'Fedimint ecash client daemon (fmcd). Lets the node hold Fedimint ecash and join federations; the wallet talks to it over a local REST API.', icon: '/assets/img/app-icons/fedimint.png', author: 'Fedimint', dockerImage: `${R}/fmcd:0.8.1`, repoUrl: 'https://github.com/minmoto/fmcd' },
    { id: 'indeedhub', title: 'Indeehub', version: '1.0.0', description: 'Bitcoin documentary streaming with Nostr identity. Stream sovereignty content.', icon: '/assets/img/app-icons/indeedhub.png', author: 'Indeehub Team', dockerImage: `${R}/indeedhub:1.0.0`, repoUrl: 'https://github.com/indeedhub/indeedhub' },
    { id: 'nostrudel', title: 'noStrudel', version: '0.40.0', category: 'nostr', description: 'Feature-rich Nostr web client. Browse feeds, post notes, manage relays with NIP-07.', icon: '/assets/img/app-icons/nostrudel.svg', author: 'hzrd149', dockerImage: '', repoUrl: 'https://github.com/hzrd149/nostrudel', webUrl: 'https://nostrudel.ninja' },
    { id: 'botfights', title: 'BotFights', version: '1.0.0', category: 'community', description: 'Bot arena + 2-player arcade fighter with controller support. AI bots battle in trivia, humans duke it out with controllers.', icon: '/assets/img/app-icons/botfights.svg', author: 'BotFights', dockerImage: `${R}/botfights:1.1.0`, repoUrl: 'https://botfights.net' },
    { id: 'gitea', title: 'Gitea', version: '1.23', category: 'development', description: 'Self-hosted Git service with container registry, CI/CD, issue tracking, and package hosting.', icon: '/assets/img/app-icons/gitea.svg', author: 'Gitea', dockerImage: 'docker.io/gitea/gitea:1.23', repoUrl: 'https://gitea.com' },
    { id: 'archipelago-source', title: 'GitWorkshop', version: '0.4.0', category: 'development', description: "Get Archipelago's source, clone it with ngit, and contribute issues, patches, and reviews over Nostr using the upstream GitWorkshop client.", icon: '/assets/img/app-icons/gitworkshop-dc36db6.svg', author: 'GitWorkshop contributors', maintainerNpub: 'npub1w3sqdkrhn0gyuvsex32effzgnfpyde6qrrc4u467flg5e9txh4wsfn5vjg', dockerImage: 'localhost/archipelago-source:local', repoUrl: 'https://github.com/DanConwayDev/gitworkshop' },
  ]
}

// Only PRIMARY containers trigger "installed" status.
// Supporting containers (DBs, caches, workers) do NOT — having only a DB
// without the main app should not mark the app as installed in the UI.
export const INSTALLED_ALIASES: Record<string, string[]> = {
  'cuprate-ui': ['cuprate-ui', 'cuprate'],
  mempool: ['mempool', 'mempool-web', 'archy-mempool-web'],
  bitcoin: ['bitcoin-knots'],
  btcpay: ['btcpay-server'],
  'btcpay-server': ['btcpay-server', 'btcpay', 'btcpayserver'],
  immich: ['immich-server', 'immich-app', 'immich_server'],
  nextcloud: ['nextcloud-aio', 'nextcloud-server'],
  fedimint: ['fedimint-gateway'],
  'fedimint-clientd': ['fedimint-clientd'],
  electrumx: ['electrumx'],
  grafana: ['grafana'],
  jellyfin: ['jellyfin'],
  vaultwarden: ['vaultwarden'],
  searxng: ['searxng'],
  homeassistant: ['homeassistant'],
  photoprism: ['photoprism'],
  lnd: ['lnd'],
  filebrowser: ['filebrowser'],
  tailscale: ['tailscale'],
  netbird: ['netbird'],
  ollama: ['ollama'],
  indeedhub: ['indeedhub'],
  botfights: ['botfights'],
}

// Featured apps shown at the top of the App Store.
// The first entry with a `banner` is displayed as a full-width hero banner.
// To change the featured app, move the desired entry to position 0 and set its `banner`.
export const FEATURED_DEFINITIONS: {
  id: string
  desc: string
  tag: string
  banner?: string   // path to banner image (shown as full-width hero)
}[] = [
  {
    id: 'indeedhub',
    desc: 'Bitcoin documentaries with Nostr identity. God Bless Bitcoin, The Bitcoin Psyop, and more — streaming from your own node. No accounts, no subscriptions. Sign in with Nostr.',
    tag: 'NOSTR IDENTITY // YOUR NODE',
    banner: '/assets/img/featured/indeedhub-banner.jpg',
  },
  {
    id: 'bitcoin-knots',
    desc: 'The foundation of sovereignty. Run a full Bitcoin node to validate every transaction yourself. No trusted third parties. No asking permission. Your node enforces the consensus rules that protect your wealth. Don\'t trust — verify.',
    tag: 'FULL VALIDATION // ZERO TRUST',
  },
  {
    id: 'bitcoin-core',
    desc: 'The reference Bitcoin implementation. Same full-node guarantees as Knots, tracking upstream releases from the Bitcoin Core maintainers. Pick this if you\'d rather run mainline Bitcoin Core than Knots — both validate every block themselves.',
    tag: 'REFERENCE CLIENT // ZERO TRUST',
  },
  {
    id: 'lnd',
    desc: 'Lightning-fast payments over the Lightning Network. Open channels, route transactions, and earn routing fees — all from your sovereign node. Instant settlement. Near-zero fees. The future of money, running on your hardware.',
    tag: 'INSTANT SETTLEMENT // YOUR CHANNELS',
  },
  {
    id: 'btcpay-server',
    desc: 'Accept Bitcoin payments without intermediaries. No fees to payment processors. No KYC. No permission needed. Your commerce, your terms. Self-hosted payment infrastructure that makes you truly independent.',
    tag: 'NO INTERMEDIARIES // NO KYC',
  },
  {
    id: 'vaultwarden',
    desc: 'Your passwords belong to you. Self-hosted password vault with full Bitwarden compatibility. Zero-knowledge encryption means even you can\'t see your passwords without your master key. No cloud required — your secrets, your server.',
    tag: 'ZERO KNOWLEDGE // SELF-HOSTED',
  },
]

export function categorizeCommunityApp(app: MarketplaceApp): string {
  if (app.category) return app.category
  const id = app.id.toLowerCase()
  const title = app.title?.toLowerCase() || ''
  const description = (typeof app.description === 'string' ? app.description : app.description?.short ?? '').toLowerCase()
  const combined = `${id} ${title} ${description}`

  if (id.includes('bitcoin') || id.includes('btc') || id.includes('lightning') || id.includes('lnd') || id.includes('electr') || id.includes('fedimint') || id.includes('cashu') || combined.includes('wallet')) return 'money'
  if (id.includes('btcpay') || id.includes('commerce') || id.includes('shop') || id.includes('pos') || combined.includes('merchant')) return 'commerce'
  if (id.includes('cloud') || id.includes('nextcloud') || id.includes('storage') || id.includes('file') || id.includes('photo') || id.includes('immich') || id.includes('jellyfin') || id.includes('media') || id.includes('vault') || combined.includes('password manager')) return 'data'
  if (id.includes('home-assistant') || id.includes('homeassistant') || combined.includes('home automation')) return 'home'
  if (id.includes('nostr') || combined.includes('nostr relay')) return 'nostr'
  if (id.includes('vpn') || id.includes('wireguard') || id.includes('tailscale') || id.includes('netbird') || id.includes('proxy') || id.includes('dns') || id.includes('tor') || combined.includes('network')) return 'networking'
  if (id.includes('matrix') || id.includes('mastodon') || id.includes('chat') || id.includes('social') || combined.includes('messaging')) return 'community'
  return 'other'
}
