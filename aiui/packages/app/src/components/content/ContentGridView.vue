<template>
  <div class="flex-1 min-h-0 flex flex-col">
    <div v-if="showWebAlternative" class="shrink-0 flex items-center gap-3 px-4 py-2 text-sm text-white/60">
      <span>No matching node results.</span>
      <button class="min-h-[44px] rounded-lg px-3 bg-white/10 text-white" :disabled="searchingWeb" @click="searchWebInstead">{{ searchingWeb ? 'Searching…' : 'Search web instead' }}</button>
      <span v-if="webSearchError" role="status">{{ webSearchError }}</span>
    </div>
    <FilmGrid
      v-if="activeTab === 'film'"
      :films="panelFilms"
      :title="panelTitle"
      @select-film="openFilmDetail"
    />
    <BookGrid
      v-else-if="activeTab === 'book'"
      :books="panelBooks"
      :title="panelTitle"
      @select-book="openBookDetail"
    />
    <TVSeriesGrid
      v-else-if="activeTab === 'tvshow'"
      :series="panelTVSeries"
      :title="panelTitle"
      @select-series="openTVSeriesDetail"
    />
    <ImageGrid
      v-else-if="activeTab === 'image'"
      :images="panelImages"
      :title="panelTitle"
      @select-image="openImageDetail"
    />
    <PlaceGrid
      v-else-if="activeTab === 'place'"
      :places="panelPlaces"
      :title="panelTitle"
      @select-place="openPlaceDetail"
    />
    <SongGrid
      v-else-if="activeTab === 'song'"
      :songs="panelSongs"
      :title="panelTitle"
      @select-song="openSongDetail"
    />
    <MagazineGrid
      v-else-if="activeTab === 'magazine'"
      :sections="panelMagazineSections"
      :hero-image-url="panelMagazineHeroImage"
      :title="panelTitle"
      :query="panelQuery"
    />
    <NewsGrid
      v-else-if="activeTab === 'news'"
      :articles="panelWebResults"
      :title="panelTitle"
      :query="panelQuery"
    />
    <NewsGrid
      v-else-if="activeTab === 'websites'"
      :articles="panelWebsites"
      :title="panelTitle"
      variant="websites"
    />
    <PodcastGrid
      v-else-if="activeTab === 'podcast'"
      :podcasts="panelPodcasts"
      :title="panelTitle"
      @select-podcast="openPodcastDetail"
    />
    <RecipeGrid
      v-else-if="activeTab === 'recipe'"
      :recipes="panelRecipes"
      :title="panelTitle"
      @select-recipe="openRecipeDetail"
    />
    <AppsGrid
      v-else-if="activeTab === 'app'"
      :apps="panelApps"
      :title="panelTitle"
      @select-app="openAppDetail"
    />
    <ProjectGrid
      v-else-if="activeTab === 'code'"
      :is-wide-desktop="isWideDesktop"
      :is-mobile="isMobile"
    />
    <DesignSystemGrid
      v-else-if="activeTab === 'design-system'"
    />
    <NostrGrid
      v-else-if="activeTab === 'nostr'"
    />
    <MagazineGrid
      v-else-if="activeTab === 'prompt'"
      :sections="promptSections"
      :hero-image-url="null"
      title="Prompt"
      :query="panelQuery"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, ref } from 'vue'
import { archyBridge } from '@aiui/app/services/archyBridge'
import { useChatStore } from '@aiui/app/stores/chat'
import type { Film, Song, Podcast, Book, TVSeries, ImageItem, Place } from '@aiui/core/types/content'
import type { WebSearchResult } from '@aiui/core/types/message'
import type { ContentTab, MagazineSection } from '@aiui/app/composables/useContentPanel'
import type { RecipeData, AppEntry } from '@aiui/app/composables/contentExtraction'
import { useContentPanel } from '@aiui/app/composables/useContentPanel'
import { extractMagazineSections, stripContentTags } from '@aiui/app/composables/contentExtraction'
import FilmGrid from './FilmGrid.vue'
import BookGrid from './BookGrid.vue'
import TVSeriesGrid from './TVSeriesGrid.vue'
import ImageGrid from './ImageGrid.vue'
import PlaceGrid from './PlaceGrid.vue'
import SongGrid from './SongGrid.vue'
import PodcastGrid from './PodcastGrid.vue'
import MagazineGrid from './MagazineGrid.vue'
import NewsGrid from './NewsGrid.vue'
import RecipeGrid from './RecipeGrid.vue'
import AppsGrid from './AppsGrid.vue'
import ProjectGrid from './ProjectGrid.vue'
import DesignSystemGrid from './DesignSystemGrid.vue'
import NostrGrid from './NostrGrid.vue'

