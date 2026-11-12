import { rememberRecentFile } from '@/composables/useRecentFiles'
import { cloudSources } from '@/api/cloud-sources'
import { sourceFile, sourceRoot } from '@/api/source-files'
import { useCloudSourcesStore, sourceAppName } from './cloudSources'
import { ref, computed } from 'vue'
import { UploadCancelled } from '@/api/resumable-upload'
import { defineStore } from 'pinia'
import { fileBrowserClient, type FileBrowserItem } from '@/api/filebrowser-client'

export const useCloudStore = defineStore('cloud', () => {
  const currentPath = ref('/')
  const items = ref<FileBrowserItem[]>([])
  const uploadAllowed = ref(false)
  const loading = ref(false)
  const error = ref<string | null>(null)
  const authenticated = ref(false)
  const upload = ref<{ active: boolean; paused: boolean; filename: string; destination: string; originRoute: string; sent: number; total: number; completed: number; count: number; error: string | null; cancelled: boolean; saveUncertain: boolean } | null>(null)
  let uploadController: AbortController | null = null
  function cancelUpload() { uploadController?.abort() }
  function dismissUpload() { if (!upload.value?.active) upload.value = null }
  async function uploadFiles(files: File[], originRoute = '') {
    if (!files.length || upload.value?.active) return
    const destination = currentPath.value
    const controller = new AbortController()
    uploadController = controller
    const task = { active: true, paused: false, filename: files[0]!.name, destination, originRoute, sent: 0, total: files.reduce((n, f) => n + f.size, 0), completed: 0, count: files.length, error: null as string | null, cancelled: false, saveUncertain: false }
    upload.value = task
    let completedBytes = 0
    try {
      for (const file of files) {
        if (controller.signal.aborted) throw new DOMException('Upload cancelled', 'AbortError')
        upload.value.filename = file.name
        if (destination.startsWith('/@sources/')) await cloudSources.upload(destination, file, controller.signal, sent => { if (upload.value?.active) upload.value.sent = completedBytes + sent })
        else await fileBrowserClient.upload(destination, file, { resumable: true, signal: controller.signal, onPaused: (paused) => { if (upload.value?.active) upload.value.paused = paused }, onProgress: (sent) => {
          if (upload.value?.active) upload.value.sent = completedBytes + sent
        } })
        completedBytes += file.size
        upload.value.sent = completedBytes
        upload.value.completed++
      }
    } catch (error) {
      upload.value.cancelled = controller.signal.aborted
      if (error instanceof UploadCancelled) {
        if (error.saveOutcome === 'confirmed') upload.value.completed++
        upload.value.saveUncertain = error.saveOutcome === 'uncertain'
      }
      if (!upload.value.cancelled) upload.value.error = error instanceof Error ? error.message : 'Upload failed'
    } finally {
      upload.value.active = false
      uploadController = null
      // Navigation must never redirect subsequent files into the new folder.
      pathCache.delete(destination)
      if (destination.startsWith('/@sources/')) void useCloudSourcesStore().refresh(true)
      if (currentPath.value === destination) await refresh()
    }
  }

  // Per-path listing cache: re-entering a folder paints the last listing
  // immediately (no spinner) while the fresh listing loads behind it.
  const pathCache = new Map<string, FileBrowserItem[]>()
  // Last-wins guard for overlapping navigations (fast folder hopping).
  let navSeq = 0
  let navigationController: AbortController | null = null

  const breadcrumbs = computed(() => {
    const parts = currentPath.value.split('/').filter(Boolean)
    if (parts[0] === '@sources' && parts[1]) {
      const id = decodeURIComponent(parts[1]), root = sourceRoot(id)
      const source = useCloudSourcesStore().sources.find(source => source.connection_id === id)
      const crumbs = [{ name: `${sourceAppName(source?.identity?.kind)} Files`, path: root }]
      let path = root
      for (const part of parts.slice(2)) { path += '/' + part; crumbs.push({ name: decodeURIComponent(part), path }) }
      return crumbs
    }
    const crumbs = [{ name: 'Home', path: '/' }]
    let path = ''
    for (const part of parts) {
      path += `/${part}`
      crumbs.push({ name: part, path })
    }
    return crumbs
  })

  const sortedItems = computed(() => {
    const dirs = items.value.filter((i) => i.isDir)
    const files = items.value.filter((i) => !i.isDir)
    dirs.sort((a, b) => a.name.localeCompare(b.name))
    files.sort((a, b) => a.name.localeCompare(b.name))
    return [...dirs, ...files]
  })

  async function init(): Promise<boolean> {
    if (authenticated.value) return true
    const ok = await fileBrowserClient.login()
    authenticated.value = ok
    return ok
  }

  async function navigate(path: string): Promise<void> {
    const seq = ++navSeq
    navigationController?.abort()
    navigationController = new AbortController()
    const { signal } = navigationController
    uploadAllowed.value = !path.startsWith('/@sources/')
    const apply = (p: string, result: FileBrowserItem[]) => {
      if (seq !== navSeq) return // a newer navigation superseded this one
      pathCache.delete(p)
      pathCache.set(p, result)
      if (pathCache.size > 50) pathCache.delete(pathCache.keys().next().value!)
      items.value = result
      currentPath.value = p
    }
    // Stale-while-revalidate: show the cached listing for this path
    // immediately (no spinner), then refresh it underneath.
    const cached = pathCache.get(path)
    loading.value = true
    if (cached) {
      pathCache.delete(path)
      pathCache.set(path, cached)
      items.value = cached
      currentPath.value = path
    } else {
      items.value = []
      currentPath.value = path
    }
    error.value = null
    let invalidListing = false
    try {
      if (path.startsWith('/@sources/')) {
        const [, , encodedId, ...segments] = path.split('/')
        const id = decodeURIComponent(encodedId!), sourceStore = useCloudSourcesStore()
        await sourceStore.ensureLoaded()
        if (signal.aborted) return
        if (!sourceStore.sources.some(source => source.connection_id === id)) throw new Error('This app is disconnected.')
        const resultItems: FileBrowserItem[] = []
        let page: number | null = 1, revision: string | undefined
        const pages = new Set<number>()
        while (page !== null && seq === navSeq) {
          if (pages.has(page)) throw new Error('Repeated page from app. Refresh to try again.')
          pages.add(page)
          const result = await cloudSources.browse(id, segments.map(decodeURIComponent), page, signal, revision)
          if (seq !== navSeq) return
          if (revision && result.listing_revision !== revision) {
            invalidListing = true
            throw new Error('This folder changed. Refresh to try again.')
          }
          revision = result.listing_revision ?? undefined
          uploadAllowed.value = result.upload === true
          sourceStore.register(result.items); resultItems.push(...result.items.map(sourceFile))
          // Immich libraries can span many pages. Show each completed page so
          // a later page failure cannot turn already loaded files into an
          // apparently empty connected app.
          loading.value = false
          page = result.next_page
          // Render the first page while the remaining pages arrive. Only
          // complete listings enter the cache; interrupted scans stay partial.
          items.value = [...resultItems]
          currentPath.value = path
        }
        apply(path, resultItems)
        return
      }
      if (signal.aborted) return
      if (!authenticated.value) {
        const ok = await init()
        if (signal.aborted) return
        if (!ok) {
          error.value = 'Failed to authenticate with File Browser'
          return
        }
      }
      try {
        apply(path, await fileBrowserClient.listDirectory(path, signal))
      } catch (failure) {
        // Preserve first-use provisioning of the built-in categories, but
        // only after an actual 404. A timeout or auth error must never cause
        // writes, retries, or a confusing redirect to the root folder.
        const missingCategory = failure instanceof Error && 'status' in failure
          && failure.status === 404 && ['/Photos', '/Music', '/Documents'].includes(path)
        if (!missingCategory || signal.aborted) throw failure
        await fileBrowserClient.createFolder('/', path.slice(1))
        if (!signal.aborted) apply(path, await fileBrowserClient.listDirectory(path, signal))
      }
    } catch (e) {
      // Keep showing the cached listing on a failed revalidate.
      if (seq !== navSeq) return
      if (invalidListing) {
        items.value = []
        pathCache.delete(path)
        error.value = e instanceof Error ? e.message : 'This folder changed. Refresh to try again.'
        return
      }
      // The Cloud home screen may already have indexed this Immich library.
      // Use those verified results when a fresh root-page request fails.
      if (path.startsWith('/@sources/') && !items.value.length) {
        const [, , encodedId, ...segments] = path.split('/')
        if (!segments.length) {
          const sourceStore = useCloudSourcesStore()
          const id = decodeURIComponent(encodedId!)
          const isImmich = sourceStore.sources.some(source => source.connection_id === id && source.identity?.kind === 'immich')
          const indexed = isImmich ? sourceStore.filesBySource[id] ?? [] : []
          if (indexed.length) apply(path, indexed.map(sourceFile))
        }
      }
      const loadedSourceFiles = path.startsWith('/@sources/') && currentPath.value === path && items.value.length > 0
      if (path.startsWith('/@sources/') && !loadedSourceFiles) { items.value = []; pathCache.delete(path) }
      if ((!cached || path.startsWith('/@sources/')) && !loadedSourceFiles) error.value = e instanceof Error ? e.message : 'Failed to load files'
    } finally {
      if (seq === navSeq) loading.value = false
    }
  }

  async function refresh(): Promise<void> {
    await navigate(currentPath.value)
  }

  async function uploadFile(file: File): Promise<void> {
    if (currentPath.value.startsWith('/@sources/')) await cloudSources.upload(currentPath.value, file)
    else await fileBrowserClient.upload(currentPath.value, file)
    await refresh()
  }

  async function deleteItem(path: string): Promise<void> {
    if (path.startsWith('/@sources/')) {
      const store = useCloudSourcesStore(), item = store.lookup(path)
      if (!item?.deletable) throw new Error('This file cannot be deleted. Refresh the folder to check permissions.')
      await cloudSources.delete(item)
      store.forget(item)
      pathCache.clear()
      void store.refresh(true)
    } else await fileBrowserClient.deleteItem(path)
    await refresh()
  }

  function downloadUrl(path: string): string {
    return fileBrowserClient.downloadUrl(path)
  }

  async function fetchBlobUrl(path: string): Promise<string> {
    if (path.startsWith('/@sources/')) return streamUrl(path)
    return fileBrowserClient.fetchBlobUrl(path)
  }

  async function streamUrl(path: string): Promise<string> {
    if (path.startsWith('/@sources/')) {
      const item = useCloudSourcesStore().lookup(path)
      if (!item) throw new Error('This app is disconnected or the file is no longer available.')
      return cloudSources.stream(item, false)
    }
    return fileBrowserClient.streamUrl(path)
  }

  async function downloadFile(path: string, signal?: AbortSignal): Promise<void> {
    if (path.startsWith('/@sources/')) {
      const item = useCloudSourcesStore().lookup(path)
      if (!item) throw new Error('This app is disconnected or the file is no longer available.')
      const url = await cloudSources.stream(item, true, signal)
      if (signal?.aborted) { void cloudSources.release(url); return }
      const anchor = document.createElement('a'); anchor.href = url; anchor.download = item.name
      document.body.append(anchor); anchor.click(); anchor.remove(); rememberRecentFile(sourceFile(item), 'downloaded'); return
    }
    await fileBrowserClient.downloadFile(path, signal)
    const item = items.value.find(item => item.path === path)
    if (item && !signal?.aborted) rememberRecentFile(item, 'downloaded')
  }

  function reset(): void {
    navSeq++
    navigationController?.abort()
    authenticated.value = false
    uploadController?.abort()
    currentPath.value = '/'
    items.value = []
    loading.value = false
    error.value = null
    pathCache.clear()
  }

  return {
    uploadAllowed, upload, uploadFiles, cancelUpload, dismissUpload,
    currentPath,
    items,
    loading,
    error,
    authenticated,
    breadcrumbs,
    sortedItems,
    init,
    navigate,
    refresh,
    uploadFile,
    deleteItem,
    downloadUrl,
    fetchBlobUrl,
    streamUrl,
    downloadFile,
    reset,
  }
})
