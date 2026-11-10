import { nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, watch, type Ref } from 'vue'
import { onBeforeRouteLeave, onBeforeRouteUpdate, useRoute, useRouter, type Router } from 'vue-router'

type Position = { page: number; files: number }
const visits = new WeakMap<Router, Map<string, Position>>()
const inCloud = (path: string) => path === '/dashboard/cloud' || path.startsWith('/dashboard/cloud/')

/** Folder positions belong to the current Cloud visit, never to persistent storage. */
export function useCloudScrollMemory(root: Ref<HTMLElement | null>, ready: () => boolean = () => true) {
  const route = useRoute(), router = useRouter()
  let positions = visits.get(router)
  if (!positions) {
    positions = new Map()
    visits.set(router, positions)
    router.afterEach((to, from, failure) => {
      if (!failure && inCloud(from.path) && !inCloud(to.path)) positions!.clear()
    })
  }
  const ownerPath = route.path
  let active = false, frame = 0, revision = 0, waiting = false
  const elements = () => ({
    page: root.value?.closest<HTMLElement>('.dashboard-scroll-panel'),
    files: root.value?.querySelector<HTMLElement>('.cloud-files-scroll'),
  })
  function stop() { revision++; waiting = false; cancelAnimationFrame(frame) }
  function save(key: string) {
    stop()
    const { page, files } = elements()
    positions!.set(key, { page: page?.scrollTop ?? 0, files: files?.scrollTop ?? 0 })
  }
  async function restore() {
    stop()
    if (!active || route.path !== ownerPath) return
    if (!ready()) { waiting = true; return }
    const token = revision, key = route.fullPath
    const target = positions!.get(key) ?? { page: 0, files: 0 }
    await nextTick()
    // Listings and out-in folder transitions can replace their scroll element
    // after route navigation. Reapply during settling; user input always wins.
    const deadline = performance.now() + 2000
    const apply = () => {
      if (token !== revision || !active || route.fullPath !== key) return
      const { page, files } = elements()
      if (page) page.scrollTop = target.page
      if (files) files.scrollTop = target.files
      if (performance.now() < deadline) frame = requestAnimationFrame(apply)
    }
    apply()
  }
  function activate() {
    active = true
    const panel = elements().page
    panel?.addEventListener('wheel', stop, { passive: true })
    panel?.addEventListener('touchstart', stop, { passive: true })
    panel?.addEventListener('pointerdown', stop, { passive: true })
    panel?.addEventListener('keydown', stop)
    void restore()
  }
  function deactivate() {
    active = false; stop()
    const panel = elements().page
    panel?.removeEventListener('wheel', stop)
    panel?.removeEventListener('touchstart', stop)
    panel?.removeEventListener('pointerdown', stop)
    panel?.removeEventListener('keydown', stop)
  }
  onBeforeRouteLeave((to, from) => { if (inCloud(to.path)) save(from.fullPath); else stop() })
  onBeforeRouteUpdate((_to, from) => save(from.fullPath))
  watch(() => route.fullPath, () => { if (active && route.path === ownerPath) void restore() }, { flush: 'post' })
  watch(ready, value => { if (value && waiting) void restore() }, { flush: 'post' })
  onMounted(activate)
  onActivated(activate)
  onDeactivated(deactivate)
  onBeforeUnmount(deactivate)
}
