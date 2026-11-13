<template>
  <BaseModal :show="store.credentialPrompt.show" :title="store.credentialPrompt.title" max-width="max-w-lg" z-index="z-[4100]" @close="store.cancelCredentialLaunch()">
    <p class="-mt-1 mb-4 text-sm text-white/55">Copy these credentials when the app asks you to sign in.</p>
    <AppLoginDetails v-if="store.credentialPrompt.show" :key="store.credentialPrompt.appId" :app-id="store.credentialPrompt.appId" initially-open @empty="store.continueCredentialLaunch()" />
    <template #footer>
      <div class="flex flex-col gap-3 sm:flex-row">
        <button type="button" class="w-full rounded-lg px-4 py-3 sm:flex-1 glass-button" @click="store.cancelCredentialLaunch()">Cancel</button>
        <button type="button" class="w-full rounded-lg px-4 py-3 font-semibold sm:flex-1 glass-button" @click="store.continueCredentialLaunch()">Continue to app</button>
      </div>
    </template>
  </BaseModal>
</template>
<script setup lang="ts">
import { watch } from 'vue'
import BaseModal from '@/components/BaseModal.vue'
import AppLoginDetails from '@/components/AppLoginDetails.vue'
import { useAppLauncherStore } from '@/stores/appLauncher'
import { useAuthStore } from '@/stores/auth'
const store = useAppLauncherStore()
const auth = useAuthStore()
watch(() => auth.sessionClosed, closed => { if (closed) store.cancelCredentialLaunch() })
</script>
