<script setup lang="ts">
import { computed, ref, watch, nextTick } from 'vue'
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
import WebhookSection from '@/views/settings/WebhookSection.vue'
import SystemDangerZone from '@/views/settings/SystemDangerZone.vue'
const route = useRoute()
const router = useRouter()
const store = useAppStore()
const activeTab = computed(() => settingsTab(route.query.tab))
const searchQuery = ref('')
const searchResults = computed(() => searchSettings(searchQuery.value))
async function openSearchResult(result: SettingsSearchEntry) {
  searchQuery.value = ''
  await router.push({ path: '/dashboard/settings', query: { tab: result.tab } })
  await nextTick()
  const target = document.getElementById(`settings-${result.id}`)
  target?.scrollIntoView({ block: 'start' })
  target?.focus({ preventScroll: true })
}
const stickyHeaderRef = ref<HTMLElement | null>(null)
const { contentUnderHeader } = useStickyAppsHeader(stickyHeaderRef)
watch(activeTab, async () => {
  await nextTick()
  stickyHeaderRef.value?.closest('.dashboard-scroll-panel')?.scrollTo({ top: 0 })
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
        <span>{{ result.title }}</span><span class="text-xs text-white/50">{{ SETTINGS_TABS.find(tab => tab.id === result.tab)?.label }} →</span>
      </button>
    </section>
    <div v-show="!searchQuery.trim()">
    <section v-if="activeTab === 'general'" :aria-label="'General settings'">
      <div id="settings-node" tabindex="-1" class="settings-search-target"><AccountInfoSection /></div>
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
      <div id="settings-ai-mesh" tabindex="-1" class="settings-search-target"><RoutstrMeshSection /></div>
      <div id="settings-ai-data" tabindex="-1" class="settings-search-target"><AIDataAccessSection /></div>
    </section>
    <section v-else-if="activeTab === 'system'" :aria-label="'System settings'">
      <div id="settings-updates" tabindex="-1" class="settings-search-target"><SystemUpdatesSection /></div>
      <div id="settings-registries" tabindex="-1" class="settings-search-target"><AppRegistriesSection /></div>
      <div id="settings-backup" tabindex="-1" class="settings-search-target"><BackupSection /></div>
      <div id="settings-ssh" tabindex="-1" class="settings-search-target"><SshOverMeshCard /></div>
      <div id="settings-webhooks" tabindex="-1" class="settings-search-target"><WebhookSection /></div>
      <div id="settings-maintenance" tabindex="-1" class="settings-search-target"><SystemDangerZone /></div>
    </section>

    </div>
    <div class="mt-6 app-header-mobile">
      <button type="button" class="glass-button w-full md:w-auto px-5 py-3 rounded-lg" @click="logout">Log out</button>
    </div>
  </div>
</template>

<style scoped>
.settings-search-target { scroll-margin-top: 5rem; }
.settings-search-target:focus { outline: 1px solid rgba(251,146,60,.4); outline-offset: 4px; border-radius: 12px; }
</style>
