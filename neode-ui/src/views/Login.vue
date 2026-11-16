<template>
  <div class="login-viewport flex items-center justify-center p-4 relative z-10 login-fly-perspective">
    <div class="w-full max-w-md relative z-20">
      <!-- Login Card - flies towards user on success -->
      <div
        class="glass-card p-8 pt-20 relative login-card overflow-visible"
        :class="{ 'login-fly-towards': whooshAway }"
      >
        <!-- Logo - half in, half out of container -->
        <div class="absolute -top-10 left-1/2 -translate-x-1/2 z-10">
          <div class="logo-gradient-border w-20 h-20">
            <AnimatedLogo no-border fit />
          </div>
        </div>

        <!-- Title -->
        <h1 class="text-2xl font-semibold text-white/96 text-center mb-8 drop-shadow-[0_2px_6px_rgba(0,0,0,0.4)]">
          <span v-if="isCheckingSetup">&nbsp;</span>
          <span v-else-if="isSetupMode && !isSetup">{{ t('login.setupTitle') }}</span>
          <span v-else>{{ t('login.title') }}</span>
        </h1>

        <!-- Server Startup Progress -->
        <div v-if="!serverReady" class="mb-6" role="status" aria-live="polite">
          <div class="flex items-center justify-center gap-2 mb-3">
            <svg class="animate-spin h-4 w-4 text-orange-400" aria-hidden="true" xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24">
              <circle class="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" stroke-width="4"></circle>
              <path class="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4zm2 5.291A7.962 7.962 0 014 12H0c0 3.042 1.135 5.824 3 7.938l3-2.647z"></path>
            </svg>
            <span class="text-sm text-white/60">{{ t('login.serverStarting') }}</span>
          </div>
          <div class="startup-progress-track">
            <div class="startup-progress-bar" :style="{ width: startupProgress + '%' }"></div>
          </div>
        </div>

        <!-- Error Message -->
        <div v-if="error" role="alert" class="mb-4 p-3 bg-red-500/20 border border-red-500/40 rounded-lg text-red-200 text-sm">
          {{ error }}
        </div>

        <!-- Checking setup state -->
        <div v-if="isCheckingSetup" class="flex items-center justify-center py-8">
          <svg class="animate-spin h-6 w-6 text-white/40" xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24">
            <circle class="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" stroke-width="4"></circle>
            <path class="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4zm2 5.291A7.962 7.962 0 014 12H0c0 3.042 1.135 5.824 3 7.938l3-2.647z"></path>
          </svg>
        </div>

        <!-- After setup: optional signer step (password is held in memory for it only) -->
        <ConnectSignerStep v-else-if="connectingSigner" :password="password.trim()" @done="finishConnectSigner" />

        <!-- Setup Mode: Password Setup -->
        <template v-else-if="isSetupMode && !isSetup">
          <div class="mb-4 p-4 bg-white/5 border border-white/10 rounded-lg text-white/80 text-sm">
            <p class="mb-2">Create a password to secure your Archipelago node.</p>
            <p class="text-white/60 text-xs">This password will be required to access your node.</p>
          </div>

          <div class="mb-4">
            <label for="setup-password" class="block text-sm font-medium text-white/80 mb-2">
              {{ t('login.password') }}
            </label>
            <PasswordRevealInput
              id="setup-password"
              v-model="password"
              autocomplete="new-password"
              data-form-type="other"
              data-controller-no-submit
              input-class="w-full px-4 py-3 pr-12 bg-transparent border border-white/20 rounded-lg text-white placeholder-white/40 focus:outline-none focus:border-white/40 focus:ring-1 focus:ring-white/20 transition-colors"
              :placeholder="t('login.enterPasswordSetup')"
              @keydown.enter="confirmPasswordInputRef?.focus()"
              @input="error = null"
              :disabled="loading || formDisabled"
            />
          </div>

          <div class="mb-6">
            <label for="setup-confirm-password" class="block text-sm font-medium text-white/80 mb-2">
              {{ t('login.confirmPassword') }}
            </label>
            <PasswordRevealInput
              id="setup-confirm-password"
              ref="confirmPasswordInputRef"
              :aria-invalid="!!confirmPassword && password !== confirmPassword"
              :aria-describedby="confirmPassword && password !== confirmPassword ? 'setup-password-mismatch' : undefined"
              v-model="confirmPassword"
              autocomplete="new-password"
              data-form-type="other"
              data-controller-no-submit
              input-class="w-full px-4 py-3 pr-12 bg-transparent border border-white/20 rounded-lg text-white placeholder-white/40 focus:outline-none focus:border-white/40 focus:ring-1 focus:ring-white/20 transition-colors"
              :placeholder="t('login.confirmPasswordPlaceholder')"
              @keydown.enter="handleSetupWithSound"
              @input="error = null"
              :disabled="loading || formDisabled"
            />
            <p v-if="confirmPassword && password !== confirmPassword" id="setup-password-mismatch" role="status" class="mt-2 text-sm text-red-300">{{ t('login.errorMismatch') }}</p>
          </div>

          <button
            @click="handleSetupWithSound"
            :disabled="loading || formDisabled"
            class="w-full glass-button px-6 py-3 rounded-lg font-medium transition-all hover:bg-black/70 hover:border-white/30 disabled:opacity-50 disabled:cursor-not-allowed"
            :class="{ 'opacity-60': !password || password.length < 8 || password !== confirmPassword }"
          >
            <span v-if="!loading">{{ t('login.setupButton') }}</span>
            <span v-else class="flex items-center justify-center">
              <svg class="animate-spin h-5 w-5 mr-2" xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24">
                <circle class="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" stroke-width="4"></circle>
                <path class="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4zm2 5.291A7.962 7.962 0 014 12H0c0 3.042 1.135 5.824 3 7.938l3-2.647z"></path>
              </svg>
              {{ t('login.settingUp') }}
            </span>
          </button>
        </template>

        <!-- TOTP Verification Step -->
        <template v-else-if="requiresTotp">
          <div class="mb-6 text-center">
            <svg xmlns="http://www.w3.org/2000/svg" class="w-12 h-12 mx-auto mb-3 text-orange-400" fill="none" viewBox="0 0 24 24" stroke="currentColor" stroke-width="1.5">
              <path stroke-linecap="round" stroke-linejoin="round" d="M9 12.75L11.25 15 15 9.75m-3-7.036A11.959 11.959 0 013.598 6 11.99 11.99 0 003 9.749c0 5.592 3.824 10.29 9 11.623 5.176-1.332 9-6.03 9-11.622 0-1.31-.21-2.571-.598-3.751h-.152c-3.196 0-6.1-1.248-8.25-3.285z" />
            </svg>
            <p class="text-white/80 text-sm mb-1">{{ t('login.twoFactorTitle') }}</p>
            <p class="text-white/50 text-xs">{{ t('login.totpInstruction') }}</p>
          </div>

          <div class="mb-4">
            <input
              ref="totpInputRef"
              v-model="totpCode"
              type="text"
              inputmode="numeric"
              pattern="[0-9]*"
              maxlength="8"
              autocomplete="one-time-code"
              data-controller-no-submit
              :aria-label="t('login.totpLabel')"
              class="w-full px-4 py-3 bg-transparent border border-white/20 rounded-lg text-white text-center text-2xl tracking-[0.5em] placeholder-white/40 focus:outline-none focus:border-orange-400/60 focus:ring-1 focus:ring-orange-400/30 transition-colors"
              :placeholder="useBackupCode ? 'XXXX-XXXX' : '000000'"
              @keyup.enter="handleTotpVerify"
              :disabled="loading"
            />
          </div>

          <button
            @click="handleTotpVerify"
            :disabled="loading || !totpCode"
            class="w-full glass-button px-6 py-3 rounded-lg font-medium transition-all hover:bg-black/70 hover:border-white/30 disabled:opacity-50 disabled:cursor-not-allowed mb-3"
          >
            <span v-if="!loading">{{ t('login.verifyButton') }}</span>
            <span v-else class="flex items-center justify-center">
              <svg class="animate-spin h-5 w-5 mr-2" xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24">
                <circle class="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" stroke-width="4"></circle>
                <path class="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4zm2 5.291A7.962 7.962 0 014 12H0c0 3.042 1.135 5.824 3 7.938l3-2.647z"></path>
              </svg>
              {{ t('login.verifying') }}
            </span>
          </button>

          <button
            @click="useBackupCode = !useBackupCode; totpCode = ''"
            class="w-full text-white/50 text-sm hover:text-white/70 transition-colors py-2"
          >
            {{ useBackupCode ? t('login.useAuthCode') : t('login.useBackupCode') }}
          </button>

          <!-- On a 2FA node the signer stands in for the code, after the password -->
          <div v-if="totpSigner" class="mt-3 pt-4 border-t border-white/10" data-testid="totp-signer">
            <SignerLoginPanel
              :approval="signerApproval"
              :label="t('signer.login.approveInstead')"
              :disabled="loading"
              :late-approved="lateSignerApproved"
              @start="handleSignerLogin"
              @cancel="cancelSignerLogin"
              @continue="enterDashboardAfterSigner()"
              @signout="signOutBrowser"
            />
          </div>
        </template>

        <!-- Normal Login Mode -->
        <template v-else>
          <!-- Demo credential hint -->
          <div v-if="isDemo" class="mb-4 p-3 bg-orange-500/15 border border-orange-400/30 rounded-lg text-orange-100 text-sm text-center">
            🎮 Demo mode — Password: <span class="font-mono font-semibold">{{ DEMO_PASSWORD }}</span>
          </div>
          <p v-if="installerPasswordPending" class="mb-4 text-sm text-white/70 text-center">Log in with the password you chose during installation. You can add a signer next.</p>

          <!-- All auth inputs opt out of controller-nav's Enter→click-next-button
               pattern (data-controller-no-submit): they submit via their own Enter
               handlers, and while the submit button is still disabled the "next
               focusable" is Replay Intro — the companion's auto-login injects
               Enter before Vue re-enables the button, which replayed the intro
               in a loop on every app connect. -->
          <div class="mb-6">
            <label for="login-password" class="block text-sm font-medium text-white/80 mb-2">
              {{ t('login.password') }}
            </label>
            <PasswordRevealInput
              id="login-password"
              v-model="password"
              autocomplete="current-password"
              data-form-type="other"
              data-controller-no-submit
              input-class="w-full px-4 py-3 pr-12 bg-transparent border border-white/20 rounded-lg text-white placeholder-white/40 focus:outline-none focus:border-white/40 focus:ring-1 focus:ring-white/20 transition-colors"
              :placeholder="t('login.enterPasswordPlaceholder')"
              @keydown.enter="handleLoginWithSound"
              :disabled="loading || formDisabled"
            />
          </div>

          <button
            @click="handleLoginWithSound"
            data-testid="password-login-button"
            :disabled="loading || formDisabled || !password"
            class="w-full glass-button px-6 py-3 rounded-lg font-medium transition-all hover:bg-black/70 hover:border-white/30 disabled:opacity-50 disabled:cursor-not-allowed"
          >
            <span v-if="!loading">{{ t('login.loginButton') }}</span>
            <span v-else class="flex items-center justify-center">
              <svg class="animate-spin h-5 w-5 mr-2" xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24">
                <circle class="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" stroke-width="4"></circle>
                <path class="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4zm2 5.291A7.962 7.962 0 014 12H0c0 3.042 1.135 5.824 3 7.938l3-2.647z"></path>
              </svg>
              {{ t('login.loggingIn') }}
            </span>
          </button>

          <!-- Keep the enrolled signer alternative below the primary Login action. -->
          <div v-if="signerAvailable" class="mt-4" data-testid="signer-login">
            <SignerLoginPanel
              :approval="signerApproval"
              :label="t('signer.login.button')"
              :disabled="loading || formDisabled"
              :late-approved="lateSignerApproved"
              warning
              @start="handleSignerLogin"
              @cancel="cancelSignerLogin"
              @continue="enterDashboardAfterSigner()"
              @signout="signOutBrowser"
            />
          </div>
        </template>

        <!-- Footer Links -->
        <div class="mt-6 text-center text-sm text-white/40">
          {{ t('login.recoveryNote') }}
        </div>
      </div>

      <!-- Replay Intro / Restart Onboarding - Bottom of Page -->
      <div v-if="showDevelopmentControls" class="mt-8 text-center flex items-center justify-center gap-4">
        <button 
          @click="replayIntro" 
          class="text-xs text-white/50 hover:text-white/70 transition-colors underline-offset-2 hover:underline"
        >
          {{ t('login.replayIntro') }}
        </button>
        <template v-if="!isDemo">
          <span class="text-white/30">|</span>
          <button
            @click="restartOnboarding"
            :disabled="isResettingOnboarding"
            class="text-xs transition-colors underline-offset-2 hover:underline disabled:opacity-50 disabled:cursor-not-allowed"
            :class="confirmingRestartOnboarding ? 'text-orange-400 hover:text-orange-300' : 'text-white/50 hover:text-white/70'"
          >
            {{ isResettingOnboarding ? t('login.resetting') : (confirmingRestartOnboarding ? t('login.restartConfirm') : t('login.onboarding')) }}
          </button>
        </template>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { ref, computed, onMounted, onBeforeUnmount } from 'vue'
