<template>
  <dl class="text-xs text-white/60 space-y-1 mt-2" aria-label="Channel reserves and fees">
    <div class="flex justify-between gap-2"><dt>Local reserve requirement</dt><dd>{{ amount(reserve) }}</dd></div>
    <div class="flex justify-between gap-2"><dt>Commitment fee allocation ({{ payer }})</dt><dd>{{ amount(fee) }}</dd></div>
  </dl>
</template>

<script setup lang="ts">
import { computed } from 'vue'
const props = withDefaults(defineProps<{ reserve?: number | null; fee?: number | null; initiator?: boolean | null }>(), { initiator: undefined })
const payer = computed(() => props.initiator === true ? 'local payer' : props.initiator === false ? 'remote payer' : 'payer unknown')
const amount = (value?: number | null) => typeof value === 'number' && Number.isSafeInteger(value) && value >= 0 ? `${value.toLocaleString()} sats` : 'Unavailable'
</script>
