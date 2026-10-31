<template>
  <section aria-label="Connected libraries" class="space-y-4">
    <div class="glass-card p-4 flex flex-wrap items-center justify-between gap-3">
      <div class="min-w-0">
        <h2 class="text-lg font-semibold text-white">Your libraries</h2>
        <p class="text-sm text-white/55">Browse your Nextcloud and Immich accounts. Each library works independently of File Browser.</p>
      </div>
      <button class="glass-button px-4 py-2 rounded-lg text-sm shrink-0" @click="openSetup">Connect a library</button>
    </div>
    <p v-if="inventoryError" role="alert" class="text-sm text-red-400">{{ inventoryError }} <button class="underline" @click="loadSources()">Try again</button></p>
    <p v-if="inventoryLoading" class="text-sm text-white/50">Loading your connections…</p>
    <div v-else-if="!sources.length && !inventoryError" class="glass-card p-6 text-center text-white/60">
      Connect an account from this node’s installed Nextcloud or Immich app. Files stay in that account and are not published or shared.
    </div>
    <template v-if="sources.length">
      <div class="flex flex-wrap items-end gap-3">
        <label class="min-w-0 flex-1 text-xs text-white/60">Library
          <select v-model="selected" aria-label="Library" class="mt-1 w-full min-w-0 rounded-lg bg-black text-white border border-white/15 p-2" @change="selectSource">
            <option v-for="source in sources" :key="source.connection_id" :value="source.connection_id">{{ label(source) }}</option>
          </select>
        </label>
        <button class="glass-button px-3 py-2 rounded-lg text-sm" :disabled="loading" @click="refreshSource">Refresh</button>
        <button class="glass-button px-3 py-2 rounded-lg text-sm" @click="disconnectOpen = true">Disconnect</button>
      </div>
      <label v-if="current?.identity?.kind === 'immich' && albums !== null" class="block text-xs text-white/60">Album
        <select v-model="selectedAlbum" aria-label="Immich album" class="mt-1 w-full min-w-0 rounded-lg bg-black text-white border border-white/15 p-2" @change="refreshSource">
          <option value="">All photos and videos</option>
          <option v-for="album in albums" :key="album.id" :value="album.id">{{ album.name || 'Untitled album' }}</option>
        </select>
      </label>
      <p v-if="current?.error" role="alert" class="text-sm text-red-400">{{ current.error }}</p>
      <nav v-if="current?.identity?.kind === 'nextcloud'" aria-label="Library folders" class="flex flex-wrap items-center gap-2 text-sm text-white/65">
        <button class="hover:text-white underline" @click="navigate([])">All files</button>
        <template v-for="(part, index) in folder" :key="index"><span aria-hidden="true">/</span><button class="break-all hover:text-white underline" @click="navigate(folder.slice(0, index + 1))">{{ part }}</button></template>
      </nav>
      <p class="text-xs text-white/40">Read only here. Manage files and sharing in the original app. Search and categories filter files loaded on this page; folders stay available for navigation.</p>
      <p v-if="listingError" role="alert" class="text-sm text-red-400">{{ listingError }} Other libraries remain available. <button class="underline" @click="refreshSource">Refresh from first page</button></p>
      <p v-if="loading" class="glass-card p-6 text-center text-white/50">Loading this library…</p>
      <p v-else-if="!filtered.length && !listingError" class="glass-card p-6 text-center text-white/50">{{ search || (category && category !== 'all') ? 'No loaded files match your filters.' : 'No files in this view.' }}</p>
      <ul v-else-if="!loading" class="space-y-2">
        <li v-for="item in filtered" :key="item.upstream_id" class="glass-card p-3 flex items-center gap-3 min-w-0">
          <svg class="w-8 h-8 shrink-0 text-white/55" viewBox="0 0 24 24" fill="none" stroke="currentColor" aria-hidden="true"><path v-if="item.directory" d="M3 7h7l2 2h9v11H3zM3 7V4h7l2 3"/><path v-else d="M6 3h8l4 4v14H6zM14 3v5h4"/></svg>
          <button v-if="item.directory" class="min-w-0 flex-1 text-left text-white break-words" @click="navigate(item.locator ?? [])">{{ item.name }}</button>
          <div v-else class="min-w-0 flex-1"><p class="text-white break-words text-sm">{{ item.name }}</p><p class="text-xs text-white/40">{{ size(item.size) }}</p></div>
          <div v-if="!item.directory" class="flex shrink-0 gap-2">
            <button v-if="item.preview" class="glass-button px-2 py-2 rounded text-xs" :disabled="opening" :aria-label="`Preview ${item.name}`" @click="preview(item)">Preview</button>
            <button v-if="item.download" class="glass-button px-2 py-2 rounded text-xs" :disabled="opening" :aria-label="`Download ${item.name}`" @click="download(item)">Download</button>
          </div>
        </li>
      </ul>
      <div v-if="current?.identity?.kind === 'immich' || page > 1 || nextPage !== null" aria-label="Library pages" class="flex items-center justify-center gap-4 text-sm text-white/60">
        <button class="glass-button px-3 py-2 rounded-lg" :disabled="page <= 1 || loading || !!listingError" @click="changePage(page - 1)">Previous</button>
        <span>Page {{ page }}</span>
        <button class="glass-button px-3 py-2 rounded-lg" :disabled="nextPage === null || loading || !!listingError" @click="changePage(nextPage ?? page)">Next</button>
      </div>
    </template>
    <BaseModal :show="setupOpen" title="Connect a library" max-width="max-w-lg" @close="closeSetup">
      <form autocomplete="off" class="space-y-4" @submit.prevent="connect">
        <p class="text-sm text-white/60">Use your own account in an app installed on this node. Your credentials stay private on this node. No files are copied or made public.</p>
        <label class="block text-sm text-white/70">App<select v-model="kind" aria-label="App" class="mt-1 w-full bg-black border border-white/15 rounded-lg p-2"><option value="nextcloud">Nextcloud</option><option value="immich">Immich</option></select></label>
        <template v-if="kind === 'nextcloud'">
          <label class="block text-sm text-white/70">Login<input v-model="login" aria-label="Nextcloud login" autocomplete="off" required maxlength="1024" class="mt-1 w-full bg-black/30 border border-white/15 rounded-lg p-2" /></label>
          <label class="block text-sm text-white/70">App password<input v-model="password" aria-label="Nextcloud app password" type="password" autocomplete="new-password" required maxlength="4096" class="mt-1 w-full bg-black/30 border border-white/15 rounded-lg p-2" /></label>
          <p class="text-xs text-white/50">Create an app password in Nextcloud’s personal security settings.</p>
        </template>
        <template v-else>
          <label class="block text-sm text-white/70">API key<input v-model="key" aria-label="Immich API key" type="password" autocomplete="new-password" required maxlength="4096" class="mt-1 w-full bg-black/30 border border-white/15 rounded-lg p-2" /></label>
          <p class="text-xs text-white/50">Use an Immich key that can read your account, API key permissions and assets. Viewing and downloading require their corresponding asset permissions.</p>
        </template>
        <p v-if="setupError" role="alert" class="text-sm text-red-400">{{ setupError }}</p>
        <div class="flex gap-3"><button type="button" class="glass-button flex-1 px-4 py-2 rounded-lg" @click="closeSetup">Cancel</button><button type="submit" class="glass-button flex-1 px-4 py-2 rounded-lg" :disabled="connecting">{{ connecting ? 'Verifying account…' : 'Connect' }}</button></div>
      </form>
    </BaseModal>
    <BaseModal :show="disconnectOpen" title="Disconnect this library?" max-width="max-w-md" @close="disconnectOpen = false">
      <p class="text-sm text-white/65">Remove this node’s saved connection. Files, the app and your upstream account stay intact.</p>
      <p v-if="disconnectError" role="alert" class="my-3 text-sm text-red-400">{{ disconnectError }}</p>
      <div class="flex gap-3 mt-4"><button class="glass-button flex-1 px-4 py-2 rounded-lg" @click="disconnectOpen = false">Cancel</button><button class="glass-button flex-1 px-4 py-2 rounded-lg" :disabled="disconnecting" @click="disconnect">Disconnect</button></div>
    </BaseModal>
    <BaseModal :show="previewItem !== null" :title="previewItem?.name ?? 'Preview'" max-width="max-w-5xl" @close="closePreview">
      <p v-if="opening" class="text-white/60">Opening private preview…</p>
      <p v-if="previewError" role="alert" class="text-red-400 text-sm">{{ previewError }}</p>
      <template v-if="previewUrl && !previewError">
        <img v-if="previewItem?.preview_kind === 'image' || (!previewItem?.preview_kind && previewItem?.mime_type?.startsWith('image/'))" :src="previewUrl" :alt="previewItem?.name" class="max-h-[70vh] w-full object-contain" @error="previewFailed" />
        <video v-else-if="previewItem?.preview_kind === 'video' || previewItem?.mime_type?.startsWith('video/')" :src="previewUrl" controls playsinline preload="metadata" class="max-h-[70vh] w-full" @error="previewFailed" />
        <audio v-else-if="previewItem?.mime_type?.startsWith('audio/')" :src="previewUrl" controls class="w-full" @error="previewFailed" />
        <iframe v-else :src="previewUrl" :title="previewItem?.name" sandbox="" class="w-full h-[65vh] bg-white" />
      </template>
    </BaseModal>
  </section>
