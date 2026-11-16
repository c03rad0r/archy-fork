<template>
  <Teleport to="body">
    <Transition name="fade">
      <div
        v-if="showInstallPrompt"
        class="fixed bottom-4 left-4 right-4 md:left-auto md:right-6 md:bottom-6 md:max-w-sm z-[9998]"
      >
        <div class="glass-card p-4 flex items-center gap-4 shadow-xl">
          <img
            src="/assets/icon/pwa-192x192-v2.png"
            alt="Archipelago"
            class="w-14 h-14 rounded-xl shrink-0"
          />
          <div class="flex-1 min-w-0">
            <p class="text-white font-medium">Install Archipelago</p>
            <p class="text-white/70 text-sm">Add to your home screen for quick access</p>
          </div>
          <div class="flex gap-2 shrink-0">
            <button
              @click="dismiss"
              class="px-3 py-2 text-sm text-white/70 hover:text-white transition-colors"
            >
              Not now
            </button>
            <button
              @click="install"
              class="px-4 py-2 glass-button glass-button-sm rounded-lg text-sm font-medium"
            >
              Install
            </button>
          </div>
        </div>
      </div>
    </Transition>
  </Teleport>
</template>

<script setup lang="ts">
import { ref, onMounted, onBeforeUnmount } from 'vue'

const showInstallPrompt = ref(false)
let deferredPrompt: { prompt: () => Promise<{ outcome: string }> } | null = null
const DISMISS_KEY = 'archipelago_pwa_install_dismissed'

function isKiosk() {
  return localStorage.getItem('kiosk') === 'true'
    || window.location.pathname === '/kiosk'
    || new URLSearchParams(window.location.search).has('kiosk')
    || document.documentElement.classList.contains('kiosk-mode')
}

function beforeInstallPrompt(e: Event) {
  // Cancel Chromium's default prompt as well as our own kiosk UI. Check at
  // event time: the initial /kiosk redirect may persist the marker after mount.
  e.preventDefault()
  if (isKiosk() || sessionStorage.getItem(DISMISS_KEY) === '1'
    || window.matchMedia('(display-mode: standalone)').matches
    || (window.navigator as Navigator & { standalone?: boolean }).standalone) return
  deferredPrompt = e as unknown as { prompt: () => Promise<{ outcome: string }> }
  showInstallPrompt.value = true
}

onMounted(() => window.addEventListener('beforeinstallprompt', beforeInstallPrompt))
onBeforeUnmount(() => window.removeEventListener('beforeinstallprompt', beforeInstallPrompt))

function dismiss() {
  showInstallPrompt.value = false
  sessionStorage.setItem(DISMISS_KEY, '1')
}

async function install() {
  if (!deferredPrompt) return
  const result = await deferredPrompt.prompt()
  const outcome = result?.outcome ?? 'dismissed'
  showInstallPrompt.value = false
  deferredPrompt = null
  if (outcome === 'accepted') {
    sessionStorage.removeItem(DISMISS_KEY)
  }
}
</script>

<style scoped>
.fade-enter-active,
.fade-leave-active {
  transition: opacity 0.2s ease;
}
.fade-enter-from,
.fade-leave-to {
  opacity: 0;
}
</style>
