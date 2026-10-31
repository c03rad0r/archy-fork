<template>
  <div class="space-y-4" data-testid="link-signer-form">
    <div class="flex gap-2" role="tablist" :aria-label="t('signer.link.button')">
      <button
        v-for="m in (['scan', 'paste'] as const)"
        :key="m"
        type="button"
        role="tab"
        :aria-selected="mode === m"
        :disabled="busy"
        class="flex-1 px-3 py-2 rounded-lg text-sm font-medium disabled:opacity-50"
        :class="mode === m ? 'glass-button glass-button-warning' : 'glass-button'"
        :data-testid="`link-signer-mode-${m}`"
        @click="setMode(m)"
      >{{ m === 'scan' ? t('signer.link.modeScan') : t('signer.link.modePaste') }}</button>
    </div>

    <template v-if="mode === 'scan'">
      <form v-if="pairPhase === 'idle'" class="space-y-4" data-testid="link-signer-scan-form" @submit.prevent="startScan">
        <p class="text-sm text-white/70">{{ t('signer.link.scanIntro') }}</p>
        <div>
          <label for="link-signer-name" class="block text-sm font-medium text-white/80 mb-2">{{ t('signer.link.nameLabel') }}</label>
          <input
            id="link-signer-name"
            v-model="name"
            type="text"
            maxlength="100"
            autocomplete="off"
            data-controller-no-submit
            :disabled="starting"
            class="w-full px-3 py-2 rounded-lg bg-white/10 text-white border border-white/20 focus:border-orange-500 focus:ring-1 focus:ring-orange-500"
          />
        </div>
        <p v-if="pairError" class="text-sm text-red-400" role="alert" data-testid="link-signer-pair-error">{{ pairError }}</p>
        <div class="flex gap-3">
          <button
            type="submit"
            :disabled="starting || !name.trim()"
            class="flex-1 px-4 py-2 rounded-lg glass-button glass-button-warning font-medium disabled:opacity-50 disabled:cursor-not-allowed"
            data-testid="link-signer-show-code"
          >{{ starting ? t('signer.link.preparing') : t('signer.link.showCode') }}</button>
          <button v-if="cancelLabel" type="button" class="px-4 py-2 rounded-lg glass-button font-medium" @click="emit('cancel')">{{ cancelLabel }}</button>
        </div>
      </form>

      <div v-else class="space-y-4" data-testid="link-signer-pairing">
        <template v-if="pairPhase === 'waiting'">
          <p class="text-sm text-white/70">{{ t('signer.link.scanInstructions') }}</p>
          <div class="flex justify-center">
            <img
              v-if="qr"
              :src="qr"
              :alt="t('signer.link.qrAlt')"
              width="240"
              height="240"
              class="rounded-lg bg-white"
              data-testid="link-signer-qr"
            />
          </div>
          <div>
            <label for="link-signer-pair-uri" class="block text-sm font-medium text-white/80 mb-2">{{ t('signer.link.uriLabel') }}</label>
            <div class="relative">
              <input
                id="link-signer-pair-uri"
                :value="pairUri"
                readonly
                :type="reveal ? 'text' : 'password'"
                name="signer-pair-link"
                autocomplete="off"
                autocapitalize="off"
                spellcheck="false"
                data-lpignore="true"
                data-1p-ignore
                data-form-type="other"
                data-controller-no-submit
                class="w-full pl-3 pr-16 py-2 rounded-lg bg-white/10 text-white font-mono text-sm border border-white/20"
              />
              <button
                type="button"
                class="absolute inset-y-0 right-0 px-3 text-xs text-white/70 hover:text-white"
                data-testid="link-signer-pair-reveal"
                :aria-pressed="reveal"
                :aria-label="reveal ? t('signer.link.hide') : t('signer.link.show')"
                @click="reveal = !reveal"
              >{{ reveal ? t('signer.link.hide') : t('signer.link.show') }}</button>
            </div>
          </div>
          <button type="button" class="w-full px-4 py-2 rounded-lg glass-button font-medium" data-testid="link-signer-copy" @click="copyLink">
            {{ copied ? t('signer.link.copied') : t('signer.link.copy') }}
          </button>
          <p class="text-sm text-orange-200" role="status" data-testid="link-signer-pair-waiting">{{ t('signer.link.waitingScan') }}</p>
          <button type="button" class="w-full px-4 py-2 rounded-lg glass-button font-medium" data-testid="link-signer-pair-cancel" @click="cancelPairing">{{ t('common.cancel') }}</button>
        </template>
        <template v-else>
          <p class="text-sm text-red-400" role="alert" data-testid="link-signer-pair-error">{{ pairError }}</p>
          <button type="button" class="w-full px-4 py-2 rounded-lg glass-button glass-button-warning font-medium" data-testid="link-signer-new-code" @click="startScan">{{ t('signer.link.newCode') }}</button>
        </template>
      </div>
    </template>

    <form v-if="mode === 'paste'" class="space-y-4" data-testid="link-signer-paste-form" @submit.prevent="link">
      <p class="text-sm text-white/70">{{ t('signer.link.intro') }}</p>
      <div>
        <label for="link-signer-uri" class="block text-sm font-medium text-white/80 mb-2">{{ t('signer.link.uriLabel') }}</label>
        <div class="relative">
          <input
            id="link-signer-uri"
            v-model="bunkerUri"
            :type="reveal ? 'text' : 'password'"
            name="signer-link"
            autocomplete="off"
            autocapitalize="off"
            spellcheck="false"
            data-lpignore="true"
            data-1p-ignore
            data-form-type="other"
            placeholder="bunker://…"
            data-controller-no-submit
            :disabled="busy"
            class="w-full pl-3 pr-16 py-2 rounded-lg bg-white/10 text-white font-mono text-sm border border-white/20 focus:border-orange-500 focus:ring-1 focus:ring-orange-500"
          />
          <button
            type="button"
            class="absolute inset-y-0 right-0 px-3 text-xs text-white/70 hover:text-white"
            data-testid="link-signer-reveal"
            :aria-pressed="reveal"
            :aria-label="reveal ? t('signer.link.hide') : t('signer.link.show')"
            @click="reveal = !reveal"
          >{{ reveal ? t('signer.link.hide') : t('signer.link.show') }}</button>
        </div>
      </div>
      <div>
        <label for="link-signer-name" class="block text-sm font-medium text-white/80 mb-2">{{ t('signer.link.nameLabel') }}</label>
        <input
          id="link-signer-name"
          v-model="name"
          type="text"
          maxlength="100"
          autocomplete="off"
          data-controller-no-submit
          :disabled="busy"
          class="w-full px-3 py-2 rounded-lg bg-white/10 text-white border border-white/20 focus:border-orange-500 focus:ring-1 focus:ring-orange-500"
        />
      </div>
      <p v-if="busy" class="text-sm text-orange-200" role="status" data-testid="link-signer-waiting">{{ t('signer.link.waiting') }}</p>
      <p v-if="error" class="text-sm text-red-400" role="alert">{{ error }}</p>
      <div class="flex gap-3">
        <button
          type="submit"
          :disabled="busy || !canSubmit"
          class="flex-1 px-4 py-2 rounded-lg glass-button glass-button-warning font-medium disabled:opacity-50 disabled:cursor-not-allowed"
        >{{ busy ? t('signer.link.linking') : (submitLabel || t('signer.link.submit')) }}</button>
        <button
          v-if="cancelLabel"
          type="button"
          :disabled="busy"
          class="px-4 py-2 rounded-lg glass-button font-medium disabled:opacity-50"
          @click="emit('cancel')"
        >{{ cancelLabel }}</button>
      </div>
    </form>
  </div>
