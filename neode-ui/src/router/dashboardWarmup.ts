import { loadRouteLocation, type Router } from 'vue-router'

/** Load code only, never mount pages or fetch their authenticated data.
 * Sequential warmup avoids competing with the current page for all connections.
 * Failed imports remain retryable by ordinary navigation.
 */
export function scheduleDashboardWarmup(router: Router, paths: string[]): () => void {
  let stopped = false
  let timer: ReturnType<typeof setTimeout>
  const queue = [...new Set(paths)]
  async function next() {
    if (stopped) return
    const connection = (navigator as Navigator & { connection?: { saveData?: boolean; effectiveType?: string } }).connection
    if (connection?.saveData || ['slow-2g', '2g'].includes(connection?.effectiveType ?? '')) return
    if (document.visibilityState === 'hidden' || !navigator.onLine) {
      timer = setTimeout(next, 3000)
      return
    }
    const path = queue.shift()
    if (!path) return
    if (path !== router.currentRoute.value.path) {
      try { await loadRouteLocation(router.resolve(path)) } catch { /* navigation owns error reporting */ }
    }
    if (!stopped) timer = setTimeout(next, 1500)
  }
  timer = setTimeout(next, 3000)
  return () => { stopped = true; clearTimeout(timer) }
}
