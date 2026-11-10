<template>
      <!-- Your Node DID — top right card (desktop) -->
      <div v-if="selfDid" class="node-identity-toolbar hidden md:block ml-auto min-w-0">
        <div class="glass-card px-3 py-1.5 flex items-center gap-2">
          <div class="min-w-0">
            <p class="text-[10px] text-white/40 mb-0.5">{{ serverName }}</p>
            <p class="text-xs text-white/80 font-mono cursor-pointer truncate" :title="selfDid" @click="handleCopy">{{ didCopied ? 'Copied!' : shortDidDisplay }}</p>
          </div>
          <button @click="handleCopy" class="glass-button px-2.5 py-1 rounded text-[10px]">{{ didCopied ? 'Copied!' : 'Copy' }}</button>
          <button @click="$emit('rotate')" class="glass-button px-2.5 py-1 rounded text-[10px] text-orange-300">Rotate</button>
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
.node-identity-toolbar { flex: 0 1 19rem; }
.node-identity-toolbar .glass-card { padding: 4px 10px; min-height: 40px; }
.node-identity-toolbar button { flex-shrink: 0; min-height: 28px; }
</style>
