<template>
  <div class="absolute inset-0 z-40 flex items-center justify-center overflow-y-auto bg-black/70 p-3"><div class="max-h-full w-full max-w-lg overflow-y-auto rounded-2xl border border-white/15 bg-[#101014] p-6 text-white">
    <section ref="modal" role="dialog" aria-modal="true" aria-label="Approve video allowance" tabindex="-1"><p class="text-xs uppercase tracking-widest text-orange-300">Node ecash wallet</p><h2 class="mt-2 text-xl font-semibold">{{ title }}</h2>
      <p class="mt-4 text-white/70">{{ price }} sats per {{ interval }} seconds of video delivered.</p>
      <p v-if="cap" class="mt-2 text-sm text-white/60">The film unlocks at {{ cap }} sats paid to its publisher. Mint fees are additional.</p>
      <label class="mt-5 block text-sm">Maximum wallet spend, including fees (sats)<input :value="maximum" :disabled="busy || !!quote" type="number" min="1" step="1" class="mt-2 w-full rounded-lg border border-white/20 bg-black/40 p-3" @input="$emit('maximum', ($event.target as HTMLInputElement).value)" /></label>
      <p class="mt-3 text-sm text-white/60">This approves a spending limit. Credits are paid as video loads; replaying delivered segments does not charge again. Pause or close to stop new requests. An in-flight payment may finish.</p>
      <p v-if="quote" class="mt-4 text-sm">{{ quote.network }} · Maximum {{ quote.maximum_wallet_debit }} sats, including fees.<br><span class="break-all text-white/50">{{ quote.mint_url }}</span></p>
      <div v-if="busy" role="status" aria-live="polite" class="my-6 flex items-center justify-center gap-3 text-sm text-white/65"><span aria-hidden="true" class="h-6 w-6 animate-spin rounded-full border-2 border-white/10 border-t-green-400 motion-reduce:animate-none"></span>Connecting…</div>
      <p v-if="error" role="alert" class="mt-4 text-sm text-red-300">{{ error }}</p>
      <footer class="mt-6 flex gap-3"><button class="min-h-11 flex-1 rounded-lg border border-white/20" @click="$emit('cancel')">Close</button><button :disabled="busy" class="min-h-11 flex-1 rounded-lg border border-orange-400/40 text-orange-200 disabled:opacity-40" @click="quote ? $emit('approve') : $emit('review')">{{ busy ? 'Checking…' : quote ? 'Approve allowance' : 'Review allowance' }}</button></footer>
    </section>
  </div></div>
</template>
<script setup lang="ts">
import {ref,computed} from 'vue'
import {useModalKeyboard} from '@/composables/useModalKeyboard'
defineProps<{title:string;price:number;interval:number;cap:number|null;maximum:string;quote:{network:string;maximum_wallet_debit:number;mint_url:string}|null;busy:boolean;error:string}>()
const emit=defineEmits<{cancel:[];maximum:[value:string];review:[];approve:[]}>()
const modal=ref<HTMLElement|null>(null)
useModalKeyboard(modal,computed(()=>true),()=>emit('cancel'))
</script>