import PasswordRevealInput from '@/components/PasswordRevealInput.vue'
const showDevelopmentControls = import.meta.env.DEV
import { useRouter, useRoute } from 'vue-router'
import { isLocalRedirect } from '../router'
import { useI18n } from 'vue-i18n'
import AnimatedLogo from '@/components/AnimatedLogo.vue'
import { useAppStore } from '../stores/app'
import ConnectSignerStep from '@/components/signer/ConnectSignerStep.vue'
import SignerLoginPanel from '@/components/signer/SignerLoginPanel.vue'
import { signerApi, signerLoginAllowedHere, type LoginFinish } from '@/api/signer-login'
import { useSignerApproval } from '@/composables/useSignerApproval'
import { recordLogin } from '@/composables/loginRecord'
import { useToast } from '@/composables/useToast'

const { t } = useI18n()
import { useLoginTransitionStore } from '../stores/loginTransition'
import { rpcClient } from '../api/rpc-client'
import { resumeAudioContext, startSynthwave, stopSynthwave, playLoginSuccessWhoosh, playPop } from '@/composables/useLoginSounds'
import { IS_DEMO, DEMO_PASSWORD, clearDemoIntroSeen } from '@/composables/useDemoIntro'

const router = useRouter()
const currentRoute = useRoute()

