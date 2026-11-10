import { watch, onBeforeUnmount, ref, type Ref } from 'vue'

/** Darken individual controls only when content reaches the pinned header. */
export function useStickyAppsHeader(header: Ref<HTMLElement | null>) {
  const contentUnderHeader = ref(false)
  let scroller: HTMLElement | null = null
  let observer: ResizeObserver | undefined
  function update() {
    if (!header.value || !scroller) return
    contentUnderHeader.value = scroller.scrollTop > 0 &&
      header.value.getBoundingClientRect().top <= scroller.getBoundingClientRect().top + parseFloat(getComputedStyle(scroller).paddingTop) + 1
  }
  watch(header, () => {
    scroller?.removeEventListener('scroll', update)
    observer?.disconnect()
    contentUnderHeader.value = false
    scroller = header.value?.parentElement ?? null
    while (scroller && !/auto|scroll/.test(getComputedStyle(scroller).overflowY)) {
      scroller = scroller.parentElement
    }
    scroller?.addEventListener('scroll', update, { passive: true })
    observer = new ResizeObserver(update)
    if (header.value) observer.observe(header.value)
    update()
  }, { flush: 'post', immediate: true })
  onBeforeUnmount(() => {
    scroller?.removeEventListener('scroll', update)
    observer?.disconnect()
  })
  return { contentUnderHeader }
}
