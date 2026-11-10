<template>
  <span class="w-14 h-14 shrink-0 rounded-xl transition-all group-hover:-translate-y-1 group-hover:shadow-lg bg-white/5 overflow-hidden flex items-center justify-center">
    <img v-if="url && category === 'image' && !failed" :src="url" alt="" class="w-full h-full object-cover" @error="failed = true" />
    <video v-else-if="url && category === 'video' && !failed" :src="url + '#t=0.1'" muted playsinline preload="metadata" class="w-full h-full object-cover" @error="failed = true" />
    <svg v-else class="w-7 h-7" :class="iconColor" fill="none" stroke="currentColor" viewBox="0 0 24 24" aria-hidden="true"><path v-for="(path, i) in iconPaths" :key="i" :d="path" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" /></svg>
  </span>
</template>
<script setup lang="ts">
import { computed, ref, toRef } from 'vue'
import type { FileBrowserItem } from '@/api/filebrowser-client'
import { fileBrowserClient } from '@/api/filebrowser-client'
import { useFileType } from '@/composables/useFileType'
import { useSourceThumbnail } from '@/composables/useSourceThumbnail'
const props = defineProps<{ item: FileBrowserItem; ownedUrl?: string }>()
const failed = ref(false)
const { category, iconPaths, iconColor } = useFileType(computed(() => props.item.extension || props.item.name.split('.').pop() || ''), computed(() => false))
const sourceUrl = useSourceThumbnail(toRef(props, 'item'))
const url = computed(() => props.ownedUrl || (props.item.source ? sourceUrl.value : ['image', 'video'].includes(category.value) ? fileBrowserClient.downloadUrl(props.item.path) : null))
</script>