/** After login, redirect to the intended page or default to home */
const loginRedirectTo = computed(() => {
  const redirect = currentRoute.query.redirect as string
  if (redirect && isLocalRedirect(redirect)) return redirect
  return '/dashboard'
})
const store = useAppStore()
const loginTransition = useLoginTransitionStore()

const isDemo = IS_DEMO
const password = ref(IS_DEMO ? DEMO_PASSWORD : '')
const confirmPassword = ref('')
const loading = ref(false)
const error = ref<string | null>(null)
const isSetup = ref(false)
const installerPasswordPending = ref(false)
const whooshAway = ref(false)
const requiresTotp = ref(false)
const totpCode = ref('')
const useBackupCode = ref(false)
const totpInputRef = ref<HTMLInputElement | null>(null)
const confirmPasswordInputRef = ref<InstanceType<typeof PasswordRevealInput> | null>(null)

// Signer login. `signerAvailable` is the public "a signer is enrolled and there
// is no 2FA" answer; `totpSigner` is set by the password step on a 2FA node.
const signerAvailable = ref(false)
const totpSigner = ref(false)
// The node only accepts signer prompts from the dashboard on port 80 or 443.
const signerPortOk = signerLoginAllowedHere()
const connectingSigner = ref(false)
let signerStartedAt: number | undefined
let completeSignerLogin: (() => Promise<void>) | undefined
const signerApproval = useSignerApproval<LoginFinish>(
  () => signerApi.loginStart(),
  (attemptId, signal) => signerApi.loginFinish(attemptId, signal),
  'approved',
  {
    totp: () => requiresTotp.value,
    // The node stamps the attempt when it starts: remember when that was, to
    // recognise our own approval later in the notice.
    onStarted: () => { signerStartedAt = Math.floor(Date.now() / 1000) },
  },
)
// An approval that arrived after the owner cancelled. The node has already set
// the session cookies, so the page offers to continue instead of navigating.
const lateSignerApproved = computed(() => signerApproval.late.value?.ok === true)

