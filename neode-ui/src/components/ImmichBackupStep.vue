<template>
  <div class="space-y-3 text-sm">
    <template v-if="stepId === 'install-immich-android'">
      <div v-if="qrUrl" class="hidden sm:block w-fit rounded-xl bg-white p-3">
        <img :src="qrUrl" alt="QR code for the official Immich Android download" class="h-40 w-40" />
      </div>
      <a :href="IMMICH_ANDROID_DOWNLOAD" target="_blank" rel="noopener noreferrer"
        class="glass-button glass-button-sm inline-flex rounded-lg px-5 py-2 font-medium">
        Get Immich for Android
      </a>
      <button type="button" class="glass-button glass-button-sm block rounded-lg px-5 py-2 font-medium" @click="emit('completed')">
        I installed the Android app
      </button>
    </template>

    <template v-else-if="stepId === 'create-immich-account'">
      <p class="text-white/60">Create your account inside Immich. Archipelago does not ask for or store that password here.</p>
      <button type="button" class="glass-button glass-button-sm rounded-lg px-5 py-2 font-medium" @click="openImmich">
        Open Immich
      </button>
      <button type="button" class="glass-button glass-button-sm rounded-lg px-5 py-2 font-medium ml-2" @click="emit('completed')">
        I set up my account
      </button>
    </template>

    <template v-else-if="stepId === 'connect-immich-android'">
      <p class="text-white/60">Open Immich on your home node to find its server address. Enter that address in Immich for Android and sign in there with your Immich account.</p>
      <button type="button" class="glass-button glass-button-sm rounded-lg px-5 py-2 font-medium" @click="openImmich">Open home Immich</button>
      <button type="button" class="glass-button glass-button-sm rounded-lg px-5 py-2 font-medium ml-2" @click="emit('completed')">I signed in on Android</button>
    </template>

    <template v-else-if="stepId === 'connect-immich-cloud'">
      <p class="text-white/60">Use Cloud → Connect to add the Immich account from your home node.</p>
      <button type="button" class="glass-button glass-button-sm rounded-lg px-5 py-2 font-medium" @click="openCloud">
        Open Cloud Connect
      </button>
      <button type="button" class="glass-button glass-button-sm rounded-lg px-5 py-2 font-medium ml-2 disabled:opacity-40"
        :disabled="checking" @click="checkConnection">
        {{ checking ? 'Checking…' : 'Check connection' }}
      </button>
    </template>

    <template v-else-if="stepId === 'enable-immich-android-backup'">
      <p class="text-white/60">In Immich for Android, sign in to your home server, choose an album with a photo or video, then turn on backup. Keep the app open until that first upload finishes.</p>
      <button type="button" class="glass-button glass-button-sm rounded-lg px-5 py-2 font-medium" @click="emit('completed')">
        I enabled backup
      </button>
    </template>

    <template v-else-if="stepId === 'verify-immich-asset'">
      <p class="text-white/60">Check for a real photo or video from your connected Immich account. Open the uploaded asset in Cloud before confirming.</p>
      <button type="button" class="glass-button glass-button-sm rounded-lg px-5 py-2 font-medium disabled:opacity-40"
        :disabled="checking" @click="checkAsset">
        {{ checking ? 'Checking…' : 'Find photo or video' }}
      </button>
      <div v-if="assetFound" class="space-y-2">
        <p role="status" class="text-emerald-300">A photo or video is listed in your connected Immich library. Open the one you just backed up to verify it.</p>
        <button type="button" class="glass-button glass-button-sm rounded-lg px-5 py-2 font-medium" @click="openCloud">Open Cloud Connect</button>
        <button type="button" class="glass-button glass-button-sm rounded-lg px-5 py-2 font-medium ml-2" @click="emit('completed')">I opened my backed-up asset</button>
      </div>
    </template>
    <p v-if="error" role="status" class="text-amber-200">{{ error }}</p>
  </div>
</template>

<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { useRouter } from 'vue-router'
import { useAppLauncherStore } from '@/stores/appLauncher'
import { cloudSources } from '@/api/cloud-sources'
import { IMMICH_ANDROID_DOWNLOAD, isPhotoOrVideo } from '@/views/goals/immichBackup'

const props = defineProps<{ stepId: string }>()
const emit = defineEmits<{ completed: [] }>()
const router = useRouter()
const qrUrl = ref('')
const checking = ref(false)
const assetFound = ref(false)
const error = ref('')

onMounted(async () => {
  if (props.stepId !== 'install-immich-android') return
  try {
    const qr = await import('qrcode')
    qrUrl.value = await qr.toDataURL(IMMICH_ANDROID_DOWNLOAD, { width: 200, margin: 1 })
  } catch { /* The direct Android link remains available. */ }
})

function openImmich() { useAppLauncherStore().openSession('immich') }
function openCloud() { void router.push({ path: '/dashboard/cloud', query: { tab: 'libraries' } }) }

async function checkConnection() {
  if (checking.value) return
  checking.value = true; error.value = ''
  try {
    const result = await cloudSources.discover('immich')
    if (!result.sources.some(source => source.identity?.kind === 'immich' && !source.error)) {
      error.value = 'Connect your Immich account in Cloud, then check again.'
      return
    }
    emit('completed')
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : 'Unable to check the Immich connection. Try again.'
  } finally { checking.value = false }
}

async function checkAsset() {
  if (checking.value) return
  checking.value = true; error.value = ''; assetFound.value = false
  try {
    const result = await cloudSources.discover('immich')
    const source = result.sources.find(entry => entry.identity?.kind === 'immich' && !entry.error)
    if (!source) { error.value = 'Connect your Immich account in Cloud first.'; return }
    let page: number | null = 1
    const seen = new Set<number>()
    while (page !== null && seen.size < 5) {
      if (seen.has(page)) break
      seen.add(page)
      const listing = await cloudSources.browse(source.connection_id, [], page)
      if (listing.items.some(item => !item.directory && isPhotoOrVideo(item.mime_type))) {
        assetFound.value = true
        return
      }
      page = listing.next_page
    }
    error.value = 'No photo or video was found yet. Finish the first Android backup, then check again.'
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : 'Unable to check your Immich library. Try again.'
  } finally { checking.value = false }
}
</script>
