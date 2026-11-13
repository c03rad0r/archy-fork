<template>
  <Teleport to="body">
    <Transition name="lightbox-fade">
      <div
        v-if="show"
        class="lightbox-backdrop lightbox-frameless"
        :class="{ 'lightbox-pip-handoff': pipHandoff, 'lightbox-expanded': expanded, 'lightbox-video-view': currentItem && isVideoFile(currentItem) }"
        role="dialog" aria-modal="true" aria-label="File viewer" data-controller-keyboard="native"
        @click.self="close"
        @keydown.capture="onKeydown"
        tabindex="0"
        ref="backdropEl"
      >
        <section class="lightbox-panel" @click.stop>
        <!-- Top bar -->
        <div class="lightbox-topbar">
          <div class="lightbox-heading">
            <span v-if="mediaItems.length > 1" class="lightbox-count">
              {{ currentIndex + 1 }} / {{ mediaItems.length }}
            </span>
            <div class="lightbox-heading-text">
              <p class="lightbox-title" :title="currentItem?.name">{{ currentItem?.name }}</p>
              <p v-if="caption" class="lightbox-caption">{{ caption }}</p>
            </div>
          </div>
          <FileActionsMenu ref="actionsMenu" v-if="currentItem && isVideoFile(currentItem) && (fileActions || downloadUrl || downloadFile)" :key="currentItem.path" :name="currentItem.name"
            :download="downloadFile ? signal => downloadFile!(currentItem!.path, signal) : undefined"
            :download-href="downloadFile ? undefined : downloadUrl?.(currentItem.path)" :can-share="fileActions && (!currentItem.source || currentItem.source.download)" :can-delete="fileActions && (!currentItem.source || currentItem.source.deletable === true)"
            @share="fileAction('share')" @delete="fileAction('delete')" />
          <div class="lightbox-actions">
            <FileActionsMenu ref="actionsMenu" v-if="currentItem && !isVideoFile(currentItem) && (fileActions || downloadUrl || downloadFile)" :key="currentItem.path" :name="currentItem.name"
              :download="downloadFile ? signal => downloadFile!(currentItem!.path, signal) : undefined"
              :download-href="downloadFile ? undefined : downloadUrl?.(currentItem.path)" :can-share="fileActions && (!currentItem.source || currentItem.source.download)" :can-delete="fileActions && (!currentItem.source || currentItem.source.deletable === true)"
              @share="fileAction('share')" @delete="fileAction('delete')" />
            <button class="lightbox-btn" :aria-label="expanded ? 'Exit fullscreen' : 'Fullscreen'"
              :title="expanded ? 'Exit fullscreen' : 'Fullscreen'" @click.stop="toggleFullscreen">
              <svg width="20" height="20" fill="none" stroke="currentColor" viewBox="0 0 24 24" aria-hidden="true">
                <path v-if="!expanded" d="M8 3H3v5m13-5h5v5M3 16v5h5m13-5v5h-5" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" />
                <path v-else d="M3 8h5V3m8 0v5h5M8 21v-5H3m13 5v-5h5" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" />
              </svg>
            </button>
            <button
              v-if="(pipAvailable || companionPip.available) && currentItem && isVideoFile(currentItem)"
              class="lightbox-btn"
              title="Picture-in-picture" aria-label="Picture-in-picture"
              @click.stop="companionPip.available ? companionPip.enter() : togglePip(videoEl)"
              :disabled="companionPip.busy.value"
            >
              <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <rect x="3" y="5" width="18" height="14" rx="2" stroke-width="2" />
                <rect x="12" y="12" width="7" height="5" rx="1" stroke-width="2" />
              </svg>
            </button>
            <button class="lightbox-btn" aria-label="Close viewer" title="Close" @click="close">
              <svg width="20" height="20" fill="none" stroke="currentColor" viewBox="0 0 24 24" aria-hidden="true"><path d="m6 6 12 12M6 18 18 6" stroke-width="2" stroke-linecap="round" /></svg>
            </button>
            <span v-if="companionPip.error.value" role="alert" class="max-w-64 text-xs text-red-200">{{ companionPip.error.value }}</span>
          </div>
        </div>

        <!-- Navigation arrows -->
        <button
          v-if="mediaItems.length > 1"
          class="lightbox-nav lightbox-nav-prev" aria-label="Previous file"
          @click.stop="prev"
        >
          <svg class="w-7 h-7" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M15 19l-7-7 7-7" />
          </svg>
        </button>
        <button
          v-if="mediaItems.length > 1"
          class="lightbox-nav lightbox-nav-next" aria-label="Next file"
          @click.stop="next"
        >
          <svg class="w-7 h-7" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M9 5l7 7-7 7" />
          </svg>
        </button>

        <!-- Media content -->
        <div class="lightbox-content" @click.stop>
          <!-- Loading -->
          <div v-if="loading" class="flex items-center justify-center h-full">
            <div class="w-12 h-12 border-3 border-white/10 border-t-white/70 rounded-full animate-spin"></div>
          </div>

          <!-- Image -->
          <img
            v-else-if="!mediaError && currentItem && currentUrl && isImageFile(currentItem)"
            :src="currentUrl"
            :alt="currentItem.name"
            class="lightbox-media-img"
            @touchstart.passive="startImageSwipe"
            @touchmove.passive="trackImageSwipe"
            @touchend="endImageSwipe"
            @touchcancel="imageSwipe = null"
            @dblclick="toggleFullscreen"
            @error="onMediaError"
          />

          <!-- Video -->
          <video
            v-else-if="!mediaError && currentItem && currentUrl && isVideoFile(currentItem)"
            ref="videoEl"
            :src="currentUrl"
            :key="currentUrl"
            class="lightbox-media-video"
            controls
            playsinline
            autoplay
            @dblclick="toggleFullscreen"
            @error="onMediaError"
            @canplay="mediaConnecting = false"
            @playing="mediaConnecting = false"
            @enterpictureinpicture="onEnterPip"
            @leavepictureinpicture="onLeavePip"
          />

          <!-- Audio -->
          <div
            v-else-if="!mediaError && currentItem && currentUrl && isAudioFile(currentItem)"
            class="lightbox-audio-container"
          >
            <div class="lightbox-audio-artwork">
              <svg class="w-20 h-20 text-orange-400/80" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path stroke-linecap="round" stroke-linejoin="round" stroke-width="1.5" d="M9 19V6l12-3v13M9 19c0 1.105-1.343 2-3 2s-3-.895-3-2 1.343-2 3-2 3 .895 3 2zm12-3c0 1.105-1.343 2-3 2s-3-.895-3-2 1.343-2 3-2 3 .895 3 2zM9 10l12-3" />
              </svg>
            </div>
            <p class="text-white/70 text-sm mt-4 truncate max-w-xs">{{ currentItem.name }}</p>
            <audio
              :src="currentUrl"
              :key="currentUrl"
              controls
              autoplay
              class="lightbox-audio-player"
              @error="onMediaError"
            />
          </div>

          <div v-if="mediaConnecting && !loading && !mediaError" class="lightbox-connecting" role="status">Connecting to video…</div>

          <!-- Documents remain in the modal; never execute arbitrary files in a node-origin frame. -->
          <div v-if="currentItem && !isPlayableFile(currentItem)" class="lightbox-file-details">
            <svg width="56" height="56" viewBox="0 0 24 24" fill="none" stroke="currentColor" aria-hidden="true"><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8Z M14 2v6h6 M8 13h8 M8 17h6" stroke-width="1.5" /></svg>
            <p class="lightbox-file-name">{{ currentItem.name }}</p>
            <p>Preview isn't available for this file type.</p>
            <p v-if="downloadFile || downloadUrl || $slots.actions">Use Download to open it in an app on your device.</p>
            <button v-if="downloadFile || downloadUrl" class="lightbox-retry" @click="actionsMenu?.requestDownload()">Download</button>
          </div>

          <!-- Error -->
          <div v-if="mediaError" class="flex flex-col items-center justify-center gap-3">
            <svg class="w-12 h-12 text-white/20" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path stroke-linecap="round" stroke-linejoin="round" stroke-width="1.5" d="M12 9v2m0 4h.01m-6.938 4h13.856c1.54 0 2.502-1.667 1.732-2.5L13.732 4.5c-.77-.833-2.694-.833-3.464 0L3.34 16.5c-.77.833.192 2.5 1.732 2.5z" />
            </svg>
            <p class="text-white/70 text-sm" role="alert">Unable to load this file.</p>
            <button class="lightbox-retry" @click="retryMedia">Try again</button>
          </div>
        </div>
        <footer v-if="$slots.actions" class="lightbox-footer"><slot name="actions" /></footer>
        </section>
      </div>
    </Transition>
  </Teleport>
