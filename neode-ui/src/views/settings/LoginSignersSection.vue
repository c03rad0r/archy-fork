<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { MAX_LOGIN_SIGNERS, signerApi, signerLoginAllowedHere, type EnrolFinish, type LoginSigner, type SignerAttemptRecord, type SignerStatus } from '@/api/signer-login'
import { rpcClient } from '@/api/rpc-client'
import { useSignerApproval } from '@/composables/useSignerApproval'
import SignerEnrolProgress from '@/components/signer/SignerEnrolProgress.vue'
import type { ManagedIdentity } from '@/views/web5/types'

const { t } = useI18n()

const signers = ref<LoginSigner[]>([])
const linkedIdentities = ref<ManagedIdentity[]>([])
const loadError = ref('')
/** The signer methods are admin-only: anyone else just doesn't see the section. */
const forbidden = ref(false)
const status = ref<SignerStatus | null>(null)
const portOk = signerLoginAllowedHere()

const showAdd = ref(false)
const addIdentityId = ref('')
const addPassword = ref('')
const addError = ref('')
const addStarted = ref(false)

const removeTarget = ref<LoginSigner | null>(null)
const removePassword = ref('')
const removeError = ref('')
const removing = ref(false)

const approval = useSignerApproval<EnrolFinish>(
  () => signerApi.enrolStart(addIdentityId.value, addPassword.value),
  (attemptId, signal) => signerApi.enrolFinish(attemptId, signal),
  'enrolled',
  { enrol: true },
)

// The node takes up to MAX_LOGIN_SIGNERS; any one of them logs in.
const canAdd = computed(() => signers.value.length < MAX_LOGIN_SIGNERS)
/** Linked identities not yet enrolled, which are the ones that can be added. */
const addable = computed(() => linkedIdentities.value.filter(i => !signers.value.some(s => s.identity_id === i.id)))
const recentNewestFirst = computed(() => [...(status.value?.recent ?? [])].reverse())
const pausedUntil = computed(() => status.value?.paused_until != null
  ? new Date(status.value.paused_until * 1000).toLocaleTimeString()
  : '')

function outcomeLabel(outcome: string): string {
  const key = `signer.outcome.${outcome}`
  const label = t(key)
  return label === key ? outcome : label
}

/** Which signer approved a login, by its name in the list. */
function approvedBy(a: SignerAttemptRecord): string {
  if (a.outcome !== 'approved' || !a.identity_id) return ''
  const name = signers.value.find(s => s.identity_id === a.identity_id)?.name
  return name || t('signer.settings.removedSigner')
}

function formatAt(at: number): string {
  return new Date(at * 1000).toLocaleString()
}

async function load() {
  try {
    signers.value = await signerApi.list()
    loadError.value = ''
    status.value = await signerApi.status().catch(() => null)
  } catch (e) {
    const msg = e instanceof Error ? e.message : ''
    if (/forbidden|insufficient/i.test(msg)) forbidden.value = true
    else loadError.value = msg || t('signer.settings.loadFailed')
  }
}

async function loadLinked() {
  try {
    const res = await rpcClient.call<{ identities: ManagedIdentity[] }>({ method: 'identity.list' })
    linkedIdentities.value = (res.identities || []).filter(i => i.origin === 'linked')
    if (!addIdentityId.value) addIdentityId.value = addable.value[0]?.id ?? ''
  } catch {
    linkedIdentities.value = []
  }
}

function openAdd() {
  showAdd.value = true
  addStarted.value = false
  addPassword.value = ''
  addError.value = ''
  addIdentityId.value = ''
  approval.reset()
  void loadLinked()
}

async function startAdd() {
  if (!addIdentityId.value || !addPassword.value) return
  addStarted.value = true
  addError.value = ''
  const res = await approval.run()
  if (res) {
    addPassword.value = ''
    await load()
  } else if (approval.phase.value === 'failed' && !approval.reachedWaiting.value) {
    // Refused before the signer was asked (wrong password, busy): back to the form.
    addStarted.value = false
    addError.value = approval.error.value
  }
}

// An enrolment that went through after the owner cancelled still has to show up.
watch(() => approval.late.value, (late) => { if (late?.ok) void load() })

/** Cancel while the signer is being asked only hides the prompt; close ends it. */
function cancelOrClose() {
  if (approval.phase.value === 'waiting' || approval.phase.value === 'starting') {
    approval.cancel()
    return
  }
  closeAdd()
}

function closeAdd() {
  approval.reset()
  showAdd.value = false
  addPassword.value = ''
  addStarted.value = false
  void load()
}

function openRemove(signer: LoginSigner) {
  removeTarget.value = signer
  removePassword.value = ''
  removeError.value = ''
}

function closeRemove() {
  removeTarget.value = null
  removePassword.value = ''
  removeError.value = ''
}

