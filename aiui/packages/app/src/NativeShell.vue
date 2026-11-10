<template>
  <div class="aiui-native aiui-embedded dark" data-aiui-native>
    <App :native="true"><ChatPage /></App>
  </div>
</template>
<script setup lang="ts">
import { initializePlugins } from './plugins'
void initializePlugins().catch(error => console.error('[AIUI] Plugin initialization failed', error))
import { onBeforeUnmount } from 'vue'
import { getActivePinia } from 'pinia'
import { useChatStore, flushPendingSaves } from './stores/chat'
import { useSettingsStore } from './stores/settings'
import { useContentPanel } from './composables/useContentPanel'
import { usePlayer } from './composables/usePlayer'
import { useVideoPlayerStore } from './stores/videoPlayer'
import { useArticleOverlayStore } from './stores/articleOverlay'
import { clearSessionKey } from './utils/crypto'
import { lockNWC } from './composables/useNWC'
import { resetComparisonSession } from './composables/useComparisonMode'
import { resetCodeContextSession } from './composables/useCodeContext'
const pinia = getActivePinia()
onBeforeUnmount(() => {
  flushPendingSaves()
  lockNWC()
  resetComparisonSession()
  resetCodeContextSession()
  clearSessionKey()
  useContentPanel().resetSession()
  usePlayer().clearQueue()
  if (!pinia) return
  for (const [id, factory] of [['aiui:videoPlayer', useVideoPlayerStore], ['aiui:articleOverlay', useArticleOverlayStore]] as const) {
    if (pinia.state.value[id]) { const store = factory(pinia); store.close(); store.$dispose(); delete pinia.state.value[id] }
  }
  if (pinia.state.value['aiui:chat']) {
    const chat = useChatStore(pinia)
    chat.$dispose()
    delete pinia.state.value['aiui:chat']
  }
  if (pinia.state.value['aiui:settings']) {
    const settings = useSettingsStore(pinia)
    settings.$dispose()
    settings.claudeApiKey = ''
    delete pinia.state.value['aiui:settings']
  }
})
import App from './App.vue'
import ChatPage from './pages/ChatPage.vue'
import 'virtual:aiui-native.css'
</script>
<style scoped>
.aiui-native { height: 100%; width: 100%; position: relative; min-height: 0; overflow: hidden; background: transparent; isolation: isolate; color: #e0e0e0; color-scheme: dark; }
</style>