</template>

<script setup lang="ts">
import { rememberRecentFile } from '@/composables/useRecentFiles'
import { cloudSources } from '@/api/cloud-sources'
import { ref, computed, watch, onBeforeUnmount, onUnmounted, nextTick } from 'vue'
import type { FileBrowserItem } from '@/api/filebrowser-client'
import { getFileCategory } from '@/composables/useFileType'
import { isPipSupported, togglePip } from '@/utils/pip'
import FileActionsMenu from './FileActionsMenu.vue'
import { useCompanionVideoPip } from '@/composables/useCompanionVideoPip'
import { usePipSession } from '@/composables/usePipSession'
import { useViewerHistory } from '@/composables/useViewerHistory'

const props = withDefaults(defineProps<{
  items: FileBrowserItem[]
  startIndex: number
  show: boolean
  fetchBlobUrl: (path: string) => Promise<string>
  streamUrl?: (path: string) => Promise<string>
  downloadUrl?: (path: string) => string
  downloadFile?: (path: string, signal?: AbortSignal) => Promise<void>
  fileActions?: boolean
  caption?: string
  trackRecent?: boolean
  revokeBlobUrls?: boolean
}>(), { revokeBlobUrls: true })

const emit = defineEmits<{
  close: []
  share: [item: FileBrowserItem]
  delete: [item: FileBrowserItem]
}>()