</template>

<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from 'vue'
import BaseModal from '@/components/BaseModal.vue'
import { cloudSources, type ConfiguredSource, type SourceItem, type SourceKind, type SourceAlbum } from '@/api/cloud-sources'
const props = defineProps<{ search?: string; category?: 'all' | 'photos' | 'music' | 'documents' }>()
const sources = ref<ConfiguredSource[]>([]), selected = ref(''), folder = ref<string[]>([]), page = ref(1), nextPage = ref<number | null>(null)
const listingRevision = ref<string | undefined>(undefined)
const albums = ref<SourceAlbum[] | null>(null), selectedAlbum = ref('')
const items = ref<SourceItem[]>([]), inventoryLoading = ref(false), loading = ref(false), inventoryError = ref(''), listingError = ref('')
const current = computed(() => sources.value.find(source => source.connection_id === selected.value))
function categoryOf(item: SourceItem): 'photos' | 'music' | 'documents' {
  // Derived Immich previews can have a generic original MIME. Use their
  // verified media kind rather than the filename or a private storage path.
  const mime = (item.mime_type ?? '').split(';')[0]!.trim().toLowerCase()
  if (item.preview_kind === 'image' || item.preview_kind === 'video' || mime.startsWith('image/') || mime.startsWith('video/')) return 'photos'
  if (mime.startsWith('audio/')) return 'music'
  return 'documents'
}
const filtered = computed(() => items.value.filter(item =>
  item.name.toLowerCase().includes((props.search ?? '').trim().toLowerCase()) &&
  (item.directory || !props.category || props.category === 'all' || categoryOf(item) === props.category),
))
const setupOpen = ref(false), kind = ref<SourceKind>('nextcloud'), login = ref(''), password = ref(''), key = ref(''), connecting = ref(false), setupError = ref('')
const disconnectOpen = ref(false), disconnecting = ref(false), disconnectError = ref('')
const previewItem = ref<SourceItem | null>(null), previewUrl = ref(''), previewError = ref(''), opening = ref(false)
let inventoryGeneration = 0, setupGeneration = 0
let inventoryAbort: AbortController | null = null, setupAbort: AbortController | null = null
let downloadAbort: AbortController | null = null
let disposed = false, listingGeneration = 0, listingAbort: AbortController | null = null, streamAbort: AbortController | null = null
const lifecycle = new AbortController()
function message(error: unknown) { return error instanceof Error ? error.message : 'The request could not be completed.' }
function label(source: ConfiguredSource) { return source.identity ? `${source.identity.kind === 'immich' ? 'Immich' : 'Nextcloud'} · ${source.identity.account_id}` : `Unavailable connection · ${source.connection_id.slice(0, 8)}` }
function size(bytes: number | null) { if (bytes === null) return 'Size unavailable'; if (bytes < 1024) return `${bytes} B`; if (bytes < 1024 ** 2) return `${(bytes / 1024).toFixed(1)} KB`; return `${(bytes / 1024 ** 2).toFixed(1)} MB` }
async function loadSources(preferred?: string) {
  inventoryAbort?.abort(); const generation = ++inventoryGeneration; inventoryAbort = new AbortController()
  inventoryLoading.value = true; inventoryError.value = ''
  try {
    const result = await cloudSources.list(inventoryAbort.signal)
    if (disposed || generation !== inventoryGeneration) return
    sources.value = result.sources
    const previous = selected.value
    selected.value = sources.value.some(source => source.connection_id === (preferred ?? selected.value)) ? (preferred ?? selected.value) : (sources.value[0]?.connection_id ?? '')
    if (previous !== selected.value) { folder.value = []; albums.value = null; selectedAlbum.value = ''; closePreview() }
    await refreshSource()
  } catch (error) { if (!disposed && generation === inventoryGeneration) inventoryError.value = message(error) }
  finally { if (!disposed && generation === inventoryGeneration) inventoryLoading.value = false }
}
async function loadPage() {
  listingAbort?.abort(); const generation = ++listingGeneration; listingAbort = new AbortController()
  items.value = []; nextPage.value = null; listingError.value = ''; loading.value = true
  if (!current.value?.identity) { loading.value = false; return }
  try {
    const requestedPage = page.value, expectedRevision = listingRevision.value
    const album = current.value?.identity?.kind === 'immich' ? selectedAlbum.value : ''
    const result = album
      ? await cloudSources.browse(selected.value, folder.value, requestedPage, listingAbort.signal, undefined, album)
      : expectedRevision
        ? await cloudSources.browse(selected.value, folder.value, requestedPage, listingAbort.signal, expectedRevision)
        : await cloudSources.browse(selected.value, folder.value, requestedPage, listingAbort.signal)
    if (disposed || generation !== listingGeneration) return
    if (current.value?.identity?.kind === 'nextcloud') {
      const revision = result.listing_revision ?? undefined
      if ((requestedPage > 1 || result.next_page !== null) && !/^[a-f0-9]{64}$/.test(revision ?? '')) throw new Error('This library could not provide consistent pages. Refresh the folder before continuing.')
      if (expectedRevision && revision !== expectedRevision) throw new Error('This folder changed. Refresh from the first page before continuing.')
      listingRevision.value = revision
    }
    albums.value = current.value?.identity?.kind === 'immich' ? result.albums ?? null : null
    items.value = result.items; nextPage.value = result.next_page
  } catch (error) { if (!disposed && generation === listingGeneration) listingError.value = message(error) }
  finally { if (!disposed && generation === listingGeneration) loading.value = false }
}
async function refreshSource() { page.value = 1; listingRevision.value = undefined; cancelDownload(); closePreview(); await loadPage() }
function selectSource() { folder.value = []; selectedAlbum.value = ''; albums.value = null; void refreshSource() }
function navigate(path: string[]) { folder.value = [...path]; void refreshSource() }
function changePage(value: number) { page.value = value; void loadPage() }
function openSetup() { setupOpen.value = true; void loadSources() }
function closeSetup() { ++setupGeneration; setupAbort?.abort(); setupAbort = null; connecting.value = false; setupOpen.value = false; login.value = ''; password.value = ''; key.value = ''; setupError.value = '' }
async function connect() {
  if (connecting.value) return
  const generation = ++setupGeneration; setupAbort = new AbortController()
  connecting.value = true; setupError.value = ''
  try {
    const credential = kind.value === 'immich' ? { kind: 'immich' as const, key: key.value } : { kind: 'nextcloud' as const, login: login.value, password: password.value }
    const result = await cloudSources.connect(credential, setupAbort.signal)
    if (disposed || generation !== setupGeneration) return
    closeSetup(); folder.value = []; selectedAlbum.value = ''; albums.value = null; page.value = 1; await loadSources(result.source.connection_id)
  } catch (error) { if (!disposed && generation === setupGeneration) setupError.value = message(error) }
  finally { if (!disposed && generation === setupGeneration) connecting.value = false }
}
async function disconnect() {
  if (disconnecting.value) return
  cancelDownload()
  disconnecting.value = true; disconnectError.value = ''
  try { await cloudSources.disconnect(selected.value, lifecycle.signal); if (disposed) return; closePreview(); disconnectOpen.value = false; folder.value = []; selectedAlbum.value = ''; albums.value = null; page.value = 1; await loadSources() }
  catch (error) { if (!disposed) disconnectError.value = message(error) }
  finally { if (!disposed) disconnecting.value = false }
}
function closePreview() {
  streamAbort?.abort(); streamAbort = null
  const url = previewUrl.value; previewUrl.value = ''; previewItem.value = null; previewError.value = ''; opening.value = false
  if (url) void cloudSources.release(url).catch(() => {})
}
async function preview(item: SourceItem) {
  closePreview(); previewItem.value = item; opening.value = true; const controller = new AbortController(); streamAbort = controller
  try {
    const url = await cloudSources.stream(item, false, controller.signal)
    if (disposed || streamAbort !== controller) { void cloudSources.release(url).catch(() => {}); return }
    previewUrl.value = url
  } catch (error) { if (!disposed && streamAbort === controller) previewError.value = message(error) }
  finally { if (!disposed && streamAbort === controller) opening.value = false }
}
function previewFailed() { previewError.value = 'The preview is unavailable or the file changed. Refresh the library and try again.' }
function cancelDownload() {
  downloadAbort?.abort(); downloadAbort = null; opening.value = false
}
async function download(item: SourceItem) {
  if (opening.value) return
  const controller = new AbortController(); downloadAbort = controller
  opening.value = true; listingError.value = ''
  try {
    const url = await cloudSources.stream(item, true, controller.signal)
    // Aborting the request is not sufficient: a completed/late reply may still
    // arrive. Never launch it in a different library or after disconnect/exit.
    if (disposed || downloadAbort !== controller) { void cloudSources.release(url).catch(() => {}); return }
    const anchor = document.createElement('a'); anchor.href = url; anchor.download = item.name; anchor.rel = 'noopener'; document.body.append(anchor); anchor.click(); anchor.remove()
  } catch (error) { if (!disposed && downloadAbort === controller) listingError.value = message(error) }
  finally { if (!disposed && downloadAbort === controller) { downloadAbort = null; opening.value = false } }
}
onMounted(() => { void loadSources() })
onUnmounted(() => { disposed = true; lifecycle.abort(); inventoryAbort?.abort(); listingAbort?.abort(); cancelDownload(); closePreview(); closeSetup() })
</script>