async function confirmRemove() {
  if (!removeTarget.value || !removePassword.value || removing.value) return
  removing.value = true
  removeError.value = ''
  try {
    await signerApi.remove(removeTarget.value.identity_id, removePassword.value)
    closeRemove()
    await load()
  } catch (e) {
    removeError.value = e instanceof Error ? e.message : t('signer.settings.removeFailed')
  } finally {
    removing.value = false
  }
}

function shortKey(pubkey: string): string {
  return pubkey.length > 16 ? `${pubkey.slice(0, 8)}…${pubkey.slice(-6)}` : pubkey
}

defineExpose({ load })
load()
</script>

<template>
  <div v-if="!forbidden" class="mb-6" data-testid="login-signers">
    <div class="flex items-center justify-between mb-3">
      <div class="flex items-center gap-3">
        <svg class="w-5 h-5 text-white/70" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M15 7a2 2 0 012 2m4 0a6 6 0 01-7.743 5.743L11 17H9v2H7v2H4a1 1 0 01-1-1v-2.586a1 1 0 01.293-.707l5.964-5.964A6 6 0 1121 9z" />
        </svg>
        <div>
          <p class="text-sm font-medium text-white/90">{{ t('signer.settings.title') }}</p>
          <p class="text-xs text-white/50">{{ t('signer.settings.desc') }}</p>
        </div>
      </div>
      <span
        class="text-xs font-semibold px-2 py-1 rounded-full"
        :class="signers.length ? 'status-success' : 'bg-white/10 text-white/50'"
      >{{ signers.length ? t('common.enabled') : t('signer.settings.none') }}</span>
    </div>

    <p v-if="loadError" class="text-sm text-red-400 mb-2" role="alert">{{ loadError }}</p>

    <ul v-if="signers.length" class="space-y-2 mb-3">
      <li
        v-for="s in signers"
        :key="s.identity_id"
        class="flex items-center justify-between gap-3 p-3 rounded-lg bg-white/[0.08]"
        data-testid="login-signer-row"
      >
        <div class="min-w-0">
          <p class="text-sm font-medium text-white truncate">{{ s.name }}</p>
          <p class="text-xs font-mono text-white/45 truncate" :title="s.pubkey">{{ shortKey(s.pubkey) }}</p>
        </div>
        <button class="glass-button glass-button-danger px-3 py-1.5 rounded-lg text-sm" @click="openRemove(s)">{{ t('signer.settings.remove') }}</button>
      </li>
    </ul>

    <div v-if="status && (status.paused_until != null || status.recent.length)" class="mb-3" data-testid="signer-attempts">
      <p v-if="status.paused_until != null" class="text-sm text-yellow-200 mb-2" data-testid="signer-paused">
        {{ t('signer.settings.pausedUntil', { time: pausedUntil }) }}
      </p>
      <p class="text-xs font-medium text-white/60 mb-1">{{ t('signer.settings.recent') }}</p>
      <ul class="space-y-1">
        <li v-for="(a, i) in recentNewestFirst" :key="i" class="flex justify-between gap-3 text-xs text-white/70" data-testid="signer-attempt-row">
          <span>{{ outcomeLabel(a.outcome) }}<template v-if="approvedBy(a)"> · <span data-testid="signer-attempt-by">{{ approvedBy(a) }}</span></template></span>
          <span class="font-mono text-white/45 truncate">{{ a.ip ?? t('signer.outcome.unknownIp') }} · {{ formatAt(a.at) }}</span>
        </li>
      </ul>
    </div>

    <template v-if="canAdd">
      <p v-if="!portOk" class="text-sm text-white/60" data-testid="signer-wrong-port">{{ t('signer.settings.wrongPort') }}</p>
      <button
        v-else
        class="w-full sm:w-auto sm:ml-auto flex items-center justify-center gap-2 px-4 py-2 rounded-lg glass-button glass-button-warning font-medium"
        data-testid="add-login-signer"
        @click="openAdd"
      >{{ signers.length ? t('signer.settings.addAnother') : t('signer.settings.add') }}</button>
    </template>
    <p v-else class="text-sm text-white/60" data-testid="signer-limit">{{ t('signer.settings.limit', { max: MAX_LOGIN_SIGNERS }) }}</p>
  </div>

  <Teleport to="body">
    <div
      v-if="showAdd"
      class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 backdrop-blur-md"
      @click.self="addStarted || closeAdd()"
      @keydown.escape="cancelOrClose"
    >
      <div class="glass-card p-6 max-w-md w-full" role="dialog" aria-modal="true" aria-labelledby="add-login-signer-title">
        <h3 id="add-login-signer-title" class="text-lg font-semibold text-white mb-2">{{ t('signer.settings.addTitle') }}</h3>

        <template v-if="!addStarted">
          <p class="text-white/60 text-sm mb-4">{{ t('signer.settings.addDesc') }}</p>
          <p v-if="!linkedIdentities.length" class="text-sm text-white/60 mb-4" data-testid="no-linked-identities">
            {{ t('signer.settings.noLinked') }}
          </p>
          <p v-else-if="!addable.length" class="text-sm text-white/60 mb-4" data-testid="all-linked-enrolled">
            {{ t('signer.settings.allEnrolled') }}
          </p>
          <form v-else class="space-y-4" @submit.prevent="startAdd">
            <div>
              <label for="add-signer-identity" class="block text-sm font-medium text-white/80 mb-2">{{ t('signer.settings.pick') }}</label>
              <select
                id="add-signer-identity"
                v-model="addIdentityId"
                class="w-full px-3 py-2 rounded-lg bg-white/10 text-white border border-white/20 focus:border-orange-500 focus:ring-1 focus:ring-orange-500"
              >
                <option v-for="i in addable" :key="i.id" :value="i.id" class="text-black">{{ i.name }}</option>
              </select>
            </div>
            <div>
              <label for="add-signer-password" class="block text-sm font-medium text-white/80 mb-2">{{ t('signer.settings.password') }}</label>
              <input
                id="add-signer-password"
                v-model="addPassword"
                type="password"
                required
                autocomplete="current-password"
                class="w-full px-3 py-2 rounded-lg bg-white/10 text-white border border-white/20 focus:border-orange-500 focus:ring-1 focus:ring-orange-500"
              />
            </div>
            <p v-if="addError" class="text-sm text-red-400" role="alert">{{ addError }}</p>
            <div class="flex gap-3">
              <button
                type="submit"
                :disabled="!addIdentityId || !addPassword"
                class="flex-1 px-4 py-2 rounded-lg bg-orange-500 text-white font-medium hover:bg-orange-600 disabled:opacity-50 disabled:cursor-not-allowed transition-colors"
              >{{ t('common.continue') }}</button>
              <button type="button" class="px-4 py-2 rounded-lg bg-white/10 text-white font-medium hover:bg-white/20 transition-colors" @click="closeAdd">{{ t('common.cancel') }}</button>
            </div>
          </form>
          <button v-if="!addable.length" class="w-full px-4 py-2 rounded-lg bg-white/10 text-white font-medium hover:bg-white/20 transition-colors" @click="closeAdd">{{ t('signer.settings.close') }}</button>
        </template>

        <template v-else>
          <div class="my-4">
            <SignerEnrolProgress :approval="approval" />
          </div>
          <button
            class="w-full px-4 py-2 rounded-lg bg-white/10 text-white font-medium hover:bg-white/20 transition-colors"
            data-testid="add-login-signer-close"
            @click="cancelOrClose"
          >{{ approval.phase.value === 'waiting' || approval.phase.value === 'starting' ? t('common.cancel') : (approval.phase.value === 'approved' || approval.late.value?.ok ? t('signer.settings.done') : t('signer.settings.close')) }}</button>
        </template>
      </div>
    </div>
  </Teleport>

  <Teleport to="body">
    <div
      v-if="removeTarget"
      class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 backdrop-blur-md"
      @click.self="closeRemove"
      @keydown.escape="closeRemove"
    >
      <div class="glass-card p-6 max-w-md w-full" role="dialog" aria-modal="true" aria-labelledby="remove-login-signer-title">
        <h3 id="remove-login-signer-title" class="text-lg font-semibold text-white mb-2">{{ t('signer.settings.removeTitle') }}</h3>
        <p class="text-white/60 text-sm mb-4">{{ t('signer.settings.removeDesc', { name: removeTarget.name }) }}</p>
        <form class="space-y-4" @submit.prevent="confirmRemove">
          <input
            v-model="removePassword"
            type="password"
            required
            autocomplete="current-password"
            :aria-label="t('signer.settings.password')"
            class="w-full px-3 py-2 rounded-lg bg-white/10 text-white border border-white/20 focus:border-orange-500 focus:ring-1 focus:ring-orange-500"
          />
          <p v-if="removeError" class="text-sm text-red-400" role="alert">{{ removeError }}</p>
          <div class="flex gap-3">
            <button
              type="submit"
              :disabled="removing || !removePassword"
              class="flex-1 px-4 py-2 rounded-lg bg-red-500 text-white font-medium hover:bg-red-600 disabled:opacity-50 disabled:cursor-not-allowed transition-colors"
            >{{ removing ? t('signer.settings.removing') : t('signer.settings.remove') }}</button>
            <button type="button" class="px-4 py-2 rounded-lg bg-white/10 text-white font-medium hover:bg-white/20 transition-colors" @click="closeRemove">{{ t('common.cancel') }}</button>
          </div>
        </form>
      </div>
    </div>
  </Teleport>
</template>
