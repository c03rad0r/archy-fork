<template>
  <div class="home-quick-launch p-4 bg-white/5 rounded-lg flex items-center justify-around gap-2" data-home-recent-files>
    <template v-if="recentFiles.length">
      <button v-for="entry in recentFiles" :key="entry.key" type="button" class="group w-14 min-w-0 shrink-0 flex flex-col items-center gap-1" :title="entry.item.name + ' — ' + entry.activity" :aria-label="'Open ' + entry.item.name" :disabled="busy" @click="open(entry)">
        <RecentFileThumbnail :item="entry.item" :owned-url="entry.owned ? '/api/peer-content/' + encodeURIComponent(entry.owned.onion) + '/' + encodeURIComponent(entry.owned.content_id) : undefined" />
        <span class="block w-14 max-w-full truncate text-center text-[11px] leading-tight text-white/60" aria-hidden="true">{{ entry.item.name }}</span>
      </button>
    </template>
    <p v-else class="text-xs text-white/50 text-center">Your recent files will appear here.</p>
    <p v-if="error || owned.error.value" class="text-xs text-red-300" role="alert">{{ error || owned.error.value }}</p>
  </div>
  <MediaLightbox v-if="selected" :items="[selected]" :start-index="0" :show="true" :fetch-blob-url="cloud.fetchBlobUrl" :stream-url="cloud.streamUrl" :download-file="cloud.downloadFile" track-recent @close="selected = null" />
  <MediaLightbox v-if="owned.lightboxIndex.value !== null" :items="owned.lightboxItems.value" :start-index="owned.lightboxIndex.value" :show="true" :fetch-blob-url="owned.resolveBlobUrl" :download-url="owned.downloadUrl" @close="owned.closeLightbox()" />
</template>
<script setup lang="ts">
import { ref } from 'vue'
import { recentFiles, rememberRecentFile, type RecentFile } from '@/composables/useRecentFiles'
import { useCloudStore } from '@/stores/cloud'
import { useCloudSourcesStore } from '@/stores/cloudSources'
import { usePaidItemViewer } from '@/composables/usePaidItemViewer'
import { useAudioPlayer } from '@/composables/useAudioPlayer'
import { getFileCategory } from '@/composables/useFileType'
import type { FileBrowserItem } from '@/api/filebrowser-client'
import MediaLightbox from '@/components/cloud/MediaLightbox.vue'
import RecentFileThumbnail from '@/components/cloud/RecentFileThumbnail.vue'
const cloud = useCloudStore(), sources = useCloudSourcesStore(), owned = usePaidItemViewer(), audio = useAudioPlayer()
const selected = ref<FileBrowserItem | null>(null), busy = ref(false), error = ref<string | null>(null)
async function open(entry: RecentFile) {
  error.value = null; busy.value = true
  try {
    if (entry.owned) { await owned.open(entry.owned); return }
    if (entry.item.source) sources.register([entry.item.source])
    if (getFileCategory(entry.item.extension, false) === 'audio') {
      audio.play(await cloud.streamUrl(entry.item.path), entry.item.name)
      rememberRecentFile(entry.item)
    } else selected.value = entry.item
  } catch (e) { error.value = e instanceof Error ? e.message : 'Unable to open this file.' }
  finally { busy.value = false }
}
</script>
