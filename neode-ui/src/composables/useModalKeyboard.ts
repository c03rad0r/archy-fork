/**
 * Modal keyboard navigation: Escape to close, Arrow keys to move between buttons.
 * Restores focus to the previously active element when closing via Escape.
 */

import { onMounted, onBeforeUnmount, watch, nextTick, ref, type Ref } from 'vue'

const FOCUSABLE = 'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])'

export interface UseModalKeyboardOptions {
  trapFocus?: boolean
  restoreFocusRef?: Ref<HTMLElement | null>
}

export function useModalKeyboard(
  containerRef: Ref<HTMLElement | null>,
  isOpen: Ref<boolean>,
  onClose: () => void,
  options?: UseModalKeyboardOptions
) {
  const restoreFocusRef = options?.restoreFocusRef ?? (options?.trapFocus ? ref<HTMLElement | null>(null) : undefined)

  async function focusOnOpen() {
    if (restoreFocusRef) restoreFocusRef.value = document.activeElement as HTMLElement | null
    await nextTick()
    if (isOpen.value && options?.trapFocus) getFocusables()[0]?.focus({ preventScroll: true })
  }
  watch(isOpen, (open) => {
    if (open) void focusOnOpen()
    else if (options?.trapFocus) restoreFocusRef?.value?.focus?.({ preventScroll: true })
  })
  function getFocusables(): HTMLElement[] {
    const el = containerRef.value
    if (!el) return []
    return Array.from(el.querySelectorAll<HTMLElement>(FOCUSABLE)).filter(
      (e) => e.offsetParent !== null
    )
  }

  function handleKeydown(e: KeyboardEvent) {
    if (!isOpen.value) return
    if ((e.target as HTMLElement | null)?.closest?.('[data-archipelago-terminal]')) return

    if (e.key === 'Escape') {
      restoreFocusRef?.value?.focus?.()
      onClose()
      e.preventDefault()
      e.stopPropagation()
      return
    }

    if (e.key === 'Tab' && options?.trapFocus) {
      const focusables = getFocusables()
      if (!focusables.length) { e.preventDefault(); return }
      const index = focusables.indexOf(document.activeElement as HTMLElement)
      if (index === -1 || (e.shiftKey ? index === 0 : index === focusables.length - 1)) {
        focusables[e.shiftKey ? focusables.length - 1 : 0]?.focus()
        e.preventDefault()
        e.stopPropagation()
      }
      return
    }

    if (['ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight'].includes(e.key)) {
      const focusables = getFocusables()
      if (focusables.length === 0) return

      const current = document.activeElement as HTMLElement | null
      const idx = current ? focusables.indexOf(current) : -1

      let nextIdx: number
      if (e.key === 'ArrowDown' || e.key === 'ArrowRight') {
        nextIdx = idx < focusables.length - 1 ? idx + 1 : 0
      } else {
        nextIdx = idx > 0 ? idx - 1 : focusables.length - 1
      }

      focusables[nextIdx]?.focus()
      e.preventDefault()
      e.stopPropagation()
    }
  }

  onMounted(() => {
    window.addEventListener('keydown', handleKeydown, true)
    if (isOpen.value) void focusOnOpen()
  })

  onBeforeUnmount(() => {
    window.removeEventListener('keydown', handleKeydown, true)
  })
}
