/** Native integration reuses the dashboard runtime and storage origin. */
let native = false
let pendingRoot: HTMLElement | null = null
export function enableNativeUI() { native = true }
export function isNativeUI() { return native }
export function isEmbeddedUI() {
  return native || !!(window as unknown as Record<string, unknown>).__AIUI_EMBEDDED__
}
export function uiRoot(): HTMLElement {
  if (!native) return document.documentElement
  return document.querySelector<HTMLElement>('.aiui-native') ?? (pendingRoot ??= document.createElement('div'))
}
export function uiTeleportTarget() { return native ? '.aiui-native' : 'body' }
export function assetBase() { return native ? '/aiui/' : (import.meta.env.BASE_URL || '/') }