const currentIndex = ref(0)
const loading = ref(false)
const mediaError = ref(false)
const mediaConnecting = ref(false)
const currentUrl = ref<string | null>(null)
const backdropEl = ref<HTMLElement | null>(null)
const videoEl = ref<HTMLVideoElement | null>(null)
const actionsMenu = ref<InstanceType<typeof FileActionsMenu> | null>(null)
const companionPip = useCompanionVideoPip(videoEl)

const expanded = ref(false)
let loadId = 0
let disposed = false
let closing = false
let previousFocus: HTMLElement | null = null
let previousOverflow: string | null = null
let background: { element: HTMLElement; inert: boolean }[] = []
const historyEntry = useViewerHistory(close)

const pipAvailable = isPipSupported()
const pipSession = usePipSession()
const pipHandoff = ref(false)
// Bounded fallback for the transitionend-driven close below — covers a
// browser that skips the transition entirely (including the reduced-motion
// path, where the CSS transition duration is zero and transitionend never
// fires).
const PIP_HANDOFF_FALLBACK_MS = 350
let handoffTimer: ReturnType<typeof setTimeout> | null = null

const urlCache = new Map<string, string>()

// Indexing is shared by Cloud and PeerFiles: every regular file can open a modal.
const mediaItems = computed(() => props.items.filter(item => !item.isDir))

const currentItem = computed(() => mediaItems.value[currentIndex.value] ?? null)
let imageSwipe: { x: number; y: number; started: number; path: string } | null = null
function startImageSwipe(event: TouchEvent) {
  imageSwipe = null
  if (event.touches.length !== 1 || !currentItem.value || !isImageFile(currentItem.value)) return
  const touch = event.touches[0]!
  imageSwipe = { x: touch.clientX, y: touch.clientY, started: Date.now(), path: currentItem.value.path }
}
function trackImageSwipe(event: TouchEvent) {
  if (event.touches.length !== 1) imageSwipe = null
}
function endImageSwipe(event: TouchEvent) {
  const start = imageSwipe
  imageSwipe = null
  if (!start || event.touches.length || event.changedTouches.length !== 1 || currentItem.value?.path !== start.path) return
  const touch = event.changedTouches[0]!
  const dx = touch.clientX - start.x, dy = touch.clientY - start.y
  if (Date.now() - start.started > 1000 || Math.abs(dx) < 50 || Math.abs(dx) < Math.abs(dy) * 1.5) return
  if (event.cancelable) event.preventDefault()
  if (dx < 0) next()
  else prev()
}