// Server startup state
const serverReady = ref(false)
const serverChecking = ref(true)
const startupProgress = ref(0)
let startupPollTimer: ReturnType<typeof setTimeout> | null = null
let startupProgressInterval: ReturnType<typeof setInterval> | null = null
let startupRevealTimer: ReturnType<typeof setTimeout> | null = null
let finishStartupPoll: (() => void) | null = null
let isUnmounted = false

// Whether we're in setup mode (no password created yet)
const isSetupMode = ref(false)

// Whether we're still checking the setup state (prevents flash of wrong form)
const isCheckingSetup = ref(true)

// Whether the login form should be disabled (server not ready)
const formDisabled = computed(() => !serverReady.value)

async function checkServerHealth(): Promise<boolean> {
  try {
    const response = await fetch('/rpc/v1', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ method: 'server.echo', params: { message: 'ping' } }),
      signal: AbortSignal.timeout(5000),
    })
    // Any HTTP response from backend (200, 401, 403, etc.) means it's up
    // Only 502/503 from nginx means backend isn't running yet
    return response.status !== 502 && response.status !== 503
  } catch {
    return false
  }
}

function pollServerStartup(): Promise<void> {
  return new Promise((resolve) => {
    finishStartupPoll = () => { finishStartupPoll = null; resolve() }
    // Animate progress slowly while waiting
    startupProgressInterval = setInterval(() => {
      if (startupProgress.value < 90) {
        startupProgress.value += Math.random() * 8 + 2
        if (startupProgress.value > 90) startupProgress.value = 90
      }
    }, 600)

    const poll = async () => {
      const healthy = await checkServerHealth()
      if (isUnmounted) return
      if (healthy) {
        if (startupProgressInterval) clearInterval(startupProgressInterval)
        startupProgress.value = 100
        // Brief pause to show 100% before revealing form
        startupRevealTimer = setTimeout(() => {
          startupRevealTimer = null
          if (isUnmounted) return
          serverReady.value = true
          serverChecking.value = false
          finishStartupPoll?.()
        }, 400)
        return
      }
      // Retry in 2s
      startupPollTimer = setTimeout(poll, 2000)
    }

    poll()
  })
}

