<template>
  <div class="cloud-file-item group" data-controller-container>
    <div class="cloud-file-primary" role="button" tabindex="0" data-controller-primary
      :aria-label="item.name" @click="handleClick"
      @keydown.enter.self.prevent="handleClick" @keydown.space.self.prevent="handleClick">
    <!-- Thumbnail / Icon -->
    <div class="cloud-file-item-thumb">
      <img
        v-if="isImage && thumbnailUrl && !imgFailed"
        :src="thumbnailUrl"
        :alt="item.name"
        class="w-full h-full object-cover rounded-[6px] transition-transform duration-300 group-hover:scale-105"
        loading="lazy"
        @error="imgFailed = true"
      />
      <div v-else class="w-full h-full rounded-[6px] flex items-center justify-center bg-white/8">
        <svg class="w-5 h-5" :class="iconColor" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            v-for="(d, i) in iconPaths"
            :key="i"
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="1.5"
            :d="d"
          />
        </svg>
      </div>
    </div>

    <!-- Content -->
    <div class="min-w-0 flex-1 py-0.5">
      <p class="text-sm font-semibold truncate text-white/90">{{ item.name }}</p>
      <p class="text-xs mt-0.5 text-white/40">
        <span v-if="!item.isDir">{{ formatSize(item.size) }}</span>
        <span v-if="!item.isDir"> · </span>
        <span>{{ formatDate(item.modified) }}</span>
      </p>
      <!-- Type badge -->
      <div class="flex items-center gap-1.5 mt-1.5">
        <span class="cloud-file-badge" :class="badgeClass">
          {{ badgeLabel }}
        </span>
        <span v-if="item.extension && !item.isDir" class="cloud-file-badge bg-white/8 text-white/50">
          .{{ item.extension }}
        </span>
      </div>
    </div>

    </div>
    <div class="cloud-card-action-zone" @click.stop @pointerdown.stop @keydown.stop>
      <FileActionsMenu ref="actions" :key="item.path" class="cloud-card-menu" :name="item.name"
        :download="item.isDir || (item.source && !item.source.download) ? undefined : signal => cloudStore.downloadFile(item.path, signal)"
        :can-share="!item.source || (!item.isDir && item.source.download)" :can-delete="!item.isDir && (!item.source || item.source.deletable === true)"
        @share="emit('share', item.path, item.name, item.isDir)" @delete="emit('delete', item.path)" />
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, ref, toRef } from 'vue'
import { useSourceThumbnail } from '@/composables/useSourceThumbnail'
import FileActionsMenu from './FileActionsMenu.vue'
import type { FileBrowserItem } from '@/api/filebrowser-client'
import { useCloudStore } from '@/stores/cloud'
import { useFileType, formatSize, formatDate } from '@/composables/useFileType'

const props = defineProps<{
  item: FileBrowserItem
}>()

const emit = defineEmits<{
  navigate: [path: string]
  delete: [path: string]
  share: [path: string, name: string, isDir: boolean]
  preview: [path: string]
  play: [path: string, name: string]
}>()

const cloudStore = useCloudStore()
const imgFailed = ref(false)
const actions = ref<InstanceType<typeof FileActionsMenu> | null>(null)

const ext = computed(() => props.item.extension)
const isDir = computed(() => props.item.isDir)
const { isImage, isVideo, isAudio, iconPaths, iconColor, badgeLabel, badgeClass } = useFileType(ext, isDir)

const sourceThumbnail = useSourceThumbnail(toRef(props, 'item'))
const thumbnailUrl = computed(() => {
  if (props.item.source) return sourceThumbnail.value
  if (!isImage.value || imgFailed.value) return null
  return cloudStore.downloadUrl(props.item.path)
})

function handleClick() {
  if (props.item.isDir) {
    emit('navigate', props.item.path)
  } else if (isAudio.value) {
    // Music goes to the global bottom-bar player, not the lightbox.
    emit('play', props.item.path, props.item.name)
  } else if (isImage.value || isVideo.value) {
    emit('preview', props.item.path)
  } else {
    // Non-media files open by downloading — a click should always act on the file.
    void actions.value?.requestDownload()
  }
}
</script>

<style scoped>
.cloud-file-item { padding: 0; gap: 0; align-items: stretch; cursor: default; }
.cloud-file-primary { display: flex; align-items: center; gap: 12px; flex: 1; min-width: 0; padding: 10px 0 10px 12px; cursor: pointer; border-radius: inherit; }
.cloud-file-primary:focus-visible { outline: 2px solid rgba(255,255,255,.6); outline-offset: -2px; }
.cloud-card-action-zone { display: flex; align-items: center; flex: none; padding: 10px 12px 10px 8px; }
.cloud-card-menu { flex: none; }
</style>
