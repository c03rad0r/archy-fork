<template>
  <!-- Desktop: subtle "frosted pill" link, sits at the top of the content flow
       (the style from the Networking Profits page, now shared globally). -->
  <span ref="stickyAnchor" :class="['detail-back-anchor hidden md:inline-flex', desktopMargin]">
  <Teleport to="body" :disabled="!pinnedStyle.position">
  <button v-if="isViewActive"
    ref="desktopButton"
    :style="pinnedStyle"
    type="button"
    @click="$emit('click')"
    :class="['detail-back-button hidden md:inline-flex items-center gap-2 px-3 py-1.5 rounded-md bg-white/5 hover:bg-white/10 text-white/70 hover:text-white text-sm transition-colors', { 'detail-back-scrolled': contentUnderHeader }]"
  >
    <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
      <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M15 19l-7-7 7-7" />
    </svg>
    {{ label }}
  </button>
  </Teleport>
  </span>

  <!-- Mobile: floating transparent button pinned 8px above the tab bar.
       Gated on the owning view being active: this is Teleported to <body>, so
       it lives outside the view's own subtree and KeepAlive deactivating the
       owner does NOT remove it — the button stayed pinned above the tab bar on
       every other screen. activated/deactivated propagate from the KeepAlive
       boundary down to this child, so the shared component can guard itself and
       every caller is fixed at once. -->
  <Teleport v-if="isViewActive" to="body">
    <button
      type="button"
      @click="$emit('click')"
      ref="mobileButton"
      class="md:hidden mobile-back-btn back-button-glass px-6 py-3 rounded-xl font-medium flex items-center justify-center gap-2"
    >
      <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
        <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M15 19l-7-7 7-7" />
      </svg>
      <span>{{ label }}</span>
    </button>
  </Teleport>
</template>

<script setup lang="ts">
import { ref, onMounted, onBeforeUnmount } from 'vue'
import { useStickyAppsHeader } from '@/composables/useStickyAppsHeader'
import { useViewActive } from '@/composables/useViewActive'
/**
 * Standard back button. Renders a transparent text link at the top on desktop
 * and a floating transparent "glass" pill pinned above the tab bar on mobile —
 * the pattern set by the Cloud detail pages (PeerFiles/CloudFolder).
 *
 * Presentational only: it emits `click`; the parent keeps its own navigation
 * logic (router.push / router.back / conditional goBack).
 */
const desktopButton = ref<HTMLElement | null>(null)
const mobileButton = ref<HTMLElement | null>(null)
const stickyAnchor = ref<HTMLElement | null>(null)
const { contentUnderHeader } = useStickyAppsHeader(stickyAnchor)
const pinnedStyle = ref<Record<string, string>>({})
let scroller: HTMLElement | null = null
let observer: ResizeObserver | undefined
function updatePosition() {
  if (scroller && mobileButton.value?.offsetHeight) scroller.style.setProperty('--detail-back-clearance', `${mobileButton.value.offsetHeight + 8}px`)
  const anchor = stickyAnchor.value
  if (!anchor || !scroller || props.inline || window.innerWidth < 768) { pinnedStyle.value = {}; return }
  if (!pinnedStyle.value.position && desktopButton.value) {
    anchor.style.width = `${desktopButton.value.offsetWidth}px`
    anchor.style.height = `${desktopButton.value.offsetHeight}px`
  }
  const rect = anchor.getBoundingClientRect()
  const top = scroller.getBoundingClientRect().top + parseFloat(getComputedStyle(scroller).paddingTop)
  pinnedStyle.value = scroller.scrollTop > 0 && rect.top < top - 1 ? { position: 'fixed', top: `${top}px`, left: `${rect.left}px`, zIndex: '35' } : {}
}
onMounted(() => {
  scroller = stickyAnchor.value?.closest('.dashboard-scroll-panel') ?? null
  scroller?.addEventListener('scroll', updatePosition, { passive: true })
  window.addEventListener('resize', updatePosition)
  observer = new ResizeObserver(updatePosition)
  if (scroller) observer.observe(scroller)
  if (mobileButton.value) observer.observe(mobileButton.value)
  updatePosition()
})
onBeforeUnmount(() => {
  scroller?.removeEventListener('scroll', updatePosition)
  window.removeEventListener('resize', updatePosition)
  observer?.disconnect()
})
const isViewActive = useViewActive()

const props = withDefaults(
  defineProps<{
    inline?: boolean
    label?: string
    /** Desktop bottom-margin utility (views vary between mb-4 and mb-6). */
    desktopMargin?: string
  }>(),
  { label: 'Back', desktopMargin: 'mb-4' }
)

defineEmits<{ (e: 'click'): void }>()
</script>

<style>
.detail-back-anchor { min-height: 2rem; vertical-align: middle; }
.detail-back-button { white-space: nowrap; transform: none !important; }
.detail-back-button.detail-back-scrolled { background: rgba(10, 10, 10, .95); }
</style>
