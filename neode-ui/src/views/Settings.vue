<script setup lang="ts">
import { computed, ref, nextTick, watch, onMounted, onBeforeUnmount } from 'vue'
import { useRoute, useRouter, RouterLink } from 'vue-router'
import { useAppStore } from '@/stores/app'
import { useStickyAppsHeader } from '@/composables/useStickyAppsHeader'
import { searchSettings, type SettingsSearchEntry } from './settings/settingsSearch'
import { SETTINGS_TABS, settingsTab } from './settings/settingsTabs'
import AccountInfoSection from '@/views/settings/AccountInfoSection.vue'
import InterfaceModeSection from '@/views/settings/InterfaceModeSection.vue'
import KioskDisplaySection from '@/views/settings/KioskDisplaySection.vue'
import AccountSection from '@/views/settings/AccountSection.vue'
import LocationSharingSection from '@/views/settings/LocationSharingSection.vue'
import TelemetrySection from '@/views/settings/TelemetrySection.vue'
import NodeCertificateSection from '@/views/settings/NodeCertificateSection.vue'
import LightningCredentialsSection from '@/views/settings/LightningCredentialsSection.vue'
import ClaudeAuthSection from '@/views/settings/ClaudeAuthSection.vue'
import RoutstrBudgetSection from '@/views/settings/RoutstrBudgetSection.vue'
import RoutstrMeshSection from '@/views/settings/RoutstrMeshSection.vue'
import AIDataAccessSection from '@/views/settings/AIDataAccessSection.vue'
import SystemUpdatesSection from '@/views/settings/SystemUpdatesSection.vue'
import AppRegistriesSection from '@/views/settings/AppRegistriesSection.vue'
import BackupSection from '@/views/settings/BackupSection.vue'
import SshOverMeshCard from '@/views/settings/SshOverMeshCard.vue'
import SshLoginCard from '@/views/settings/SshLoginCard.vue'
import WebhookSection from '@/views/settings/WebhookSection.vue'
import SystemDangerZone from '@/views/settings/SystemDangerZone.vue'
import SignalHelp from '@/views/settings/SignalHelp.vue'
import BetaFeedbackReview from '@/components/BetaFeedbackReview.vue'
import BetaFundsWarningModal from '@/components/BetaFundsWarningModal.vue'
import { useBetaFundsNotice } from '@/composables/useBetaFundsNotice'
const route = useRoute()
const router = useRouter()
const store = useAppStore()
const mobileQuery = typeof window !== 'undefined' && window.matchMedia ? window.matchMedia('(max-width: 767px)') : null
const isMobile = ref(mobileQuery?.matches ?? false)
const updateMobile = () => { isMobile.value = mobileQuery?.matches ?? false }
onMounted(() => mobileQuery?.addEventListener('change', updateMobile))
onBeforeUnmount(() => mobileQuery?.removeEventListener('change', updateMobile))
const activeTab = computed(() => {
  const tab = settingsTab(route.query.tab)
  return isMobile.value && tab === 'help' ? 'general' : tab
})
const searchQuery = ref('')
const hasRoutstrProvider = computed(() => Boolean(store.packages.routstr?.installed))
const searchResults = computed(() => searchSettings(searchQuery.value).filter(entry => entry.id !== 'ai-mesh' || hasRoutstrProvider.value))
const feedbackOpen = ref(false)
const fundsNoticeOpen = ref(false)
const fundsNotice = useBetaFundsNotice()
const fundsNoticeTrigger = ref<HTMLButtonElement | null>(null)
async function closeFundsNotice() {
  fundsNoticeOpen.value = false
  await nextTick()
  fundsNoticeTrigger.value?.focus()
}
function acknowledgeFundsNotice() {
  fundsNotice.acknowledge()
  void closeFundsNotice()
}
const feedbackTrigger = ref<HTMLButtonElement | null>(null)
const feedbackOverlay = ref<HTMLElement | null>(null)
async function openFeedback() {
  feedbackOpen.value = true
  await nextTick()
  feedbackOverlay.value?.querySelector<HTMLElement>('button[aria-label="Close beta feedback"]')?.focus()
}
async function closeFeedback() {
  feedbackOpen.value = false
  await nextTick()
  feedbackTrigger.value?.focus()
}
function onFeedbackKeydown(event: KeyboardEvent) {
  if (event.key === 'Escape') {
    event.stopPropagation()
    void closeFeedback()
    return
  }
  if (event.key !== 'Tab') return
  const focusable = Array.from(feedbackOverlay.value?.querySelectorAll<HTMLElement>(
    'button:not([disabled]), input:not([disabled]), textarea:not([disabled]), select:not([disabled]), a[href]',
  ) ?? [])
  if (!focusable.length) return
  const first = focusable[0]!
  const last = focusable[focusable.length - 1]!
  if (event.shiftKey && document.activeElement === first) { event.preventDefault(); last.focus() }
  else if (!event.shiftKey && document.activeElement === last) { event.preventDefault(); first.focus() }
}
async function openSearchResult(result: SettingsSearchEntry) {
  searchQuery.value = ''
  const tab = isMobile.value && result.id === 'feedback' ? 'general' : result.tab
  await router.push({ path: '/dashboard/settings', query: { tab }, hash: `#settings-${result.id}` })
  await nextTick()
  const target = document.getElementById(`settings-${result.id}`)
  target?.scrollIntoView({ block: 'start' })
  target?.focus({ preventScroll: true })
}
const stickyHeaderRef = ref<HTMLElement | null>(null)
const { contentUnderHeader } = useStickyAppsHeader(stickyHeaderRef)
watch(activeTab, () => {
  if (activeTab.value !== 'help' && !(isMobile.value && activeTab.value === 'general')) {
    feedbackOpen.value = false
    fundsNoticeOpen.value = false
  }
})
async function logout() {
  try { await store.logout() } finally { await router.push('/login') }
}
</script>
<template>
  <div class="settings-view pb-6">
    <div ref="stickyHeaderRef" class="hidden min-[921px]:block apps-sticky-header mb-4" :class="{ 'apps-header-scrolled': contentUnderHeader }">
      <div class="app-header-desktop items-center gap-4">
        <nav class="mode-switcher" aria-label="Settings categories">
          <RouterLink v-for="tab in SETTINGS_TABS" :key="tab.id" :to="{ path: '/dashboard/settings', query: { tab: tab.id } }"
            class="mode-switcher-btn" :class="{ 'mode-switcher-btn-active': activeTab === tab.id }"
            :aria-current="activeTab === tab.id ? 'page' : undefined">{{ tab.label }}</RouterLink>
        </nav>
        <input v-model="searchQuery" type="search" class="app-header-search text-sm" aria-label="Search all settings" placeholder="Search settings…" @keydown.esc="searchQuery = ''" />
        <div class="mode-switcher ml-auto"><button type="button" class="mode-switcher-btn" @click="logout">Log out</button></div>
      </div>
    </div>
    <div class="app-header-mobile mb-4"><input v-model="searchQuery" type="search" class="app-header-search w-full text-sm" aria-label="Search all settings" placeholder="Search settings…" @keydown.esc="searchQuery = ''" /></div>
    <section v-if="searchQuery.trim()" aria-label="Settings search results" class="glass-card p-4 mb-6">
      <p class="text-sm text-white/60 mb-3" role="status">{{ searchResults.length }} {{ searchResults.length === 1 ? 'result' : 'results' }} across all settings</p>
      <p v-if="!searchResults.length" class="text-white/70">No matching settings. Try another keyword.</p>
      <button v-for="result in searchResults" :key="result.id" class="w-full text-left p-3 rounded-lg hover:bg-white/10 focus-visible:bg-white/10 flex items-center justify-between gap-3" @click="openSearchResult(result)">
        <span>{{ result.title }}</span><span class="text-xs text-white/50">{{ isMobile && result.id === 'feedback' ? 'General' : SETTINGS_TABS.find(tab => tab.id === result.tab)?.label }} →</span>
      </button>
    </section>
    <div v-show="!searchQuery.trim()">
    <section v-if="activeTab === 'general'" :aria-label="'General settings'">
      <div id="settings-node" tabindex="-1" class="settings-search-target"><AccountInfoSection /></div>
      <template v-if="isMobile">
        <div id="settings-feedback" tabindex="-1" class="settings-search-target glass-card p-5 sm:p-6">
          <h2 class="text-lg font-semibold">Help &amp; Feedback</h2>
          <p class="mt-2 text-sm text-white/70">Describe a beta issue and review the private report before sharing it. Diagnostics and screenshots are never sent automatically.</p>
          <button ref="feedbackTrigger" data-testid="settings-send-beta-feedback" type="button" class="glass-button mt-4 rounded-lg px-5 py-3" @click="openFeedback">Send beta feedback</button>
        <SignalHelp />
        </div>
        <div id="settings-beta-funds" tabindex="-1" class="settings-search-target glass-card p-5 sm:p-6">
          <h2 class="text-lg font-semibold">Beta funds notice</h2>
          <p class="mt-2 text-sm text-white/70">Review the notice shown before your first wallet funding or send action in this browser.</p>
          <button ref="fundsNoticeTrigger" type="button" class="glass-button mt-4 rounded-lg px-5 py-3" @click="fundsNoticeOpen = true">Review funds notice</button>
        </div>
      </template>
      <div id="settings-interface" tabindex="-1" class="settings-search-target"><InterfaceModeSection /></div>
      <div id="settings-display" tabindex="-1" class="settings-search-target"><KioskDisplaySection /></div>
    </section>
    <section v-else-if="activeTab === 'security'" :aria-label="'Security settings'">
      <div id="settings-account" tabindex="-1" class="settings-search-target"><AccountSection /></div>
      <div id="settings-location" tabindex="-1" class="settings-search-target"><LocationSharingSection /></div>
      <div id="settings-telemetry" tabindex="-1" class="settings-search-target"><TelemetrySection /></div>
      <div id="settings-certificate" tabindex="-1" class="settings-search-target"><NodeCertificateSection /></div>
      <div id="settings-lightning" tabindex="-1" class="settings-search-target"><LightningCredentialsSection /></div>
    </section>
    <section v-else-if="activeTab === 'ai'" :aria-label="'Ai settings'">
      <div id="settings-claude" tabindex="-1" class="settings-search-target"><ClaudeAuthSection /></div>
      <div id="settings-budget" tabindex="-1" class="settings-search-target"><RoutstrBudgetSection /></div>
      <div v-if="hasRoutstrProvider" id="settings-ai-mesh" tabindex="-1" class="settings-search-target"><RoutstrMeshSection /></div>
      <div id="settings-ai-data" tabindex="-1" class="settings-search-target"><AIDataAccessSection /></div>
    </section>
    <section v-else-if="activeTab === 'system'" :aria-label="'System settings'">
      <div id="settings-updates" tabindex="-1" class="settings-search-target"><SystemUpdatesSection /></div>
      <div id="settings-registries" tabindex="-1" class="settings-search-target"><AppRegistriesSection /></div>
      <div id="settings-backup" tabindex="-1" class="settings-search-target"><BackupSection /></div>
      <div id="settings-ssh" tabindex="-1" class="settings-search-target"><SshLoginCard /><SshOverMeshCard /></div>
      <div id="settings-webhooks" tabindex="-1" class="settings-search-target"><WebhookSection /></div>
      <div id="settings-maintenance" tabindex="-1" class="settings-search-target"><SystemDangerZone /></div>
    </section>
    <section v-else-if="activeTab === 'help'" aria-label="Help and feedback settings">
      <div id="settings-feedback" tabindex="-1" class="settings-search-target glass-card p-5 sm:p-6">
        <h2 class="text-lg font-semibold">Help &amp; Feedback</h2>
        <p class="mt-2 text-sm text-white/70">Describe a beta issue and review the private report before sharing it. Diagnostics and screenshots are never sent automatically.</p>
        <button ref="feedbackTrigger" data-testid="settings-send-beta-feedback" type="button" class="glass-button mt-4 rounded-lg px-5 py-3" @click="openFeedback">Send beta feedback</button>
        <SignalHelp />
      </div>
      <div id="settings-beta-funds" tabindex="-1" class="settings-search-target glass-card p-5 sm:p-6">
        <h2 class="text-lg font-semibold">Beta funds notice</h2>
        <p class="mt-2 text-sm text-white/70">Review the notice shown before your first wallet funding or send action in this browser.</p>
        <button ref="fundsNoticeTrigger" type="button" class="glass-button mt-4 rounded-lg px-5 py-3" @click="fundsNoticeOpen = true">Review funds notice</button>
      </div>
    </section>

    </div>
    <div class="mt-6 app-header-mobile">
      <button type="button" class="glass-button w-full md:w-auto px-5 py-3 rounded-lg" @click="logout">Log out</button>
    </div>
    <Teleport to="body">
      <div v-if="feedbackOpen" ref="feedbackOverlay" class="feedback-overlay" @keydown="onFeedbackKeydown">
        <div class="feedback-dialog-shell"><BetaFeedbackReview id="settings-feedback-dialog" :open="feedbackOpen" @close="closeFeedback" /></div>
      </div>
    </Teleport>
    <BetaFundsWarningModal :show="fundsNoticeOpen" revisit @continue="acknowledgeFundsNotice" @leave="closeFundsNotice" />
  </div>
</template>

<style scoped>
.settings-search-target { scroll-margin-top: 5rem; }
.settings-search-target.glass-card { margin-bottom: 1.5rem; }
.settings-search-target:focus { outline: 1px solid rgba(251,146,60,.4); outline-offset: 4px; border-radius: 12px; }
.feedback-overlay { position: fixed; inset: 0; z-index: 3000; display: grid; place-items: center; padding: max(12px, env(safe-area-inset-top, 0px)) max(12px, env(safe-area-inset-right, 0px)) max(12px, env(safe-area-inset-bottom, 0px)) max(12px, env(safe-area-inset-left, 0px)); background: rgba(0, 0, 0, .68); }
.feedback-dialog-shell { position: relative; width: min(100%, 760px); height: min(100%, 840px); min-height: 0; }
</style>
