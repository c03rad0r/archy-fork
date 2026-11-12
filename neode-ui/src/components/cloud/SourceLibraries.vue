<template>
  <section aria-label="Connected cloud file apps" class="space-y-4">
    <div class="glass-card p-4 flex flex-wrap items-center justify-between gap-3">
      <div class="min-w-0"><h2 class="text-lg font-semibold text-white">Your cloud file apps</h2><p class="text-sm text-white/55">Installed file apps connect automatically after their account setup. Connected apps appear in Folders. Their files are included in My Files and search.</p></div>
      <button class="glass-button px-4 py-2 rounded-lg text-sm shrink-0" @click="setupOpen = true">Connect an app</button>
    </div>
    <p v-if="connected.error" role="alert" class="text-sm text-red-400">{{ connected.error }} <button class="underline" @click="connected.refresh(true)">Try again</button></p>
    <p v-if="connected.loading && !connected.sources.length" class="text-white/50 text-sm">Loading your connections…</p>
    <p v-else-if="!connected.sources.length && !connected.error" class="glass-card p-6 text-white/60">Install and set up Nextcloud or Immich to include its files here automatically.</p>
    <p v-for="issue in connected.setupIssues" :key="issue.connection_id ?? issue.kind" role="status" class="glass-card p-4 text-sm text-white/65">{{ sourceAppName(issue.kind) }}: {{ issue.message }}</p>
    <div v-for="source in connected.sources" :key="source.connection_id" class="glass-card p-4 flex items-center gap-3" data-connected-app>
      <img :src="source.identity?.kind === 'immich' ? '/assets/img/app-icons/immich.png' : '/assets/img/app-icons/nextcloud.webp'" alt="" class="w-10 h-10 rounded-lg shrink-0 object-contain" />
      <div class="flex-1 min-w-0"><h3 class="font-semibold text-white">{{ sourceAppName(source.identity?.kind) }}</h3><p class="text-xs text-white/50 truncate">{{ source.identity?.account_id }}</p><p class="text-xs mt-1" :class="sourceStatus(source) === 'Connected' ? 'text-emerald-400' : 'text-red-400'">{{ sourceStatus(source) }}</p></div>
      <button class="glass-button px-3 py-2 rounded-lg text-sm shrink-0" :aria-label="`Disconnect ${sourceAppName(source.identity?.kind)}`" @click="disconnectTarget = source.connection_id; disconnectError = ''">Disconnect</button>
    </div>
    <BaseModal :show="setupOpen" title="Connect a cloud file app" max-width="max-w-lg" @close="closeSetup">
      <form autocomplete="off" class="space-y-4" @submit.prevent="connect">
        <p class="text-sm text-white/60">Connect the owner account of an app installed on this node. No connection details are needed.</p>
        <label class="block text-sm text-white/70">App<select v-model="kind" aria-label="App" class="mt-1 w-full bg-black border border-white/15 rounded-lg p-2"><option value="nextcloud">Nextcloud</option><option value="immich">Immich</option></select></label>
        <button type="button" class="text-sm text-white/60 underline" @click="advanced = !advanced">{{ advanced ? 'Use automatic setup' : 'Advanced setup: choose another account' }}</button>
        <template v-if="advanced && kind === 'nextcloud'">
          <label class="block text-sm text-white/70">Login<input v-model="login" aria-label="Nextcloud login" autocomplete="off" required maxlength="1024" class="mt-1 w-full bg-black/30 border border-white/15 rounded-lg p-2" /></label>
          <label class="block text-sm text-white/70">App password<input v-model="password" aria-label="Nextcloud app password" type="password" autocomplete="new-password" required maxlength="4096" class="mt-1 w-full bg-black/30 border border-white/15 rounded-lg p-2" /></label>
          <p class="text-xs text-white/50">Create an app password in Nextcloud’s personal security settings.</p>
        </template>
        <template v-else-if="advanced"><label class="block text-sm text-white/70">API key<input v-model="key" aria-label="Immich API key" type="password" autocomplete="new-password" required maxlength="4096" class="mt-1 w-full bg-black/30 border border-white/15 rounded-lg p-2" /></label><p class="text-xs text-white/50">Use an Immich key with account and asset read permissions.</p></template>
        <p v-if="setupError" role="alert" class="text-sm text-red-400">{{ setupError }}</p>
        <div class="flex gap-3"><button type="button" class="glass-button flex-1 px-4 py-2 rounded-lg" @click="closeSetup">Cancel</button><button type="submit" class="glass-button flex-1 px-4 py-2 rounded-lg" :disabled="connecting">{{ connecting ? 'Verifying account…' : 'Connect' }}</button></div>
      </form>
    </BaseModal>
    <BaseModal :show="!!disconnectTarget" title="Disconnect this app?" max-width="max-w-md" @close="disconnectTarget = ''">
      <p class="text-sm text-white/65">Remove this connection from Cloud. Files in the original app stay intact. Files you have explicitly shared remain shared until you stop sharing them.</p>
      <p v-if="disconnectError" role="alert" class="my-3 text-sm text-red-400">{{ disconnectError }}</p>
      <div class="flex gap-3 mt-4"><button class="glass-button flex-1 px-4 py-2 rounded-lg" @click="disconnectTarget = ''">Cancel</button><button class="glass-button flex-1 px-4 py-2 rounded-lg" :disabled="disconnecting" @click="disconnect">Disconnect</button></div>
    </BaseModal>
  </section>
