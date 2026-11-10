<template>
  <div v-if="selfDid" class="node-identity-toolbar hidden md:block ml-auto min-w-0">
    <div class="mode-switcher node-identity-controls w-full items-center">
      <span class="node-identity-name text-xs text-white/60 truncate" :title="serverName">{{ serverName }}</span>
      <button class="node-identity-did text-xs text-white/80 font-mono min-w-0 truncate" :title="selfDid" aria-label="Copy node DID" @click="handleCopy">{{ shortDidDisplay }}</button>
      <button @click="handleCopy" class="mode-switcher-btn node-identity-copy">{{ didCopied ? 'Copied!' : 'Copy' }}</button>
      <button @click="$emit('rotate')" class="mode-switcher-btn !text-orange-300">Rotate</button>
    </div>
  </div>
</template>
<script setup lang="ts">
import { ref, computed } from 'vue'
import { shortDid } from './utils'
import { safeClipboardWrite } from '../web5/utils'

const props = defineProps<{
  selfDid: string
  serverName: string
}>()

defineEmits<{
  rotate: []
}>()

const didCopied = ref(false)

const shortDidDisplay = computed(() => shortDid(props.selfDid))

function handleCopy() {
  if (props.selfDid) {
    safeClipboardWrite(props.selfDid)
    didCopied.value = true
    setTimeout(() => { didCopied.value = false }, 2000)
  }
}
</script>

<style scoped>
.node-identity-toolbar { flex: 0 1 28rem; }
.node-identity-controls { min-height: 40px; }
.node-identity-name { max-width: 7rem; margin: 0 8px; flex-shrink: 1; }
.node-identity-did { flex: 1 1 8rem; text-align: left; padding: 6px 4px; }
.node-identity-controls .mode-switcher-btn { flex: 0 0 auto; }
.node-identity-copy { min-width: 66px; }
</style>
