<template>
  <span class="payment-progress" role="status" :aria-label="success ? 'Payment complete' : label">
    <svg v-if="success" class="payment-tick" viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <path d="m5 12 4 4L19 6" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round" />
    </svg>
    <svg v-else class="payment-character" viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <rect x="4" y="4" width="16" height="16" rx="6" stroke="currentColor" stroke-width="1.5" />
      <circle cx="9" cy="10" r="1" fill="currentColor" /><circle cx="15" cy="10" r="1" fill="currentColor" />
      <path d="M9 14q3 3 6 0" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
    </svg>
    <span aria-hidden="true" class="payment-copy"><Transition name="payment-word" mode="out-in"><span :key="text">{{ text }}</span></Transition></span>
  </span>
</template>
<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from 'vue'
const props = withDefaults(defineProps<{ label?: string; success?: boolean; awaitingBlock?: boolean }>(), { label: 'Processing payment…', success: false, awaitingBlock: false })
const step = ref(0)
const phrases = computed(() => props.awaitingBlock
  ? [props.label, 'Decentralisation.', 'Takes time.', 'Tick tock.', 'Next block.']
  : [props.label, 'Decentralisation.', 'Takes time.', 'Tick tock.'])
const text = computed(() => props.success ? 'Paid ✓' : phrases.value[step.value % phrases.value.length])
let timer: ReturnType<typeof setInterval> | undefined
onMounted(() => { timer = setInterval(() => step.value++, 2800) })
onUnmounted(() => clearInterval(timer))
</script>
<style scoped>
.payment-progress { display:inline-flex; align-items:center; justify-content:center; gap:.5rem; max-width:100%; }
.payment-character,.payment-tick { width:1.5rem; height:1.5rem; flex:none; }
.payment-character { animation:payment-hop 1.4s ease-in-out infinite; }
.payment-copy { display:inline-grid; min-width:9rem; }
.payment-tick path { stroke-dasharray:24; stroke-dashoffset:24; animation:payment-draw .4s ease-out forwards; }
.payment-word-enter-active,.payment-word-leave-active { transition:opacity .18s,transform .18s; }
.payment-word-enter-from { opacity:0; transform:translateY(3px); }
.payment-word-leave-to { opacity:0; transform:translateY(-3px); }
@keyframes payment-hop { 0%,100% { transform:translateY(0) rotate(-5deg); } 50% { transform:translateY(-3px) rotate(5deg); } }
@keyframes payment-draw { to { stroke-dashoffset:0; } }
@media(prefers-reduced-motion:reduce) { .payment-character { animation:none; } .payment-tick path { animation:none; stroke-dashoffset:0; } .payment-word-enter-active,.payment-word-leave-active { transition:none; } }
</style>