function category(item: FileBrowserItem) {
  // Peer catalogs can use opaque names; response MIME takes precedence.
  if (item.type?.startsWith('image/')) return 'image'
  if (item.type?.startsWith('video/')) return 'video'
  if (item.type?.startsWith('audio/')) return 'audio'
  if (item.type?.includes('/')) return 'file'
  const ext = item.name.includes('.') ? item.name.split('.').pop()!.toLowerCase() : ''
  return getFileCategory(ext, item.isDir)
}
function isImageFile(item: FileBrowserItem) { return category(item) === 'image' }
function isVideoFile(item: FileBrowserItem) { return category(item) === 'video' }
function isAudioFile(item: FileBrowserItem) { return category(item) === 'audio' }
function isPlayableFile(item: FileBrowserItem) { return isImageFile(item) || isVideoFile(item) || isAudioFile(item) }
function revokeUrl(url: string) {
  if (props.revokeBlobUrls !== false && url.startsWith('blob:')) URL.revokeObjectURL(url)
  if (/^\/api\/blob\/cloud-source\/[a-f0-9-]{36}$/.test(url)) void cloudSources.release(url).catch(() => {})
}

async function loadMedia(item: FileBrowserItem) {
  const requestId = ++loadId
  loading.value = true
  mediaError.value = false
  mediaConnecting.value = isVideoFile(item)
  currentUrl.value = null
  try {
    let url = urlCache.get(item.path)
    if (!url) {
      url = (isVideoFile(item) || isAudioFile(item)) && props.streamUrl
        ? await props.streamUrl(item.path) : await props.fetchBlobUrl(item.path)
      if (disposed || requestId !== loadId) {
        revokeUrl(url)
        return
      }
      urlCache.set(item.path, url)
    }
    if (requestId === loadId) { currentUrl.value = url; if (props.trackRecent) rememberRecentFile(item) }
  } catch {
    if (requestId === loadId) mediaError.value = true
  } finally {
    if (requestId === loadId) loading.value = false
  }
}

function retryMedia() {
  const item = currentItem.value
  if (!item) return
  const old = urlCache.get(item.path)
  if (old) revokeUrl(old)
  urlCache.delete(item.path)
  void loadMedia(item)
}

function prev() {
  const len = mediaItems.value.length
  if (len <= 1) return
  currentIndex.value = (currentIndex.value - 1 + len) % len
}

function next() {
  const len = mediaItems.value.length
  if (len <= 1) return
  currentIndex.value = (currentIndex.value + 1) % len
}

function fileAction(action: 'share' | 'delete') { return finishClose(action) }
function close() { return finishClose() }
async function finishClose(action?: 'share' | 'delete') {
  if (closing) return
  closing = true
  const item = currentItem.value
  await historyEntry.release()
  companionPip.stop()
  if (document.fullscreenElement === backdropEl.value) void document.exitFullscreen?.().catch(() => {})
  restorePage()
  emit('close')
  if (item && action === 'share') emit('share', item)
  if (item && action === 'delete') emit('delete', item)
}

async function finishPipHandoff() {
  backdropEl.value?.removeEventListener('transitionend', finishPipHandoff)
  if (handoffTimer) {
    clearTimeout(handoffTimer)
    handoffTimer = null
  }
  await close()
}

// Listens for the enterpictureinpicture event itself, rather than inferring
// from the button click, so PiP entered by any route (the browser's own
// control, a keyboard shortcut) behaves the same. Order matters here and
// must stay exactly this: adopt first, animate second, emit last — adopting
// first is what makes the element survive the unmount the emit triggers.
function onEnterPip() {
  const video = videoEl.value
  if (!video) return
  const ownedUrl = currentUrl.value
  // Transfer blob ownership with the video so unmount cannot interrupt PiP.
  if (ownedUrl) {
    for (const [path, url] of urlCache) if (url === ownedUrl) urlCache.delete(path)
  }
  pipSession.adopt(video, ownedUrl ? () => revokeUrl(ownedUrl) : undefined)
  pipHandoff.value = true
  backdropEl.value?.addEventListener('transitionend', finishPipHandoff, { once: true })
  handoffTimer = setTimeout(finishPipHandoff, PIP_HANDOFF_FALLBACK_MS)
}

// The session's own leavepictureinpicture listener (attached in
// usePipSession at adopt time) is the primary release path, since the
// lightbox has normally already unmounted by the time PiP is exited. This
// handler only covers the case where the lightbox is somehow still
// mounted; release() is idempotent so calling it twice is harmless.
function onLeavePip() {
  pipSession.release()
}

