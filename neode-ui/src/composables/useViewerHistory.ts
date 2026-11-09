let viewerSequence = 0
let pendingBack: Promise<void> | null = null

function goBack(): Promise<void> {
  if (pendingBack) return pendingBack
  const navigation = new Promise<void>(resolve => {
    const done = () => { window.removeEventListener('popstate', done); resolve() }
    window.addEventListener('popstate', done, { once: true })
    try { window.history.back() } catch { done() }
  })
  pendingBack = navigation.finally(() => { pendingBack = null })
  return pendingBack
}

/** Same-URL history entry lets browser Back and Companion WebView Back dismiss the modal. */
export function useViewerHistory(onBack: () => void) {
  let token: string | null = null
  let generation = 0
  let releasing: Promise<void> | null = null
  function popped() {
    if (token && window.history.state?.archyFileViewer !== token) {
      token = null
      ++generation
      window.removeEventListener('popstate', popped)
      onBack()
    }
  }
  async function acquire() {
    if (token) return
    const scope = ++generation
    // All instances share the pending navigation. A new modal must not push its
    // entry or listen for Back until an older modal's delayed Back has arrived.
    if (pendingBack) await pendingBack
    if (scope !== generation) return
    token = `${Date.now()}-${++viewerSequence}`
    const state = window.history.state ?? {}
    // Preserve Vue Router's route/scroll data and position accounting.
    window.history.pushState({ ...state, position: typeof state.position === 'number' ? state.position + 1 : state.position, archyFileViewer: token }, '', window.location.href)
    window.addEventListener('popstate', popped)
  }
  function release(): Promise<void> {
    ++generation // Also cancels an acquire waiting on another viewer's Back.
    if (releasing) return releasing
    const ownEntry = token && window.history.state?.archyFileViewer === token
    token = null
    window.removeEventListener('popstate', popped)
    if (!ownEntry) return Promise.resolve()
    // Backgrounded WebViews can delay popstate arbitrarily. Elapsed time is
    // never evidence that navigation finished, so there is no timeout close.
    releasing = goBack().finally(() => { releasing = null })
    return releasing
  }
  return { acquire, release }
}
