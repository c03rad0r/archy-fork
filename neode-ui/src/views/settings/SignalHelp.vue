<script setup lang="ts">
import { ref } from 'vue'
import QRCode from 'qrcode'
import BaseModal from '@/components/BaseModal.vue'

const groupUrl = 'https://signal.group/#CjQKIMPCk8htiyWfPNmTOex8fnTyYNLphTdQoRd1xxYUSUy0EhDN1Y1JOeWvrh4I0QhfBA4H'
const showQr = ref(false)
const qr = ref('')
const error = ref('')
async function openQr() {
  showQr.value = true
  error.value = ''
  try {
    qr.value = await QRCode.toDataURL(groupUrl, { width: 320, margin: 4 })
  } catch {
    error.value = 'Could not create the QR code. Use Open Signal group instead.'
  }
}
</script>

<template>
  <div class="mt-5 border-t border-white/10 pt-4">
    <h3 class="font-medium">Signal community</h3>
    <p class="mt-2 text-sm text-white/70">Join the Archipelago group for community help and discussion.</p>
    <div class="mt-3 flex flex-col gap-3 sm:flex-row sm:justify-end">
      <a :href="groupUrl" target="_blank" rel="noopener noreferrer" class="glass-button w-full sm:w-auto rounded-lg px-5 py-3 text-center">Open Signal group</a>
      <button type="button" class="glass-button w-full sm:w-auto rounded-lg px-5 py-3" @click="openQr">Show QR code</button>
    </div>
    <BaseModal :show="showQr" title="Join the Signal group" max-width="max-w-sm" :trap-focus="true" @close="showQr = false">
      <p class="mb-4 text-sm text-white/70">Scan this code with your phone to open the group in Signal.</p>
      <img v-if="qr" :src="qr" alt="QR code for the Archipelago Signal group" class="mx-auto w-full max-w-80 rounded-lg" />
      <p v-else-if="!error" role="status">Creating QR code…</p>
      <p v-if="error" role="alert">{{ error }}</p>
      <template #footer><button type="button" class="glass-button rounded-lg px-5 py-2" @click="showQr = false">Close</button></template>
    </BaseModal>
  </div>
</template>