type SafariVideo = HTMLVideoElement & { webkitEnterFullscreen?: () => void }
async function toggleFullscreen() {
  if (document.fullscreenElement === backdropEl.value) {
    try { await document.exitFullscreen() } catch { /* Keep the exit control available. */ }
    return
  }
  if (expanded.value) { expanded.value = false; return }
  const el = backdropEl.value
  if (!el) return
  try {
    if (el.requestFullscreen) {
      await el.requestFullscreen()
      expanded.value = true
      return
    }
    const video = videoEl.value as SafariVideo | null
    if (video?.webkitEnterFullscreen) { video.webkitEnterFullscreen(); return }
  } catch { /* Embedded browsers may deny native fullscreen; expand in-place. */ }
  expanded.value = true
}

function fullscreenChanged() {
  expanded.value = document.fullscreenElement === backdropEl.value
}

function restorePage() {
  if (previousOverflow !== null) document.body.style.overflow = previousOverflow
  previousOverflow = null
  for (const entry of background) entry.element.inert = entry.inert
  background = []
  previousFocus?.focus({ preventScroll: true })
  previousFocus = null
  document.removeEventListener('fullscreenchange', fullscreenChanged)
}

function onMediaError() {
  mediaError.value = true
  mediaConnecting.value = false
  loading.value = false
}

function onKeydown(e: KeyboardEvent) {
  if ((e.target as Element)?.closest?.('.file-actions-overlay')) return
  if (e.key === 'Escape') {
    e.preventDefault()
    e.stopPropagation()
    if (expanded.value) void toggleFullscreen()
    else close()
  } else if (e.key === 'Tab') {
    const controls = Array.from(backdropEl.value?.querySelectorAll<HTMLElement>('button:not(:disabled), a[href], video[controls], audio[controls]') ?? [])
    const first = controls[0], last = controls[controls.length - 1]
    if (e.shiftKey && (document.activeElement === first || document.activeElement === backdropEl.value)) { e.preventDefault(); last?.focus() }
    else if (!e.shiftKey && document.activeElement === last) { e.preventDefault(); first?.focus() }
  } else if (!(e.target instanceof HTMLMediaElement)) {
    if (e.key === 'ArrowLeft') { e.preventDefault(); prev() }
    else if (e.key === 'ArrowRight') { e.preventDefault(); next() }
  }
}

watch(() => props.show, async (visible) => {
  if (visible) {
    pipHandoff.value = false
    closing = false
    expanded.value = false
    previousFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null
    previousOverflow = document.body.style.overflow
    document.body.style.overflow = 'hidden'
    document.addEventListener('fullscreenchange', fullscreenChanged)
    currentIndex.value = Math.max(0, Math.min(props.startIndex, mediaItems.value.length - 1))
    await nextTick()
    if (!props.show || disposed) return
    background = Array.from(document.body.children).filter((el): el is HTMLElement => el instanceof HTMLElement && !el.contains(backdropEl.value) && !el.hasAttribute('data-pip-session-host')).map(element => ({ element, inert: element.inert }))
    for (const entry of background) entry.element.inert = true
    historyEntry.acquire()
    backdropEl.value?.querySelector<HTMLElement>('[aria-label="Close viewer"]')?.focus()
  } else {
    companionPip.stop()
    stopModalMedia()
    ++loadId
    historyEntry.release()
    restorePage()
  }
}, { immediate: true })

watch([currentItem, () => props.show], ([item, visible]) => {
  companionPip.stop()
  if (visible && item && !isPlayableFile(item) && props.trackRecent) rememberRecentFile(item)
  if (visible && item && isPlayableFile(item)) void loadMedia(item)
  else { ++loadId; mediaConnecting.value = false; loading.value = false; mediaError.value = false; currentUrl.value = null }
}, { immediate: true })

function stopModalMedia() {
  // An adopted PiP video lives outside the modal. Stop only media still owned here.
  for (const media of backdropEl.value?.querySelectorAll<HTMLMediaElement>('video, audio') ?? []) {
    media.pause()
    media.removeAttribute('src')
    media.load()
  }
}
onBeforeUnmount(stopModalMedia)

onUnmounted(() => {
  disposed = true
  ++loadId
  if (handoffTimer) clearTimeout(handoffTimer)
  historyEntry.release()
  restorePage()
  for (const url of urlCache.values()) {
    revokeUrl(url)
  }
  urlCache.clear()
})
</script>