</template>
<script setup lang="ts">
import { onMounted, onUnmounted, ref } from 'vue'
import BaseModal from '@/components/BaseModal.vue'
import { useCloudSourcesStore, sourceAppName } from '@/stores/cloudSources'
import { cloudSources, type ConfiguredSource, type SourceKind } from '@/api/cloud-sources'
const connected = useCloudSourcesStore()
const advanced = ref(false)
const setupOpen = ref(false), kind = ref<SourceKind>('nextcloud'), login = ref(''), password = ref(''), key = ref(''), connecting = ref(false), setupError = ref('')
const disconnectTarget = ref(''), disconnecting = ref(false), disconnectError = ref('')
function sourceStatus(source: ConfiguredSource) {
  return source.error || connected.setupIssues.find(issue => issue.kind === source.identity?.kind && (!issue.connection_id || issue.connection_id === source.connection_id))?.message || 'Connected'
}
let generation = 0, disposed = false, setupAbort: AbortController | null = null
function closeSetup() { generation++; setupAbort?.abort(); setupOpen.value = false; advanced.value = false; login.value = ''; password.value = ''; key.value = ''; setupError.value = ''; connecting.value = false }
async function connect() {
  if (connecting.value) return
  const version = ++generation; setupAbort = new AbortController(); connecting.value = true; setupError.value = ''
  try {
    if (!advanced.value) {
      const result = await cloudSources.discover(kind.value, setupAbort.signal)
      if (result.setup_issues?.length) throw new Error(result.setup_issues[0]!.message)
    } else await cloudSources.connect(kind.value === 'immich' ? { kind: 'immich', key: key.value } : { kind: 'nextcloud', login: login.value, password: password.value }, setupAbort.signal)
    if (disposed || version !== generation) return
    closeSetup(); void connected.refresh(true)
  } catch (err) { if (!disposed && version === generation) setupError.value = err instanceof Error ? err.message : 'Unable to connect.' }
  finally { if (version === generation) connecting.value = false }
}
async function disconnect() {
  if (disconnecting.value || !disconnectTarget.value) return
  const id = disconnectTarget.value; disconnecting.value = true; disconnectError.value = ''
  try { await cloudSources.disconnect(id); connected.remove(id); void connected.refresh(true); if (!disposed) disconnectTarget.value = '' }
  catch (err) { if (!disposed) disconnectError.value = err instanceof Error ? err.message : 'Unable to disconnect.' }
  finally { if (!disposed) disconnecting.value = false }
}
onMounted(() => { void connected.ensureLoaded() })
onUnmounted(() => { disposed = true; closeSetup() })
</script>