let unlockHandler: (() => void) | null = null

function removeUnlockListeners() {
  if (unlockHandler) {
    document.removeEventListener('click', unlockHandler)
    document.removeEventListener('touchstart', unlockHandler)
    document.removeEventListener('keydown', unlockHandler)
    unlockHandler = null
  }
}

onBeforeUnmount(() => {
  isUnmounted = true
  removeUnlockListeners()
  if (startupPollTimer) clearTimeout(startupPollTimer)
  if (startupProgressInterval) clearInterval(startupProgressInterval)
  if (startupRevealTimer) clearTimeout(startupRevealTimer)
  finishStartupPoll?.()
  if (confirmRestartTimer) clearTimeout(confirmRestartTimer)
})

onMounted(async () => {
  const fromSplash = sessionStorage.getItem('archipelago_from_splash') === '1'
  if (fromSplash) sessionStorage.removeItem('archipelago_from_splash')
  unlockHandler = () => {
    if (!fromSplash) {
      resumeAudioContext()
      startSynthwave()
    }
    removeUnlockListeners()
  }
  document.addEventListener('click', unlockHandler, { once: true })
  document.addEventListener('touchstart', unlockHandler, { once: true })
  document.addEventListener('keydown', unlockHandler, { once: true })

  // Check server health first
  const healthy = await checkServerHealth()
  if (isUnmounted) return
  if (healthy) {
    serverReady.value = true
    serverChecking.value = false
  } else {
    // Server not ready — start polling with progress bar
    await pollServerStartup()
  }
  if (isUnmounted) return

  // Check if password has been set up — show setup form if not.
  //
  // An RPC failure is NOT evidence of a fresh node: a backend still warming
  // up (or a transient proxy blip) used to land here and flip a
  // fully-onboarded node into "Set Up Your Node" — seen on framework-pt
  // right after a network move (2026-08-15), the same fail-open class
  // RootRedirect fixed for the intro. Fail toward the ordinary login form
  // and keep re-probing until the backend answers; a genuinely fresh node
  // flips to setup the moment the first probe lands (and could not have
  // completed setup against a dead backend anyway).
  try {
    const result = await rpcClient.call<boolean>({ method: 'auth.isSetup', params: {}, timeout: 8000 })
    isSetup.value = Boolean(result)
    installerPasswordPending.value = !isSetup.value && Boolean(await rpcClient.call<boolean>({ method: 'auth.isInstallerPasswordPending', params: {}, timeout: 8000 }))
    isSetupMode.value = !isSetup.value && !installerPasswordPending.value
  } catch {
    isSetup.value = true
    isSetupMode.value = false
    void retrySetupProbe()
  } finally {
    isCheckingSetup.value = false
  }
  if (isSetup.value) void probeSignerLogin()
})