const props = defineProps<{
  activeTab: ContentTab
  isWideDesktop?: boolean
  isMobile?: boolean
  panelFilms: Film[]
  panelBooks: Book[]
  panelTVSeries: TVSeries[]
  panelImages: ImageItem[]
  panelPlaces: Place[]
  panelSongs: Song[]
  panelPodcasts: Podcast[]
  panelWebResults: WebSearchResult[]
  panelWebsites: WebSearchResult[]
  panelMagazineSections: MagazineSection[]
  panelMagazineHeroImage: string | null
  panelRecipes: RecipeData[]
  panelApps: AppEntry[]
  panelTitle: string
  panelQuery: string
  panelResponseText?: string
}>()
const searchingWeb = ref(false)
const webSearchError = ref('')
const panelState = useContentPanel()
const showWebAlternative = computed(() => archyBridge.isInArchy() && !!props.panelQuery &&
  ((props.activeTab === 'prompt' && (/\b(film|films|movie|movies|song|songs|music|podcast|podcasts|image|images|photo|photos)\b/i.test(props.panelQuery) ||
    (/\b(app|apps|app store)\b/i.test(props.panelQuery) && /\b(no|none|unavailable|not available|couldn.t find)\b/i.test(props.panelResponseText ?? ''))) &&
    !props.panelFilms.length && !props.panelSongs.length && !props.panelPodcasts.length && !props.panelImages.length && !props.panelApps.length) ||
   (props.activeTab === 'film' && props.panelFilms.length === 0) ||
   (props.activeTab === 'song' && props.panelSongs.length === 0) ||
   (props.activeTab === 'podcast' && props.panelPodcasts.length === 0) ||
   (props.activeTab === 'image' && props.panelImages.length === 0) ||
   (props.activeTab === 'app' && props.panelApps.length === 0)))
async function searchWebInstead() {
  if (!archyBridge.getPermissions().includes('search')) {
    webSearchError.value = 'Enable Web Search in Settings → AI Data Access.'
    return
  }
  searchingWeb.value = true
  webSearchError.value = ''
  const query = props.panelQuery
  const turnId = panelState.selectedTurnId.value
  try {
    const response = await archyBridge.requestAction('search-web', { query })
    if (query !== props.panelQuery || turnId !== panelState.selectedTurnId.value) return
    if (!response.success) throw new Error(response.error || 'Search unavailable')
    const payload = response.data as { results?: unknown[] } | null
    const results = (Array.isArray(payload?.results) ? payload.results : [])
      .filter((value): value is { title?: string; url: string; content?: string } => !!value && typeof value === 'object' && typeof (value as { url?: unknown }).url === 'string' && /^https?:\/\//.test((value as { url: string }).url))
      .slice(0, 20).map(value => ({ title: value.title || value.url, url: value.url, content: value.content }))
    panelState.panelWebResults.value = results
    const chat = useChatStore()
    if (turnId && chat.activeConversationId) chat.setMessageWebResults(chat.activeConversationId, turnId, results)
    panelState.availableTabs.value = [...new Set([...panelState.availableTabs.value, 'news' as const])]
    panelState.setActiveTab('news')
    panelState.panelOpen.value = true
    panelState.panelTitle.value = `Web results for “${query}”`
    if (results.length === 0) webSearchError.value = 'No web results found.'
  } catch (error) {
    webSearchError.value = error instanceof Error ? error.message : 'Search unavailable'
  } finally {
    searchingWeb.value = false
  }
}


const promptSections = computed<MagazineSection[]>(() => {
  const text = props.panelResponseText ?? ''
  if (!text) return [{ title: props.panelQuery || 'Prompt', content: '' }]
  // Use magazine extraction to format the response beautifully
  const sections = extractMagazineSections(text)
  if (sections.length > 0) return sections
  // Fallback: single section with cleaned response
  return [{ title: props.panelQuery || 'Response', content: stripContentTags(text) }]
})

const {
  openFilmDetail,
  openBookDetail,
  openTVSeriesDetail,
  openImageDetail,
  openPlaceDetail,
  openSongDetail,
  openPodcastDetail,
  openRecipeDetail,
  openAppDetail,
} = useContentPanel()
</script>
