import { onBeforeUnmount, ref } from 'vue'
import { isNavigationFailure, NavigationFailureType, type Router } from 'vue-router'

/** Acknowledge a tap while the router waits for a lazy route's code. */
export function usePendingNavigation(router: Router) {
  const pendingPath = ref<string | null>(null)
  const removeBefore = router.beforeEach(to => { pendingPath.value = to.fullPath })
  const removeAfter = router.afterEach((to, _from, failure) => {
    // An earlier navigation cancelled by a newer tap must not clear its state.
    if (isNavigationFailure(failure, NavigationFailureType.cancelled)) return
    if (pendingPath.value === to.fullPath) pendingPath.value = null
  })
  const removeError = router.onError((_error, to) => {
    if (pendingPath.value === to.fullPath) pendingPath.value = null
  })
  onBeforeUnmount(() => { removeBefore(); removeAfter(); removeError() })
  return pendingPath
}