/** Never blocks the password form: any failure just means no signer button. */
async function probeSignerLogin() {
  if (!signerPortOk) return
  try {
    signerAvailable.value = (await signerApi.loginAvailable()) === true
  } catch {
    signerAvailable.value = false
  }
}

/** Re-probe auth.isSetup until it answers, then honour the real state. */
async function retrySetupProbe() {
  for (let i = 0; i < 10; i++) {
    await new Promise((r) => setTimeout(r, Math.min(2000 * (i + 1), 8000)))
    try {
      const result = await rpcClient.call<boolean>({ method: 'auth.isSetup', params: {}, timeout: 8000 })
      isSetup.value = Boolean(result)
      installerPasswordPending.value = !isSetup.value && Boolean(await rpcClient.call<boolean>({ method: 'auth.isInstallerPasswordPending', params: {}, timeout: 8000 }))
      isSetupMode.value = !isSetup.value && !installerPasswordPending.value
      if (isSetup.value) void probeSignerLogin()
      return
    } catch {
      // still unreachable — keep the login form up and try again
    }
  }
}


function handleSetupWithSound() {
  if (!loading.value && password.value && password.value === confirmPassword.value) {
    playPop()
  }
  handleSetup()
}

async function handleSetup() {
  if (!password.value || password.value.length < 8) {
    error.value = t('login.errorMinLength')
    return
  }

  if (password.value !== confirmPassword.value) {
    error.value = t('login.errorMismatch')
    return
  }

  loading.value = true
  error.value = null

  try {
    const setup = await rpcClient.call<true | { success: boolean; ssh_updated: boolean }>({
      method: 'auth.setup', 
      params: { password: password.value.trim() }
    })

    await store.login(password.value.trim())
    if (setup && setup !== true && setup.ssh_updated === false) {
      useToast().action(
        'Your dashboard password is saved, but the SSH password could not be set. Retry in password settings.',
        { label: 'Password settings', onClick: () => { void router.push('/dashboard/settings') } },
        { variant: 'error', duration: 0 },
      )
    }
    // Verify session cookie works before navigating (prevents connection lost on first login)
    try {
      await rpcClient.call({ method: 'server.echo', params: { message: 'session-check' } })
    } catch {
      error.value = 'Setup succeeded but session could not be established. Try refreshing.'
      store.logout()
      return
    }
    // Optional next step: connect a signer. The password stays in memory only
    // until that step ends.
    if (signerPortOk) connectingSigner.value = true
    else await finishConnectSigner()
  } catch (err) {
    whooshAway.value = false
    const msg = err instanceof Error ? err.message : ''
    if (/502|503|Bad Gateway|timeout|fetch|network/i.test(msg)) {
      error.value = t('login.errorServerStarting')
    } else {
      error.value = msg || t('login.errorSetupFailed')
    }
    startSynthwave()
  } finally {
    loading.value = false
  }
}

/** The signer step is over (connected or skipped): forget the password, then
 *  enter the dashboard as the setup always did. */
async function finishConnectSigner() {
  password.value = ''
  confirmPassword.value = ''
  connectingSigner.value = false
  stopSynthwave()
  whooshAway.value = true
  playLoginSuccessWhoosh()
  loginTransition.setJustCompletedOnboarding(true)
  loginTransition.setJustLoggedIn(true)
  // First password setup counts as the first login (video → static rotation).
  try { localStorage.setItem('neode_first_login_done', '1') } catch { /* ignore */ }
  await new Promise(r => setTimeout(r, 520))
  await router.replace(loginRedirectTo.value).catch(() => {
    window.location.href = loginRedirectTo.value
  })
}

function handleLoginWithSound() {
  if (!loading.value && password.value) {
    playPop()
  }
  handleLogin()
}

