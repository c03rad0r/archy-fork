<template>
  <BaseModal :show="show" title="Before using funds in this beta" max-width="max-w-lg" :trap-focus="true" @close="$emit('leave')">
    <div class="space-y-4 text-sm leading-relaxed text-white/80">
      <p>Archipelago is in beta. Security auditing and further testing are planned before production.</p>
      <p>Funds you receive, deposit, or send now are at your own risk. Use only an amount you are comfortable putting at risk.</p>
      <p>Offline signing is planned for launch. It is not available as a protection for this beta action.</p>
    </div>
    <template #footer>
      <div class="flex flex-col-reverse gap-3 sm:flex-row sm:justify-end">
        <button type="button" class="glass-button min-h-11 rounded-lg px-5 py-2" @click="$emit('leave')">Leave for now</button>
        <button type="button" class="glass-button glass-button-warning min-h-11 rounded-lg px-5 py-2 font-medium" @click="$emit('continue')">{{ revisit ? 'Done' : 'I understand, continue' }}</button>
      </div>
    </template>
  </BaseModal>
</template>

<script setup lang="ts">
import BaseModal from './BaseModal.vue'

defineProps<{ show: boolean; revisit?: boolean }>()
defineEmits<{ continue: []; leave: [] }>()
</script>