<style scoped>
.lightbox-backdrop {
  position: fixed; inset: 0; z-index: 4000; height: 100dvh; box-sizing: border-box;
  padding: max(20px, var(--safe-area-top, env(safe-area-inset-top, 0px))) max(20px, env(safe-area-inset-right, 0px)) max(20px, var(--safe-area-bottom, env(safe-area-inset-bottom, 0px))) max(20px, env(safe-area-inset-left, 0px));
  overflow: hidden; overscroll-behavior: contain; display: flex; align-items: center; justify-content: center;
  background: rgba(0, 0, 0, .78); backdrop-filter: blur(12px); -webkit-backdrop-filter: blur(12px); outline: none;
}
.lightbox-panel {
  position: relative; width: min(1200px, 100%); height: min(860px, 100%); min-height: 0;
  display: flex; flex-direction: column; overflow: hidden; border-radius: 20px;
  background: transparent; color: #f1f4f7; border: 0; box-shadow: none;
}
.lightbox-topbar {
  display: flex; flex: none; align-items: center; gap: 12px; padding: 12px 16px;
  background: transparent; border-bottom: 0; z-index: 10;
}
.lightbox-heading-text { min-width: 0; }
.lightbox-caption { color: #d0b991; font-size: 12px; margin-top: 3px; }
.lightbox-file-details { max-width: 520px; text-align: center; padding: 16px; display: flex; flex-direction: column; align-items: center; gap: 16px; color: #b7c0ca; overflow: auto; max-height: 100%; }
.lightbox-file-name { max-width: 100%; overflow-wrap: anywhere; font-weight: 600; color: white; }
.lightbox-footer { flex: none; display: flex; justify-content: center; padding: 12px; background: transparent; border-top: 0; }
.lightbox-footer :deep(button) { min-height: 44px; padding: 10px 24px; border-radius: 12px; background: #303b47; color: white; }
.lightbox-heading { flex: 1; display: flex; align-items: center; gap: 12px; min-width: 0; }
.lightbox-title { overflow: hidden; white-space: nowrap; text-overflow: ellipsis; color: #eee; font-size: 14px; }
.lightbox-count { flex: none; font-size: 12px; color: #aaa; font-variant-numeric: tabular-nums; }
.lightbox-actions { display: flex; flex: none; gap: 8px; }
.lightbox-actions [role="alert"] { position: absolute; bottom: 64px; left: 50%; transform: translateX(-50%); width: min(300px, 80vw); padding: 12px; border-radius: 12px; background: #411c1c; }
.lightbox-btn:focus-visible, .lightbox-nav:focus-visible, .lightbox-retry:focus-visible { outline: 2px solid white; outline-offset: 3px; }
.lightbox-retry { padding: 12px 20px; border-radius: 24px; background: #292929; color: white; }
.lightbox-btn {
  width: 44px;
  height: 44px;
  flex: 0 0 44px;
  padding: 0;
  border-radius: 50%;
  display: flex;
  align-items: center;
  justify-content: center;
  color: rgba(255, 255, 255, 0.7);
  background: rgba(255, 255, 255, 0.08);
  backdrop-filter: blur(12px);
  -webkit-backdrop-filter: blur(12px);
  border: 1px solid rgba(255, 255, 255, 0.1);
  transition: background-color 0.2s, color 0.2s, border-color 0.2s;
  cursor: pointer;
}
/* Override the global button press scale without moving pagination targets. */
.lightbox-btn, .lightbox-btn:active:not(:disabled), .lightbox-nav:active:not(:disabled) { transform: none !important; }
.lightbox-btn:hover {
  background: rgba(255, 255, 255, 0.15);
  color: white;
}

.lightbox-nav {
  position: absolute;
  top: calc(50% - 1.5rem);
  transform: none !important;
  width: 3rem;
  height: 3rem;
  padding: 0;
  border-radius: 50%;
  display: flex;
  align-items: center;
  justify-content: center;
  color: rgba(255, 255, 255, 0.5);
  background: rgba(255, 255, 255, 0.06);
  backdrop-filter: blur(12px);
  -webkit-backdrop-filter: blur(12px);
  border: 1px solid rgba(255, 255, 255, 0.08);
  transition: background-color 0.2s, color 0.2s, border-color 0.2s;
  cursor: pointer;
  z-index: 10;
}
.lightbox-nav:hover {
  background: rgba(255, 255, 255, 0.12);
  color: white;
  border-color: rgba(255, 255, 255, 0.15);
}
.lightbox-nav-prev { left: 1rem; }
.lightbox-nav-next { right: 1rem; }

.lightbox-connecting { position: absolute; align-self: center; padding: 12px 20px; border-radius: 12px; background: #111c; color: #eee; pointer-events: none; }
.lightbox-content {
  position: relative; flex: 1; display: flex; align-items: center; justify-content: center; width: 100%; min-height: 0; max-width: none; max-height: none;
  box-sizing: border-box; overflow: hidden; padding: 20px 72px; background: transparent;
}

.lightbox-media-img {
  max-width: 100%;
  max-height: 100%;
  object-fit: contain;
  border-radius: 0.5rem;
  box-shadow: 0 25px 60px rgba(0, 0, 0, 0.5);
}

.lightbox-media-video {
  width: 100%;
  height: auto;
  max-height: 100%;
  object-fit: contain;
  border-radius: 0;
  background: black;
  cursor: pointer;
}

.lightbox-audio-container {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 1rem;
  padding: 2rem;
}

.lightbox-audio-artwork {
  width: 12rem;
  height: 12rem;
  border-radius: 1.5rem;
  display: flex;
  align-items: center;
  justify-content: center;
  background: linear-gradient(135deg, rgba(251, 146, 60, 0.12) 0%, rgba(251, 146, 60, 0.04) 100%);
  border: 1px solid rgba(251, 146, 60, 0.15);
  box-shadow: 0 20px 50px rgba(0, 0, 0, 0.3);
}

.lightbox-audio-player {
  width: 100%;
  max-width: 24rem;
  margin-top: 1rem;
  border-radius: 2rem;
  filter: invert(1) hue-rotate(180deg) brightness(0.85) contrast(0.9);
}

/* Transitions */
.lightbox-fade-enter-active,
.lightbox-fade-leave-active {
  transition: opacity 0.25s ease;
}
.lightbox-fade-enter-from,
.lightbox-fade-leave-to {
  opacity: 0;
}

/* Picture-in-picture handoff (UIFIX-05): reads as the video moving into the
   PiP window rather than a dismissal. The backdrop's blur/opacity fall away
   while the content scales down and drifts toward the bottom-right corner
   most browsers default the PiP window to — a best-effort convention, since
   the actual corner is browser- and user-controlled. Applied only on the
   PiP path; a normal close (button or Escape) never gets this class. */
.lightbox-pip-handoff {
  transition: opacity 0.3s ease, backdrop-filter 0.3s ease;
  opacity: 0;
  backdrop-filter: blur(0px);
  -webkit-backdrop-filter: blur(0px);
}
.lightbox-pip-handoff .lightbox-topbar,
.lightbox-pip-handoff .lightbox-nav {
  transition: opacity 0.3s ease;
  opacity: 0;
}
.lightbox-pip-handoff .lightbox-content {
  transition: transform 0.3s cubic-bezier(0.22, 1, 0.36, 1), opacity 0.3s ease;
  transform: scale(0.4) translate(40vw, 40vh);
  opacity: 0;
}

@media (prefers-reduced-motion: reduce) {
  .lightbox-pip-handoff,
  .lightbox-pip-handoff .lightbox-topbar,
  .lightbox-pip-handoff .lightbox-nav,
  .lightbox-pip-handoff .lightbox-content {
    transition: none;
  }
}

/* Back stays in the title row; navigation and fullscreen have a separate touch row. */
@media (max-width: 768px), (max-height: 500px) and (pointer: coarse) {
  .lightbox-backdrop { padding: calc(var(--safe-area-top, env(safe-area-inset-top, 0px)) + 8px) max(8px, env(safe-area-inset-right, 0px)) calc(var(--safe-area-bottom, env(safe-area-inset-bottom, 0px)) + 8px) max(8px, env(safe-area-inset-left, 0px)); }
  .lightbox-panel { border-radius: 16px; width: 100%; height: 100%; padding-bottom: 64px; }
  .lightbox-topbar { padding: 8px; gap: 8px; }
  .lightbox-heading { gap: 6px; }
  .lightbox-count { display: none; }
  .lightbox-actions { position: absolute; bottom: 10px; left: 50%; transform: translateX(-50%); gap: 8px; }
  .lightbox-content { padding: 8px; }
  .lightbox-nav { top: auto; bottom: 10px; transform: none; width: 44px; height: 44px; padding: 0; }
  .lightbox-nav-prev { left: 12px; }
  .lightbox-nav-next { right: 12px; }
  .lightbox-audio-container { padding: 8px; max-width: 100%; }
  .lightbox-audio-artwork { width: 6rem; height: 6rem; }
}
.lightbox-expanded { padding: var(--safe-area-top, env(safe-area-inset-top, 0px)) env(safe-area-inset-right, 0px) var(--safe-area-bottom, env(safe-area-inset-bottom, 0px)) env(safe-area-inset-left, 0px); }
.lightbox-expanded .lightbox-panel { width: 100%; height: 100%; border: 0; border-radius: 0; }
.lightbox-expanded .lightbox-content { padding-left: 0; padding-right: 0; }
@media (prefers-reduced-motion: reduce) {
  .lightbox-fade-enter-active, .lightbox-fade-leave-active { transition: none; }
}
/* Cloud media and screenshot galleries share the same frameless viewer. */
.lightbox-frameless .lightbox-panel {
  width: fit-content; height: auto; max-width: 100%; overflow: visible;
  border: 0; border-radius: 0; padding: 0; background: transparent; box-shadow: none;
}
.lightbox-frameless .lightbox-topbar {
  position: fixed; top: max(12px, var(--safe-area-top, env(safe-area-inset-top, 0px)));
  left: 12px; right: 12px; padding: 0; border: 0; background: transparent;
}
.lightbox-frameless .lightbox-actions { position: static; transform: none; }
.lightbox-frameless .lightbox-content { flex: none; padding: 0; background: transparent; overflow: visible; }
.lightbox-frameless .lightbox-media-img {
  display: block; width: auto; height: auto; max-width: 100%; max-height: calc(100dvh - 144px);
  border-radius: 0.5rem; box-shadow: none; touch-action: pan-y pinch-zoom;
}
.lightbox-frameless .lightbox-nav { position: fixed; }
.lightbox-frameless .lightbox-footer { background: transparent; border: 0; }
@media (max-width: 640px) {
  .lightbox-frameless .lightbox-actions {
    position: fixed;
    top: auto;
    bottom: calc(24px + var(--safe-area-bottom, env(safe-area-inset-bottom, 0px)));
    left: 50%; right: auto; transform: translateX(-50%);
    gap: 8px;
  }
  .lightbox-frameless .lightbox-nav {
    bottom: calc(88px + var(--safe-area-bottom, env(safe-area-inset-bottom, 0px)));
  }
  .lightbox-frameless .lightbox-nav-prev { left: calc(24px + env(safe-area-inset-left, 0px)); }
  .lightbox-frameless .lightbox-nav-next { right: calc(24px + env(safe-area-inset-right, 0px)); }
  .lightbox-frameless .lightbox-media-img { max-height: calc(100dvh - 200px); }
}

/* Restore the earlier edge-to-edge video viewer, keeping native controls clear. */
.lightbox-video-view .lightbox-panel { width: 100%; height: 100%; }
.lightbox-video-view .lightbox-content {
  flex: 1; height: 100%; overflow: hidden;
  padding: calc(var(--safe-area-top, env(safe-area-inset-top, 0px)) + 76px) 56px calc(var(--safe-area-bottom, env(safe-area-inset-bottom, 0px)) + 16px);
}
@media (max-width: 768px), (max-height: 500px) and (pointer: coarse) {
  .lightbox-video-view .lightbox-actions {
    position: fixed;
    bottom: calc(var(--safe-area-bottom, env(safe-area-inset-bottom, 0px)) + 12px);
    left: 50%; right: auto; transform: translateX(-50%); gap: 8px;
  }
  .lightbox-video-view .lightbox-content {
    padding: calc(var(--safe-area-top, env(safe-area-inset-top, 0px)) + 48px) max(8px, env(safe-area-inset-right, 0px)) calc(var(--safe-area-bottom, env(safe-area-inset-bottom, 0px)) + 72px) max(8px, env(safe-area-inset-left, 0px));
  }
  .lightbox-video-view .lightbox-nav { top: auto; bottom: calc(var(--safe-area-bottom, env(safe-area-inset-bottom, 0px)) + 12px); }
  .lightbox-video-view .lightbox-nav-prev { left: max(12px, env(safe-area-inset-left, 0px)); }
  .lightbox-video-view .lightbox-nav-next { right: max(12px, env(safe-area-inset-right, 0px)); }
}
.lightbox-video-view.lightbox-expanded .lightbox-content { padding-top: var(--safe-area-top, env(safe-area-inset-top, 0px)); }
.lightbox-video-view.lightbox-expanded .lightbox-heading { visibility: hidden; }
</style>