async function handleLogin() {
  if (!password.value) return

  loading.value = true
  error.value = null

  try {
    const result = await store.login(password.value.trim())
    if (result?.requires_totp) {
      requiresTotp.value = true
      totpSigner.value = result.signer === true && signerPortOk
      loading.value = false
      // Focus the TOTP input after DOM update
      setTimeout(() => totpInputRef.value?.focus(), 100)
      return
    }
    // Verify session cookie works before navigating (prevents login loop on LAN)
    try {
      await rpcClient.call({ method: 'server.echo', params: { message: 'session-check' } })
    } catch {
      error.value = 'Login succeeded but session could not be established. Try clearing cookies and refreshing.'
      store.logout()
      return
    }
    if (installerPasswordPending.value) {
      localStorage.setItem('neode_onboarding_complete', '1')
      if (signerPortOk) {
        connectingSigner.value = true
        return
      }
      await finishConnectSigner()
      return
    }
    stopSynthwave()
    whooshAway.value = true
    playLoginSuccessWhoosh()
    recordLogin(false)
    consumeOnboardingFinale()
    loginTransition.setJustLoggedIn(true)
    await new Promise(r => setTimeout(r, 520))
    await router.replace(loginRedirectTo.value).catch(() => {
      window.location.href = loginRedirectTo.value
    })
  } catch (err) {
    whooshAway.value = false
    const msg = err instanceof Error ? err.message : ''
    if (/502|503|Bad Gateway|timeout|fetch|network/i.test(msg)) {
      error.value = t('login.errorServerStarting')
    } else {
      error.value = msg || t('login.errorLoginFailed')
    }
    startSynthwave()
  } finally {
    loading.value = false
  }
}

async function handleSignerLogin() {
  if (loading.value || signerApproval.phase.value === 'starting' || signerApproval.phase.value === 'waiting') return
  if (signerApproval.waitingInBackground.value) return
  error.value = null
  completeSignerLogin = store.beginSignerLogin()
  const res = await signerApproval.run()
  if (!res) {
    if (signerApproval.phase.value === 'failed') {
      error.value = signerApproval.error.value
      // The password step's pending session lapsed during the press: start over.
      if (requiresTotp.value && /^session expired/i.test(signerApproval.rawError.value)) {
        requiresTotp.value = false
        totpSigner.value = false
        totpCode.value = ''
        signerApproval.reset()
      }
    }
    return
  }
  await enterDashboardAfterSigner()
}

/** The server has set the session cookies, exactly as for a password login. */
async function enterDashboardAfterSigner(viaSigner = true) {
  loading.value = true
  try {
    if (!completeSignerLogin) throw new Error('No current signer login')
    await completeSignerLogin()
    stopSynthwave()
    whooshAway.value = true
    playLoginSuccessWhoosh()
    recordLogin(viaSigner, undefined, viaSigner ? signerStartedAt : undefined)
    consumeOnboardingFinale()
    loginTransition.setJustLoggedIn(true)
    await new Promise(r => setTimeout(r, 520))
    await router.replace(loginRedirectTo.value).catch(() => {
      window.location.href = loginRedirectTo.value
    })
  } catch (err) {
    whooshAway.value = false
    error.value = err instanceof Error && err.message ? err.message : t('login.errorLoginFailed')
    signerApproval.reset()
  } finally {
    loading.value = false
  }
}

/** A late approval signed this browser in; the owner may not want that. */
async function signOutBrowser() {
  signerApproval.reset()
  try { await store.logout() } catch { /* the cookies are cleared on the node's side or expire */ }
}

/** Cancelling hides the prompt, but the signer may still be asking: the panel
 *  says so and keeps watching until the node gives up on the attempt. */
function cancelSignerLogin() {
  signerApproval.cancel()
  error.value = null
}

async function handleTotpVerify() {
  const viaSigner = false
  if (!totpCode.value) return

  loading.value = true
  error.value = null

  try {
    await store.completeLoginAfterTotp(() => useBackupCode.value
      ? rpcClient.loginBackup(totpCode.value)
      : rpcClient.loginTotp(totpCode.value))
    stopSynthwave()
    whooshAway.value = true
    playLoginSuccessWhoosh()
    recordLogin(viaSigner)
    consumeOnboardingFinale()
    loginTransition.setJustLoggedIn(true)
    await new Promise(r => setTimeout(r, 520))
    await router.replace(loginRedirectTo.value).catch(() => {
      window.location.href = loginRedirectTo.value
    })
  } catch (err) {
    const msg = err instanceof Error ? err.message : ''
    if (/expired|too many/i.test(msg)) {
      // Session expired, go back to password step
      requiresTotp.value = false
      totpSigner.value = false
      signerApproval.reset()
      totpCode.value = ''
      error.value = msg
    } else {
      error.value = msg || t('login.errorInvalidCode')
    }
    totpCode.value = ''
  } finally {
    loading.value = false
  }
}

