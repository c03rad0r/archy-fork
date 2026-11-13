<template>
  <div class="screenshot-strip" data-no-parent-swipe tabindex="0" :aria-label="label">
    <button v-for="(screenshot, index) in screenshots" :key="screenshot.src"
      type="button" class="screenshot-thumbnail" :aria-label="screenshot.alt" @click="open(index, $event)">
      <img :src="screenshot.src" :alt="screenshot.alt" class="screenshot-image" loading="lazy" />
    </button>
    <template v-if="screenshots.length === 0">
      <div v-for="index in 2" :key="index" class="screenshot-placeholder aspect-video rounded-xl border border-white/10 bg-white/5 flex items-center justify-center" aria-hidden="true">
        <svg class="w-12 h-12 text-white/20" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path stroke-linecap="round" stroke-linejoin="round" stroke-width="1.5" d="M4 3h16a1 1 0 011 1v16a1 1 0 01-1 1H4a1 1 0 01-1-1V4a1 1 0 011-1zm-1 13l5-5 4 4 3-3 6 6M16 7h.01" />
        </svg>
      </div>
    </template>
  </div>
  <p v-if="screenshots.length === 0" class="text-sm text-white/40 mt-4">{{ emptyLabel }}</p>
  <MediaLightbox v-if="opened" :items="lightboxItems" :start-index="activeIndex" :show="opened"
    :fetch-blob-url="screenshotUrl" :download-url="downloadUrl" :revoke-blob-urls="false" @close="opened = false" />
</template>

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import MediaLightbox from '@/components/cloud/MediaLightbox.vue'
import type { FileBrowserItem } from '@/api/filebrowser-client'
const props = defineProps<{ screenshots: { src: string; alt: string }[]; label: string; emptyLabel: string }>()
const activeIndex = ref(0)
const opened = ref(false)
const lightboxItems = computed<FileBrowserItem[]>(() => props.screenshots.map(screenshot => ({
  name: screenshot.alt, path: screenshot.src, size: 0, modified: '', isDir: false, type: 'image/webp', extension: 'webp',
})))
function open(index: number, event: MouseEvent) {
  (event.currentTarget as HTMLButtonElement).focus({ preventScroll: true })
  activeIndex.value = index
  opened.value = true
}
async function screenshotUrl(path: string) { return path }
function downloadUrl(path: string) { return path }
watch(() => props.screenshots, () => { opened.value = false })
</script>

<style scoped>
.screenshot-strip {
  display: flex;
  flex-wrap: nowrap;
  gap: 1rem;
  overflow-x: auto;
  padding-bottom: 0.75rem;
  scroll-snap-type: x proximity;
  overscroll-behavior-x: contain;
}
.screenshot-thumbnail {
  display: block;
  flex: 0 0 auto;
  padding: 0;
  border: 0;
  border-radius: 0.75rem;
  background: transparent;
  scroll-snap-align: start;
  cursor: zoom-in;
}
.screenshot-image {
  display: block;
  height: clamp(180px, 32vw, 320px);
  width: auto;
  max-width: none;
  border-radius: inherit;
}
.screenshot-thumbnail:focus-visible { outline: 2px solid #a5c9ff; outline-offset: -2px; }
.screenshot-placeholder { flex: 0 0 auto; height: clamp(180px, 32vw, 320px); }
</style>
