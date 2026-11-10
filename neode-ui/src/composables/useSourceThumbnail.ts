import { ref, watch, onUnmounted, type Ref } from 'vue'
import { cloudSources } from '@/api/cloud-sources'
import type { FileBrowserItem } from '@/api/filebrowser-client'
export function useSourceThumbnail(item: Ref<FileBrowserItem>) {
  const url = ref<string | null>(null)
  let controller: AbortController | null = null
  function clear() { controller?.abort(); if (url.value) void cloudSources.release(url.value).catch(() => {}); url.value = null }
  watch(item, async value => {
    clear()
    if (!value.source?.preview || value.isDir) return
    const request = new AbortController(); controller = request
    try {
      const result = await cloudSources.stream(value.source, false, request.signal)
      if (request.signal.aborted) { void cloudSources.release(result).catch(() => {}); return }
      url.value = result
    } catch { /* Keep the standard file icon when a preview is unavailable. */ }
  }, { immediate: true })
  onUnmounted(clear)
  return url
}