/** A login right after the onboarding wizard (flag set by OnboardingDone)
 *  gets the FULL dashboard entrance — zoom + oomph — even though it's a
 *  regular password login (e.g. the demo). Subsequent logins stay
 *  deliberately low-key (justLoggedIn only).
 *  Also stamps neode_first_login_done: the login page keeps the intro VIDEO
 *  background until someone has logged in once (OnboardingWrapper reads it
 *  to pick video vs the rotating static backgrounds). */
function consumeOnboardingFinale() {
  try {
    if (sessionStorage.getItem('archy_onboarding_finale') === '1') {
      sessionStorage.removeItem('archy_onboarding_finale')
      loginTransition.setJustCompletedOnboarding(true)
    }
    localStorage.setItem('neode_first_login_done', '1')
  } catch { /* ignore */ }
}

function replayIntro() {
  // Clear the intro seen flag
  localStorage.removeItem('neode_intro_seen')
  // Demo: also clear the per-day gate so the intro plays again now.
  if (IS_DEMO) clearDemoIntroSeen()
  // On an onboarded node App.vue instantly re-marks the intro as seen (that's
  // what keeps fresh browsers on already-onboarded nodes from replaying it) —
  // this explicit one-shot flag tells it the replay is deliberate.
  try { sessionStorage.setItem('archipelago_replay_intro', '1') } catch { /* ignore */ }
  // Navigate to root to trigger splash screen
  window.location.href = '/'
}

const isResettingOnboarding = ref(false)
const confirmingRestartOnboarding = ref(false)
let confirmRestartTimer: ReturnType<typeof setTimeout> | null = null

async function restartOnboarding() {
  if (isResettingOnboarding.value) return
  // First click arms a confirmation state; only a second explicit click restarts.
  if (!confirmingRestartOnboarding.value) {
    confirmingRestartOnboarding.value = true
    if (confirmRestartTimer) clearTimeout(confirmRestartTimer)
    confirmRestartTimer = setTimeout(() => {
      confirmingRestartOnboarding.value = false
      confirmRestartTimer = null
    }, 5000)
    return
  }
  if (confirmRestartTimer) {
    clearTimeout(confirmRestartTimer)
    confirmRestartTimer = null
  }
  confirmingRestartOnboarding.value = false
  isResettingOnboarding.value = true
  // Local-only reset — no RPC needed since user isn't logged in.
  // Onboarding pages are all public, so clearing localStorage is enough.
  localStorage.removeItem('neode_onboarding_complete')
  localStorage.removeItem('neode_did')
  localStorage.removeItem('neode_did_state')
  localStorage.removeItem('neode_backup_created')
  router.push('/onboarding/intro').then(() => {
    window.location.reload()
  }).catch(() => {
    window.location.href = '/onboarding/intro'
  })
}
</script>

<style scoped>
.login-viewport {
  min-height: 100dvh;
  min-height: var(--visual-viewport-height, 100dvh);
}

/* Server startup progress bar */
.startup-progress-track {
  height: 4px;
  background: rgba(255, 255, 255, 0.08);
  border-radius: 2px;
  overflow: hidden;
}

.startup-progress-bar {
  height: 100%;
  background: linear-gradient(90deg, #fb923c, #f59e0b);
  border-radius: 2px;
  transition: width 0.5s ease-out;
  box-shadow: 0 0 8px rgba(251, 146, 60, 0.4);
}

/* Perspective for 3D fly effect */
.login-fly-perspective {
  perspective: 1200px;
  perspective-origin: center center;
}

.login-card {
  overflow: visible !important;
  transform-style: preserve-3d;
  transition: transform 0.5s cubic-bezier(0.25, 0.46, 0.45, 0.94),
              opacity 0.5s cubic-bezier(0.25, 0.46, 0.45, 0.94),
              filter 0.5s ease-out;
}

/* Fly towards user - card zooms forward as it transitions out */
.login-fly-towards {
  animation: login-fly-towards 0.5s cubic-bezier(0.25, 0.46, 0.45, 0.94) forwards;
}

@keyframes login-fly-towards {
  0% {
    transform: translateZ(0) scale(1);
    opacity: 1;
    filter: blur(0);
  }
  60% {
    transform: translateZ(180px) scale(1.4);
    opacity: 0.95;
    filter: blur(2px);
  }
  100% {
    transform: translateZ(400px) scale(2);
    opacity: 0;
    filter: blur(8px);
  }
}
</style>
