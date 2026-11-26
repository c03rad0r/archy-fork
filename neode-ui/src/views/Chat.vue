<template>
  <div class="chat-fullscreen">
    <!-- Close button + connection indicator (desktop: top-right pill) -->
    <div class="chat-mode-pill hidden md:flex">
      <button class="chat-close-btn" :aria-label="t('chat.closeAssistant')" @click="closeChat">
        <svg class="w-4 h-4" aria-hidden="true" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M6 18L18 6M6 6l12 12" />
        </svg>
        <span class="text-xs font-medium">{{ t('chat.close') }}</span>
      </button>
      <div
        v-if="aiuiConnected"
        class="w-2 h-2 rounded-full bg-green-400 ml-2 shadow-[0_0_6px_rgba(74,222,128,0.5)]"
        :title="t('chat.aiuiConnected')"
      />
    </div>

    <AIConnectionModal ref="connectionSetup" :show="showConnectionSetup" @close="showConnectionSetup = false" @configured="providerConfigured" />

    <!-- Loading indicator while native assistant loads. pointer-events:none on the
         wrapper (see <style>) so this never blocks clicks reaching the
         native assistant underneath even while shown; the bounded timeout below
         (see aiuiLoadTimedOut) additionally guarantees it disappears
         outright regardless of backend/handshake state, so it can never
         wedge the UI permanently. -->
    <Transition name="fade">
      <div v-if="!aiuiConnected && !aiuiLoadTimedOut" class="chat-loading" role="status" aria-live="polite">
        <div class="glass-card p-8 flex flex-col items-center gap-4">
          <div class="chat-loading-spinner" aria-hidden="true" />
          <p class="text-sm text-white/60">{{ t('chat.loadingAssistant') }}</p>
        </div>
      </div>
    </Transition>

    <div class="chat-native chat-iframe-mobile" data-testid="native-assistant">
      <NativeAIUI />
    </div>

    <!-- The normal confirmation flow uses node-authored descriptions.
         Native AIUI shares dashboard trust; generated content stays sandboxed.
         Keep consent chrome outside content surfaces and above their previews. -->
    <ToolConfirmModal
      :show="!!toolConfirm"
      :description="toolConfirm?.description ?? ''"
      @approve="resolveToolConfirm(true)"
      @deny="resolveToolConfirm(false)"
      @dismiss="dismissToolConfirm"
    />

    <!-- A tool the operator asked for was blocked by an ungranted
         category. Trusted chrome, and Teleported to body for the same
         reason ToolConfirmModal is: a transformed ancestor would trap
         position:fixed. This only OFFERS the settings screen — it never
         changes a grant itself, so no typed assistant request
         can widen permissions. -->
    <Teleport to="body">
      <Transition name="fade">
        <div v-if="permissionNeeded.length" class="chat-permission-offer" role="status">
          <p class="text-sm text-white/85">
            {{ t('chat.permissionNeeded', { categories: permissionNeededLabels }) }}
          </p>
          <div class="flex items-center gap-2 shrink-0">
            <button class="chat-permission-btn" @click="openAISettings">
              {{ t('chat.openAISettings') }}
            </button>
            <button
              class="chat-permission-dismiss"
              :aria-label="t('common.dismiss')"
              @click="permissionNeeded = []"
            >
              <svg class="w-4 h-4" aria-hidden="true" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M6 18L18 6M6 6l12 12" />
              </svg>
            </button>
          </div>
        </div>
      </Transition>
    </Teleport>

  </div>
</template>

