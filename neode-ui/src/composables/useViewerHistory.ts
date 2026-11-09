let viewerSequence = 0

/** Same-URL history entry lets browser Back and Companion WebView Back dismiss the modal. */
export function useViewerHistory(onBack: () => void) {
  let token: string | null = null
  let releasing: Promise<void> | null = null
  function popped() {
    if (token && window.history.state?.archyFileViewer !== token) {
      token = null
      window.removeEventListener('popstate', popped)
      onBack()
    }
  }
  function acquire() {
    if (token) return
    token = `${Date.now()}-${++viewerSequence}`
    const state = window.history.state ?? {}
    // Preserve Vue Router's route/scroll data and position accounting.
    window.history.pushState({ ...state, position: typeof state.position === 'number' ? state.position + 1 : state.position, archyFileViewer: token }, '', window.location.href)
    window.addEventListener('popstate', popped)
  }
  function release(): Promise<void> {
    if (releasing) return releasing
    const ownEntry = token && window.history.state?.archyFileViewer === token
    token = null
    window.removeEventListener('popstate', popped)
    if (!ownEntry) return Promise.resolve()
    releasing = new Promise<void>(resolve => {
      // Wait before emitting close, so a rapid re-open cannot consume the old Back event.
      const done = () => { clearTimeout(timer); window.removeEventListener('popstate', done); resolve() }
      const timer = setTimeout(done, 250)
      window.addEventListener('popstate', done, { once: true })
      window.history.back()
    }).finally(() => { releasing = null })
    return releasing
  }
  return { acquire, release }
}