</template>

<script setup lang="ts">
import { computed, onBeforeUnmount, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import QRCode from 'qrcode'
import { NoPairingRelayError, PAIRING_LIFETIME_MS, signerApi, type LinkedIdentity } from '@/api/signer-login'
import { safeClipboardWrite } from '@/views/web5/utils'

withDefaults(defineProps<{ submitLabel?: string; cancelLabel?: string }>(), {
  submitLabel: '',
  cancelLabel: '',
})
const emit = defineEmits<{ linked: [identity: LinkedIdentity]; cancel: [] }>()
const { t } = useI18n()

/** Gap between polls; each poll itself waits up to ten seconds on the node. */
const POLL_GAP_MS = 1500
/** Consecutive failed polls tolerated before the pairing is given up on. */
const MAX_POLL_FAILURES = 3

const mode = ref<'scan' | 'paste'>('scan')
const bunkerUri = ref('')
const name = ref(t('signer.link.defaultName'))
const reveal = ref(false)
const busy = ref(false)
const error = ref('')

const canSubmit = computed(() => bunkerUri.value.trim().startsWith('bunker://') && name.value.trim().length > 0)

async function link() {
  if (busy.value || !canSubmit.value) return
  busy.value = true
  error.value = ''
  try {
    const identity = await signerApi.linkBunker(bunkerUri.value.trim(), name.value.trim())
    bunkerUri.value = ''
    reveal.value = false
    emit('linked', identity)
  } catch (err) {
    const msg = err instanceof Error ? err.message : ''
    error.value = /timeout/i.test(msg) ? t('signer.link.timeout') : msg || t('signer.link.failed')
  } finally {
    busy.value = false
  }
}

type PairPhase = 'idle' | 'waiting' | 'failed'
const pairPhase = ref<PairPhase>('idle')
const starting = ref(false)
const pairUri = ref('')
const pairError = ref('')
const qr = ref('')
const copied = ref(false)

// Bumped whenever a pairing ends or is abandoned, so a late reply is dropped.
let session = 0
let controller: AbortController | null = null
let expiryTimer: ReturnType<typeof setTimeout> | undefined
let gapTimer: ReturnType<typeof setTimeout> | undefined
let wake: (() => void) | undefined
let copiedTimer: ReturnType<typeof setTimeout> | undefined

function stopPolling() {
  session++
  controller?.abort()
  controller = null
  clearTimeout(expiryTimer)
  clearTimeout(gapTimer)
  wake?.()
  wake = undefined
}

function resetPairing() {
  stopPolling()
  pairPhase.value = 'idle'
  starting.value = false
  pairUri.value = ''
  qr.value = ''
  pairError.value = ''
  reveal.value = false
}

function setMode(next: 'scan' | 'paste') {
  if (busy.value || mode.value === next) return
  resetPairing()
  error.value = ''
  reveal.value = false
  mode.value = next
}

function failPairing(message: string) {
  stopPolling()
  pairError.value = message
  pairPhase.value = 'failed'
}

function pause(ms: number): Promise<void> {
  return new Promise(resolve => {
    wake = resolve
    gapTimer = setTimeout(resolve, ms)
  })
}

async function startScan() {
  if (starting.value || !name.value.trim()) return
  resetPairing()
  starting.value = true
  const mine = session
  try {
    const pairing = await signerApi.linkNostrconnectStart(name.value.trim())
    if (mine !== session) return
    pairUri.value = pairing.uri
    try {
      qr.value = await QRCode.toDataURL(pairing.uri, { margin: 2, width: 240 })
    } catch {
      qr.value = '' // the link and Copy button still work
    }
    if (mine !== session) return
    pairPhase.value = 'waiting'
    expiryTimer = setTimeout(() => void expire(pairing.pairing_id, mine), PAIRING_LIFETIME_MS)
    void poll(pairing.pairing_id, mine)
  } catch (err) {
    if (mine !== session) return
    const msg = err instanceof Error ? err.message : ''
    if (err instanceof NoPairingRelayError) {
      // Nothing to scan without a relay: pasting a link still works.
      mode.value = 'paste'
      error.value = t('signer.link.noRelay')
    } else {
      pairError.value = msg || t('signer.link.failed')
    }
  } finally {
    if (mine === session) starting.value = false
  }
}

/** The code's time is up. The signer may have connected during the last
 *  poll gap, so ask once more before saying it expired. */
async function expire(pairingId: string, mine: number) {
  if (mine !== session) return
  stopPolling()
  const last = ++session
  try {
    const res = await signerApi.linkNostrconnectFinish(pairingId)
    if (last !== session) return
    if (res.status === 'linked') {
      resetPairing()
      emit('linked', res.identity)
      return
    }
  } catch {
    if (last !== session) return
  }
  failPairing(t('signer.link.pairExpired'))
}

async function poll(pairingId: string, mine: number) {
  controller = new AbortController()
  let failures = 0
  while (mine === session) {
    try {
      const res = await signerApi.linkNostrconnectFinish(pairingId, controller.signal)
      if (mine !== session) return
      failures = 0
      if (res.status === 'linked') {
        resetPairing()
        emit('linked', res.identity)
        return
      }
    } catch (err) {
      if (mine !== session) return
      const msg = err instanceof Error ? err.message : ''
      // A slow poll is not a failed pairing: the expiry timer bounds the wait.
      if (!/timeout/i.test(msg) && ++failures >= MAX_POLL_FAILURES) return failPairing(msg || t('signer.link.pairFailed'))
    }
    await pause(POLL_GAP_MS)
  }
}

/** Abandons the pairing: the node's copy simply lapses. */
function cancelPairing() {
  resetPairing()
}

async function copyLink() {
  await safeClipboardWrite(pairUri.value)
  copied.value = true
  clearTimeout(copiedTimer)
  copiedTimer = setTimeout(() => { copied.value = false }, 2000)
}

onBeforeUnmount(() => {
  stopPolling()
  clearTimeout(copiedTimer)
})
</script>
