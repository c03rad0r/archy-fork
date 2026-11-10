import { sourceFile } from '@/api/source-files'
import { defineStore } from 'pinia'
import { computed, ref } from 'vue'
import { cloudSources, type ConfiguredSource, type SourceSetupIssue, type SourceItem } from '@/api/cloud-sources'

export const sourceAppName = (kind?: string) => kind === 'immich' ? 'Immich' : 'Nextcloud'
export const sourceItemKey = (item: SourceItem) => `${item.source.connection_id}:${item.upstream_id}`

export const useCloudSourcesStore = defineStore('cloudSources', () => {
  const setupIssues = ref<SourceSetupIssue[]>([])
  const sources = ref<ConfiguredSource[]>([])
  const filesBySource = ref<Record<string, SourceItem[]>>({})
  const errors = ref<Record<string, string>>({})
  const loading = ref(false), indexing = ref(false), error = ref('')
  const browsed = ref<Record<string, SourceItem>>({})
  function register(items: SourceItem[]) { for (const item of items) browsed.value[sourceFile(item).path] = item }
  function lookup(path: string) { return browsed.value[path] ?? files.value.find(item => sourceFile(item).path === path) }
  const files = computed(() => Object.values(filesBySource.value).flat())
  let generation = 0, controller: AbortController | null = null
  let pending: Promise<void> | null = null
  let loaded = false
  let inventoryReady: Promise<void> = Promise.resolve()
  let finishInventory = () => {}

  async function scan(source: ConfiguredSource, signal: AbortSignal, version: number) {
    if (!source.identity) return
    const id = source.connection_id, found = new Map<string, SourceItem>()
    const folders: string[][] = [[]], seen = new Set<string>()
    try {
      while (folders.length) {
        const folder = folders.shift()!, folderKey = JSON.stringify(folder)
        if (seen.has(folderKey)) continue
        seen.add(folderKey)
        let page: number | null = 1, revision: string | undefined
        const pages = new Set<number>()
        while (page !== null) {
          if (signal.aborted || version !== generation) return
          if (pages.has(page)) throw new Error('This app returned a repeated page. Refresh to try again.')
          pages.add(page)
          const result = await cloudSources.browse(id, folder, page, signal, revision)
          if (signal.aborted || version !== generation) return
          if (source.identity.kind === 'nextcloud') {
            if (revision && result.listing_revision !== revision) throw new Error('This folder changed while loading. Refresh to try again.')
            revision = result.listing_revision ?? undefined
          }
          for (const item of result.items) {
            if (item.directory) { if (item.locator) folders.push(item.locator) }
            else found.set(sourceItemKey(item), item)
          }
          filesBySource.value[id] = [...found.values()]
          if (found.size >= 5000 || seen.size >= 1000) throw new Error('Showing the first 5,000 files. Open this app’s folder to browse more.')
          page = result.next_page
        }
      }
    } catch (err) {
      if (!signal.aborted && version === generation) errors.value[id] = err instanceof Error ? err.message : 'Unable to load files.'
    }
  }

  function refresh(force = false): Promise<void> {
    if (pending && !force) return pending
    finishInventory()
    inventoryReady = new Promise(resolve => { finishInventory = resolve })
    const inventoryDone = finishInventory
    controller?.abort(); controller = new AbortController()
    const signal = controller.signal, version = ++generation
    loading.value = true; error.value = ''; indexing.value = false
    const work = (async () => {
      try {
        const result = await cloudSources.list(signal)
        if (signal.aborted || version !== generation) return
        setupIssues.value = result.setup_issues ?? []
        sources.value = [...result.sources].sort((a, b) => Number(a.identity?.kind === 'immich') - Number(b.identity?.kind === 'immich')); loaded = true
        const ids = new Set(result.sources.map(source => source.connection_id))
        filesBySource.value = Object.fromEntries(Object.entries(filesBySource.value).filter(([id]) => ids.has(id)))
        for (const [path, item] of Object.entries(browsed.value)) if (!ids.has(item.source.connection_id)) delete browsed.value[path]
        errors.value = {}; loading.value = false; indexing.value = true
        inventoryDone()
        // One request per source at a time; cap sources too so libraries don't
        // consume the browser's entire request pool.
        let cursor = 0
        async function worker() {
          while (cursor < result.sources.length && !signal.aborted) await scan(result.sources[cursor++]!, signal, version)
        }
        await Promise.all([worker(), worker()])
      } catch (err) {
        if (!signal.aborted && version === generation) error.value = err instanceof Error ? err.message : 'Unable to load connected apps.'
      } finally {
        inventoryDone()
        if (version === generation) { loading.value = false; indexing.value = false; pending = null }
      }
    })()
    pending = work
    return work
  }
  function ensureLoaded() {
    if (loaded) return Promise.resolve()
    void refresh()
    return inventoryReady
  }
  function remove(id: string) {
    finishInventory()
    controller?.abort(); generation++; pending = null; loading.value = false; indexing.value = false
    sources.value = sources.value.filter(source => source.connection_id !== id)
    for (const [path, item] of Object.entries(browsed.value)) if (item.source.connection_id === id) delete browsed.value[path]
    delete filesBySource.value[id]; delete errors.value[id]
  }
  function forget(item: SourceItem) {
    const key = sourceItemKey(item)
    for (const [path, entry] of Object.entries(browsed.value)) if (sourceItemKey(entry) === key) delete browsed.value[path]
    const id = item.source.connection_id
    filesBySource.value[id] = (filesBySource.value[id] ?? []).filter(entry => sourceItemKey(entry) !== key)
  }
  function reset() {
    finishInventory()
    controller?.abort(); generation++; pending = null; loaded = false
    setupIssues.value = []; browsed.value = {}; sources.value = []; filesBySource.value = {}; errors.value = {}; error.value = ''; loading.value = false; indexing.value = false
  }
  return { register, lookup, forget, setupIssues, sources, files, filesBySource, errors, loading, indexing, error, refresh, ensureLoaded, remove, reset }
})
