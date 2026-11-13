import { nextTick, onBeforeUnmount } from 'vue'
import { useRouter, type RouteLocationNormalizedLoaded } from 'vue-router'
import { navigationTabForRoute } from './useRouteTransitions'

type Route = Pick<RouteLocationNormalizedLoaded, 'path' | 'query' | 'hash'>

// Keep only scroll coordinates in memory. Search terms and other query values
// must not become durable navigation state.
function positionKey(route: Route): string {
  const queryKey = route.path === '/dashboard/settings' || route.path === '/dashboard/apps'
    ? 'tab'
    : route.path === '/dashboard/marketplace' || route.path === '/dashboard/discover'
      ? 'category'
      : null
  const value = queryKey && route.query[queryKey]
  const category = typeof value === 'string' ? `?${queryKey}=${encodeURIComponent(value)}` : ''
  const anchor = route.path === '/dashboard/settings' && route.hash.startsWith('#settings-') ? route.hash : ''
  return `${route.path}${category}${anchor}`
}

const inDashboard = (path: string) => path === '/dashboard' || path.startsWith('/dashboard/')
const inCloud = (path: string) => path === '/dashboard/cloud' || path.startsWith('/dashboard/cloud/')

function scrollPanel(path: string): HTMLElement | null {
  for (const wrapper of document.querySelectorAll<HTMLElement>('.view-wrapper[data-dashboard-route]')) {
    if (wrapper.dataset.dashboardRoute === path) return wrapper.querySelector<HTMLElement>('.dashboard-scroll-panel')
  }
  return null
}

/** Restore list/detail scroll within a tab; start at top after a top-level tab switch. */
export function useDashboardScrollMemory() {
  const router = useRouter()
  const positions = new Map<string, number>()
  let revision = 0
  let frame = 0
  let removeInputListeners: (() => void) | null = null

  function stopRestore() {
    revision++
    cancelAnimationFrame(frame)
    removeInputListeners?.()
    removeInputListeners = null
  }

  function remember(key: string, top: number) {
    positions.delete(key)
    positions.set(key, top)
    // Route IDs are used only for this visit; never retain an unbounded item list.
    if (positions.size > 32) positions.delete(positions.keys().next().value!)
  }

  async function restore(route: Route, top: number) {
    stopRestore()
    const current = revision
    const deadline = performance.now() + (top ? 2000 : 500)
    await nextTick()
    function apply() {
      if (current !== revision) return
      const panel = scrollPanel(route.path)
      if (panel) {
        if (!removeInputListeners) {
          const events = ['wheel', 'touchstart', 'pointerdown', 'keydown'] as const
          for (const event of events) panel.addEventListener(event, stopRestore, { passive: true })
          removeInputListeners = () => {
            for (const event of events) panel.removeEventListener(event, stopRestore)
          }
        }
        panel.scrollTop = top
      }
      if (performance.now() < deadline) frame = requestAnimationFrame(apply)
      else { removeInputListeners?.(); removeInputListeners = null }
    }
    apply()
  }

  const removeBefore = router.beforeEach((to, from) => {
    stopRestore()
    if (!inDashboard(from.path) || !inDashboard(to.path)) return
    if (navigationTabForRoute(from.path) !== navigationTabForRoute(to.path)) return
    if (inCloud(from.path) && inCloud(to.path)) return // Cloud owns its folder scroll memory.
    const panel = scrollPanel(from.path)
    if (panel) remember(positionKey(from), panel.scrollTop)
  })
  const removeAfter = router.afterEach((to, from, failure) => {
    if (failure) return
    if (!inDashboard(to.path)) { positions.clear(); stopRestore(); return }
    const sameTab = inDashboard(from.path) && navigationTabForRoute(from.path) === navigationTabForRoute(to.path)
    if (!sameTab) positions.clear()
    if (sameTab && inCloud(from.path) && inCloud(to.path)) return
    // Settings search owns its anchor scroll and keyboard focus after navigation.
    if (to.path === '/dashboard/settings' && to.hash.startsWith('#settings-')) return
    void restore(to, sameTab ? positions.get(positionKey(to)) ?? 0 : 0)
  })
  onBeforeUnmount(() => {
    removeBefore()
    removeAfter()
    stopRestore()
    positions.clear()
  })
}
