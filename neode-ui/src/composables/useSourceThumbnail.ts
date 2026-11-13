import { ref, watch, onUnmounted, type Ref } from 'vue'
import { cloudSources } from '@/api/cloud-sources'
import type { FileBrowserItem } from '@/api/filebrowser-client'
export function useSourceThumbnail(item: Ref<FileBrowserItem>, host?: Ref<HTMLElement | null>) {
  const url = ref<string | null>(null)
  const visible = ref(!host)
  let controller: AbortController | null = null
  function clear() { controller?.abort(); controller = null; if (url.value) void cloudSources.release(url.value).catch(() => {}); url.value = null }
  watch([item, visible], async ([value, inView]) => {
    clear()
    if (!inView || !value.source?.preview || value.isDir) return
    const request = new AbortController(); controller = request
    try {
      const result = await cloudSources.stream(value.source, false, request.signal)
      if (request.signal.aborted) { void cloudSources.release(result).catch(() => {}); return }
      url.value = result
    } catch { /* Keep the standard file icon when a preview is unavailable. */ }
  }, { immediate: true })
  if (host) watch(host, (element, _, onCleanup) => {
    if (!element) { visible.value = false; return }
    if (typeof IntersectionObserver === 'undefined') { visible.value = true; return }
    const observer = new IntersectionObserver(entries => { visible.value = entries.some(entry => entry.isIntersecting) }, { rootMargin: '300px' })
    observer.observe(element)
    onCleanup(() => { observer.disconnect(); visible.value = false })
  }, { immediate: true })
  onUnmounted(clear)
  return url
}