<script setup lang="ts">
import { defineAsyncComponent, ref, computed, onActivated, onBeforeUnmount, onDeactivated, onMounted, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { ContextBroker } from '@/services/contextBroker'
import ToolConfirmModal from '@/components/ToolConfirmModal.vue'
import AIConnectionModal from '@/components/AIConnectionModal.vue'
import { AI_PERMISSION_CATEGORIES } from '@/stores/aiPermissions'
import { IS_DEMO } from '@/composables/useDemoIntro'

import { enableNativeUI } from '@aiui/app/runtime'
import { archyBridge } from '@aiui/app/services/archyBridge'
import type { NativeRequest } from '@aiui/core/types/nativeBridge'

// Configure before lazy module evaluation; no second app, router or Pinia.
enableNativeUI()
const NativeAIUI = defineAsyncComponent(() => import('@aiui/app/NativeShell.vue').then(module => module.default))

const { t } = useI18n()

const router = useRouter()
const route = useRoute()
const aiuiConnected = ref(false)
const connectionSetup = ref<InstanceType<typeof AIConnectionModal> | null>(null)
const showConnectionSetup = ref(false)
function providerConfigured(provider: 'claude' | 'openai' | 'routstr' | 'auto' | 'local', model?: string, configured?: ('claude' | 'openai' | 'local')[]) {
  archyBridge.receiveNative({ type: 'ai:provider-configured', provider, model, configured })
}
onMounted(async () => { if (!IS_DEMO && await connectionSetup.value?.checkNeeded()) showConnectionSetup.value = true })
// Belt-and-suspenders backstop (2026-07-30 live-testing follow-up): the
// loading overlay must never be able to wedge the UI permanently regardless
// of AIUI/backend state — a broken handshake, a misconfigured origin, or the
// AI provider being unreachable must not leave the user staring at a
// spinner forever with no way to interact with the panel underneath. This
// timeout dismisses the overlay unconditionally after a bounded wait even if
// 'ready' never arrives; it does not affect aiuiConnected itself (the
// connection indicator dot still reflects the real state).
const AIUI_LOAD_TIMEOUT_MS = 8000
const aiuiLoadTimedOut = ref(false)
let loadTimeout: ReturnType<typeof setTimeout> | null = null
let broker: ContextBroker | null = null

// A queued command-palette question waits for native component readiness.
const pendingAsk = ref('')

function flushAsk() {
  const text = pendingAsk.value
  if (!text || !aiuiConnected.value) return
  archyBridge.receiveNative({ type: 'chat:prefill', text })
  pendingAsk.value = ''
  // Drop ask/askedAt from the URL so a refresh or a back-nav does not re-ask.
  const { ask: _a, askedAt: _t, ...rest } = route.query
  router.replace({ path: route.path, query: rest })
}

watch(
  () => route.query.askedAt,
  () => {
    const ask = route.query.ask
    if (!ask) return
    pendingAsk.value = String(ask)
    flushAsk()
  },
  { immediate: true },
)

function closeChat() {
  if (window.history.length > 1) {
    router.back()
  } else {
    router.push('/dashboard')
  }
}

// 13-08 (D-11): the pending destructive-tool confirmation the trusted
// chrome is currently showing. Set ONLY from the ContextBroker's
// aiui:tool-confirm-request CustomEvent, whose payload is node-fetched
// over the page's own RPC session — never from anything the native assistant posts.
const toolConfirm = ref<{ reqId: string; description: string } | null>(null)

function onToolConfirmRequest(e: Event) {
  const detail = (e as CustomEvent).detail as { reqId?: string; description?: string }
  if (!detail?.reqId || typeof detail.description !== 'string') return
  toolConfirm.value = { reqId: detail.reqId, description: detail.description }
}

function resolveToolConfirm(approved: boolean) {
  const current = toolConfirm.value
  toolConfirm.value = null
  if (!current) return
  // The decision travels back to the broker (and from there to the node
  // over the authenticated RPC session) — never through the native assistant.
  window.dispatchEvent(
    new CustomEvent('aiui:tool-confirm-response', {
      detail: { reqId: current.reqId, approved },
    }),
  )
}

function dismissToolConfirm() {
  // Closed without a decision: send nothing. The action stays pending on
  // the node until its own timeout declines it — never silently approved.
  toolConfirm.value = null
}

function onToolConfirmExpired(e: Event) {
  // 13-08 on-device UAT: the node no longer holds this pending action
  // (timed out, or resolved elsewhere) — close the dialog rather than
  // leave the human an Approve button whose click can only be refused.
  const detail = (e as CustomEvent).detail as { reqId?: string }
  if (toolConfirm.value && detail?.reqId === toolConfirm.value.reqId) {
    toolConfirm.value = null
  }
}

// A tool the operator's question needed was refused because its category
// is off. The node reports WHICH categories; we name them and offer the
// screen that owns the toggles. Never flips a toggle here — the operator
// decides, on the settings screen, in the trusted chrome.
const permissionNeeded = ref<string[]>([])

const permissionNeededLabels = computed(() =>
  permissionNeeded.value
    .map((id) => AI_PERMISSION_CATEGORIES.find((c) => c.id === id)?.label ?? id)
    .join(', '),
)

function onPermissionNeeded(e: Event) {
  const detail = (e as CustomEvent).detail as { categories?: unknown }
  const categories = Array.isArray(detail?.categories) ? detail.categories : []
  const known = categories.filter(
    (c): c is string => typeof c === 'string' && AI_PERMISSION_CATEGORIES.some((k) => k.id === c),
  )
  if (known.length) permissionNeeded.value = known
}

function openAISettings() {
  permissionNeeded.value = []
  router.push({ path: '/dashboard/settings', hash: '#ai-data-access' })
}

function onNativeRequest(message: NativeRequest) {
  if (message.type === 'ai:setup-request') {
    if (message.reason === 'funding') connectionSetup.value?.showRoutstr()
    else connectionSetup.value?.showProviders()
    showConnectionSetup.value = true
    return
  }
  broker?.receiveNative(message)
  // Native shell readiness is a direct callback, not a window message.
  if (message.type === 'ready') {
    aiuiConnected.value = true
    if (!IS_DEMO) void connectionSetup.value?.syncSelection()
    if (loadTimeout) { clearTimeout(loadTimeout); loadTimeout = null }
    // A ⌘K ask that arrived before the handshake is waiting — send it now.
    flushAsk()
  }
}

// KeepAlive retains component and store state; only the broker's active
// request gate and dashboard consent listeners follow tab visibility.
function armChatLive() {
  if (!IS_DEMO && aiuiConnected.value) void connectionSetup.value?.syncSelection()
  window.removeEventListener('aiui:tool-confirm-request', onToolConfirmRequest)
  window.addEventListener('aiui:tool-confirm-request', onToolConfirmRequest)
  window.removeEventListener('aiui:tool-confirm-expired', onToolConfirmExpired)
  window.addEventListener('aiui:tool-confirm-expired', onToolConfirmExpired)
  window.removeEventListener('aiui:permission-needed', onPermissionNeeded)
  window.addEventListener('aiui:permission-needed', onPermissionNeeded)
  if (!broker) broker = ContextBroker.native(message => archyBridge.receiveNative(message))
  broker.start()
  if (loadTimeout) clearTimeout(loadTimeout)
  loadTimeout = null
  if (!aiuiConnected.value) {
    loadTimeout = setTimeout(() => {
      aiuiLoadTimedOut.value = true
      loadTimeout = null
    }, AIUI_LOAD_TIMEOUT_MS)
  }
}
// Register before children mount, so their one-time ready signal is retained.
const disconnectNative = archyBridge.connectNative(onNativeRequest)
armChatLive()
onActivated(() => armChatLive())

onDeactivated(() => {
  window.removeEventListener('aiui:tool-confirm-request', onToolConfirmRequest)
  window.removeEventListener('aiui:tool-confirm-expired', onToolConfirmExpired)
  window.removeEventListener('aiui:permission-needed', onPermissionNeeded)
  broker?.stop()
  if (loadTimeout) { clearTimeout(loadTimeout); loadTimeout = null }
})

// onActivated is a no-op outside a <KeepAlive> boundary — call it directly
// here too so a bare mount (a unit test, or any future non-KeepAlive usage)
// still gets the listener and the AIUI ContextBroker. Idempotent, so the
// redundant pass this causes on a KeepAlive-wrapped first mount is harmless.
onMounted(() => armChatLive())

onBeforeUnmount(() => {
  disconnectNative()
  window.removeEventListener('aiui:tool-confirm-request', onToolConfirmRequest)
  window.removeEventListener('aiui:tool-confirm-expired', onToolConfirmExpired)
  window.removeEventListener('aiui:permission-needed', onPermissionNeeded)
  broker?.stop()
  if (loadTimeout) { clearTimeout(loadTimeout); loadTimeout = null }
})
</script>

<style scoped>
.chat-native { width: 100%; height: 100%; min-height: 0; overflow: hidden; }


/* Teleported to body, so this is positioned against the viewport, not the
   chat panel. Sits above the native assistant but below the confirm modal — a
   blocking decision must always win over a passive offer. */
.chat-permission-offer {
  position: fixed;
  left: 50%;
  transform: translateX(-50%);
  bottom: calc(1.25rem + var(--safe-bottom, 0px));
  z-index: 60;
  max-width: min(40rem, calc(100vw - 2rem));
  display: flex;
  align-items: center;
  gap: 0.75rem;
  padding: 0.75rem 0.875rem;
  border-radius: 0.875rem;
  background: rgba(24, 24, 27, 0.92);
  border: 1px solid rgba(255, 255, 255, 0.12);
  backdrop-filter: blur(12px);
  box-shadow: 0 8px 32px rgba(0, 0, 0, 0.45);
}

.chat-permission-btn {
  padding: 0.375rem 0.75rem;
  border-radius: 0.5rem;
  font-size: 0.8125rem;
  font-weight: 500;
  white-space: nowrap;
  color: #fdba74;
  background: rgba(251, 146, 60, 0.14);
  border: 1px solid rgba(251, 146, 60, 0.3);
  transition: background 0.15s ease;
}

.chat-permission-btn:hover {
  background: rgba(251, 146, 60, 0.24);
}

.chat-permission-dismiss {
  padding: 0.375rem;
  border-radius: 0.5rem;
  color: rgba(255, 255, 255, 0.5);
  transition: color 0.15s ease, background 0.15s ease;
}

.chat-permission-dismiss:hover {
  color: rgba(255, 255, 255, 0.9);
  background: rgba(255, 255, 255, 0.08);
}

.chat-loading {
  position: absolute;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  z-index: 10;
  /* Never let the loading state itself block interaction with the native assistant
     underneath — it has no interactive content of its own, so there is
     nothing here that needs to capture clicks. */
  pointer-events: none;
}

.chat-loading-spinner {
  width: 32px;
  height: 32px;
  border: 3px solid rgba(255, 255, 255, 0.1);
  border-top-color: #fb923c;
  border-radius: 50%;
  animation: spin 0.8s linear infinite;
}

@keycomponents spin {
  to { transform: rotate(360deg); }
}

.fade-enter-active,
.fade-leave-active {
  transition: opacity 0.3s ease;
}

.fade-enter-from,
.fade-leave-to {
  opacity: 0;
}

</style>
