/** Nested horizontal controls own gestures that start inside them. */
export function shouldSuppressDashboardSwipe(target: EventTarget | null): boolean {
  return target instanceof Element &&
    target.closest('.app-icon-item, .mobile-category-strip, [data-no-parent-swipe]') !== null
}
