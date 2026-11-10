import type { ObjectDirective } from 'vue'

// Fade only the edges with more content beyond them, matching Cloud's 18px fade.
const cleanups = new WeakMap<HTMLElement, () => void>()
export const vScrollFade: ObjectDirective<HTMLElement> = {
  mounted(el) {
    const update = () => {
      const top = Math.min(18, Math.max(0, el.scrollTop))
      const bottom = Math.min(18, Math.max(0, el.scrollHeight - el.clientHeight - el.scrollTop))
      const mask = `linear-gradient(to bottom, transparent, black ${top}px, black calc(100% - ${bottom}px), transparent)`
      el.style.maskImage = mask
      el.style.webkitMaskImage = mask
    }
    const resize = new ResizeObserver(update)
    const observe = () => {
      resize.disconnect()
      resize.observe(el)
      for (const child of el.children) resize.observe(child)
      update()
    }
    const mutation = new MutationObserver(observe)
    mutation.observe(el, { childList: true, subtree: true, characterData: true })
    el.addEventListener('scroll', update, { passive: true })
    observe()
    cleanups.set(el, () => { resize.disconnect(); mutation.disconnect(); el.removeEventListener('scroll', update) })
  },
  unmounted(el) { cleanups.get(el)?.(); cleanups.delete(el) },
}
