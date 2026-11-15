<template>
  <div class="peer-files-page flex flex-col h-full min-h-0">
    <div class="shrink-0">
    <!-- Header with back button — shared component so peer files match local
         files (CloudFolder) on both desktop and mobile. -->
    <div class="peer-files-navigation hidden md:flex items-center mb-4">
      <BackButton inline label="Back to Cloud" desktop-margin="mb-0" @click="goBack" />
    </div>
    <div class="peer-files-identity flex items-center gap-3 min-w-0 mb-4">
        <div class="flex-shrink-0 w-10 h-10 rounded-xl flex items-center justify-center bg-purple-500/15">
          <svg class="w-6 h-6 text-purple-400" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M5 12h14M5 12a2 2 0 01-2-2V6a2 2 0 012-2h14a2 2 0 012 2v4a2 2 0 01-2 2M5 12a2 2 0 00-2 2v4a2 2 0 002 2h14a2 2 0 002-2v-4a2 2 0 00-2-2" />
          </svg>
        </div>
      <div class="min-w-0 flex-1">
        <div class="flex items-center gap-2 min-w-0">
          <h1 class="text-xl md:text-2xl font-bold text-white truncate" :title="peerDisplayName">{{ peerDisplayName }}</h1>
          <span class="peer-files-loading inline-flex w-5 h-5 shrink-0 items-center justify-center" role="status" :aria-label="loading ? (catalogItems.length ? 'Refreshing peer files' : 'Connecting to peer') : undefined">
            <svg v-if="loading" class="animate-spin w-4 h-4 text-purple-400" fill="none" viewBox="0 0 24 24" aria-hidden="true">
              <circle class="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" stroke-width="4" />
              <path class="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.4 0 0 5.4 0 12h4z" />
            </svg>
          </span>
        </div>
        <div class="flex items-center gap-2 min-w-0 min-h-6">
          <p v-if="currentPeer?.did" class="peer-files-did flex flex-1 min-w-0 max-w-md text-xs md:text-sm text-white/50 font-mono" :title="currentPeer.did" :aria-label="currentPeer.did">
            <span class="truncate min-w-0" aria-hidden="true">{{ currentPeer.did.slice(0, -8) }}</span><span class="shrink-0" aria-hidden="true">{{ currentPeer.did.slice(-8) }}</span>
          </p>
          <p v-else class="text-sm text-white/50">Peer files</p>
          <span v-if="transportPill" :class="transportPill.cls" :title="transportPill.title"
            class="text-xs px-2 py-0.5 rounded-full font-medium shrink-0">{{ transportPill.label }}</span>
        </div>
      </div>
      <div class="mode-switcher peer-files-connections shrink-0">
        <RouterLink :to="{ name: 'federation', query: { view: 'connected', from: 'peer-files', peer: peerOnion, node: currentPeer?.did } }" class="mode-switcher-btn"><span class="md:hidden">Nodes</span><span class="hidden md:inline">Node connections</span></RouterLink>
      </div>
    </div>

    </div>
    <div v-scroll-fade class="peer-files-scroll cloud-files-scroll flex-1 min-h-0 overflow-y-auto pb-6">
    <!-- Error -->
    <div v-if="catalogError && catalogItems.length === 0" class="glass-card p-6">
      <div class="alert-error mb-4">{{ catalogError }}</div>
      <button class="glass-button px-4 py-2 rounded-lg text-sm" @click="loadCatalog()">Retry</button>
    </div>

    <!-- Empty -->
    <div v-else-if="catalogItems.length === 0 && !loading" class="glass-card p-8 text-center">
      <p class="text-white/50">This peer has no shared files.</p>
    </div>

    <!-- Purchase error -->
    <div v-if="purchaseError" class="glass-card p-3 mb-4 flex items-center gap-3 border border-red-500/30">
      <svg class="w-4 h-4 text-red-400 flex-shrink-0" fill="none" stroke="currentColor" viewBox="0 0 24 24">
        <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M12 9v2m0 4h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z" />
      </svg>
      <span class="text-sm text-red-400 flex-1">{{ purchaseError }}</span>
      <button class="text-xs text-white/50 hover:text-white" @click="purchaseError = null">Dismiss</button>
    </div>

    <!-- File Grid -->
    <div v-if="catalogItems.length > 0" class="space-y-3">
      <div v-if="catalogError" class="p-3 rounded-lg border border-red-400/20 bg-red-500/10 text-red-200/85 text-sm">
        {{ catalogError }}
      </div>
      <div class="peer-file-grid grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4">
        <div
          v-for="item in catalogItems"
          :key="item.id"
          class="glass-card overflow-hidden flex flex-col h-full"
        >
        <!-- Media preview (images / videos / audio) -->
        <div
          v-if="isMediaMime(item.mime_type)"
          class="relative aspect-video overflow-hidden cursor-pointer group"
          @click="openItem(item)"
        >
          <img
            v-if="item.mime_type.startsWith('image/') && previewUrls[item.id]"
            :src="previewUrls[item.id]"
            :alt="item.filename"
            class="w-full h-full object-cover"
            :style="(isPaidItem(item.access) && !isOwned(item)) ? 'filter: blur(16px); transform: scale(1.15);' : ''"
          />
          <video
            v-else-if="item.mime_type.startsWith('video/') && previewUrls[item.id]"
            :src="previewUrls[item.id]"
            class="w-full h-full object-cover pointer-events-none"
            muted
            autoplay
            loop
            playsinline
          />
          <!-- Audio waveform placeholder -->
          <div v-else-if="item.mime_type.startsWith('audio/')" class="w-full h-full flex flex-col items-center justify-center bg-gradient-to-br from-orange-500/10 to-orange-600/5">
            <svg class="w-12 h-12 text-orange-400" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M9 19V6l12-3v13M9 19c0 1.105-1.343 2-3 2s-3-.895-3-2 1.343-2 3-2 3 .895 3 2zm12-3c0 1.105-1.343 2-3 2s-3-.895-3-2 1.343-2 3-2 3 .895 3 2zM9 10l12-3" />
            </svg>
            <p class="mt-2 text-xs text-white/50 truncate max-w-[80%]">{{ item.filename.split('/').pop() }}</p>
          </div>
          <div v-else class="w-full h-full flex items-center justify-center" :class="fileIconBg(item.mime_type)">
            <svg class="w-10 h-10" :class="fileIconColor(item.mime_type)" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" :d="fileIconPath(item.mime_type)" />
            </svg>
          </div>
          <!-- Play button overlay for video/audio -->
          <div
            v-if="isPlayable(item.mime_type)"
            class="absolute inset-0 flex items-center justify-center bg-black/0 group-hover:bg-black/30 transition-colors"
          >
            <div class="w-12 h-12 rounded-full bg-white/20 backdrop-blur-sm flex items-center justify-center opacity-0 group-hover:opacity-100 transition-opacity">
              <svg class="w-6 h-6 text-white ml-0.5" fill="currentColor" viewBox="0 0 24 24">
                <path d="M8 5v14l11-7L8 5z" />
              </svg>
            </div>
          </div>
          <!-- Owned badge (top-right) — purchased, unlocked for this buyer -->
          <div v-if="isPaidItem(item.access) && isOwned(item)" class="absolute top-2 right-2 flex items-center gap-1.5 px-2 py-1 rounded-lg bg-green-500/20 backdrop-blur-sm">
            <svg class="w-4 h-4 text-green-400" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M5 13l4 4L19 7" />
            </svg>
            <span class="text-xs font-medium text-green-400">Owned</span>
          </div>
          <!-- Paid badge (top-right) — not yet purchased -->
          <div v-else-if="isPaidItem(item.access)" class="absolute top-2 right-2 flex items-center gap-1.5 px-2 py-1 rounded-lg bg-black/60 backdrop-blur-sm">
            <svg class="w-4 h-4 text-orange-400" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M12 15v2m-6 4h12a2 2 0 002-2v-6a2 2 0 00-2-2H6a2 2 0 00-2 2v6a2 2 0 002 2zm10-10V7a4 4 0 00-8 0v4h8z" />
            </svg>
            <span class="text-xs font-medium text-orange-400">{{ getItemPrice(item.access) }} sats</span>
          </div>
          <!-- Preview badge for paid playable items (only before purchase) -->
          <div v-if="isPaidItem(item.access) && !isOwned(item) && isPlayable(item.mime_type)" class="absolute bottom-2 left-2 px-2 py-0.5 rounded bg-black/60 backdrop-blur-sm">
            <span class="text-xs text-white/70">10% preview</span>
          </div>
        </div>

        <!-- Card body — pinned to the bottom so the filename + action buttons
             line up across cards of differing preview heights. -->
        <div class="p-4 flex items-center gap-4 mt-auto">
          <div v-if="!isMediaMime(item.mime_type)" class="flex-shrink-0 w-10 h-10 rounded-lg flex items-center justify-center" :class="fileIconBg(item.mime_type)">
            <svg class="w-5 h-5" :class="fileIconColor(item.mime_type)" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" :d="fileIconPath(item.mime_type)" />
            </svg>
          </div>
          <div class="flex-1 min-w-0">
            <p class="text-sm font-medium text-white truncate">{{ item.filename }}</p>
            <p class="text-xs text-white/40">{{ formatSize(item.size_bytes) }}</p>
          </div>
          <div class="flex items-center gap-2">
            <span
              v-if="!isPaidItem(item.access)"
              class="text-xs px-2 py-0.5 rounded-full"
              :class="accessBadgeClass(item.access)"
            >
              {{ accessLabel(item.access) }}
            </span>
            <!-- View button for owned content (image/video/audio), from cache -->
            <button
              v-if="isOwned(item) && isMediaMime(item.mime_type)"
              class="glass-button px-3 py-1.5 rounded-lg text-xs font-medium flex items-center gap-1.5"
              :disabled="playing === item.id"
              @click="viewOwned(item)"
            >
              <template v-if="playing === item.id">
                <div class="w-3 h-3 border-2 border-white/20 border-t-white/80 rounded-full animate-spin"></div>
                <span>Opening...</span>
              </template>
              <template v-else>
                <svg class="w-3.5 h-3.5" fill="currentColor" viewBox="0 0 24 24">
                  <path d="M8 5v14l11-7L8 5z" />
                </svg>
                <span>View</span>
              </template>
            </button>
            <!-- Preview/Play button — pre-purchase only -->
            <button
              v-else-if="isPlayable(item.mime_type)"
              class="glass-button px-3 py-1.5 rounded-lg text-xs font-medium flex items-center gap-1.5"
              :disabled="playing === item.id"
              @click="playMedia(item)"
            >
              <template v-if="playing === item.id">
                <div class="w-3 h-3 border-2 border-white/20 border-t-white/80 rounded-full animate-spin"></div>
                <span>Loading...</span>
              </template>
              <template v-else>
                <svg class="w-3.5 h-3.5" fill="currentColor" viewBox="0 0 24 24">
                  <path d="M8 5v14l11-7L8 5z" />
                </svg>
                <span>{{ isPaidItem(item.access) ? 'Preview' : 'Play' }}</span>
              </template>
            </button>
            <button
              class="glass-button px-3 py-1.5 rounded-lg text-xs font-medium flex items-center gap-1.5"
              :disabled="downloading === item.id"
              @click="downloadFile(item)"
            >
              <template v-if="downloading === item.id">
                <div class="w-3 h-3 border-2 border-white/20 border-t-white/80 rounded-full animate-spin"></div>
                <span>{{ isPaidItem(item.access) && !isOwned(item) ? 'Paying...' : 'Loading...' }}</span>
              </template>
              <template v-else-if="isPaidItem(item.access) && !isOwned(item)">
                <svg class="w-3.5 h-3.5 text-orange-400" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M13 10V3L4 14h7v7l9-11h-7z" />
                </svg>
                <span>Buy {{ getItemPrice(item.access) }} sats</span>
              </template>
              <template v-else>
                <svg class="w-3.5 h-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M4 16v1a3 3 0 003 3h10a3 3 0 003-3v-1m-4-4l-4 4m0 0l-4-4m4 4V4" />
                </svg>
                <span>{{ isOwned(item) ? 'Save' : 'Download' }}</span>
              </template>
            </button>
          </div>
        </div>
        </div>
      </div>
    </div>

    </div>

    <!-- Peer previews and owned cache files use the same accessible Companion viewer. -->
    <MediaLightbox v-if="videoPlayerUrl && videoPlayerItem" :key="videoPlayerUrl"
      :items="[viewerFile(videoPlayerItem)]" :start-index="0" :show="true"
      :fetch-blob-url="resolveVideoUrl" :stream-url="resolveVideoUrl" :revoke-blob-urls="false"
      :caption="videoPlayerPaid ? '10% preview · Buy to unlock full' : 'Free · shared by peer'"
      @close="closeVideoPlayer" />
    <MediaLightbox v-if="viewerUrl && viewerItem" :key="viewerUrl"
      :items="[viewerFile(viewerItem, viewerMime)]" :start-index="0" :show="true"
      :fetch-blob-url="resolveViewerUrl" :stream-url="resolveViewerUrl"
      :caption="isOwned(viewerItem) ? 'Owned · unlocked' : 'Free · shared by peer'"
      @close="closeViewer">
      <template #actions><button @click="saveViewerItem(viewerItem)">Download</button></template>
    </MediaLightbox>

    <!-- Payment method picker / Lightning invoice QR (#46) -->
    <Teleport to="body">
      <Transition name="fade">
        <div
          v-if="payItem"
          class="fixed inset-0 z-50 flex items-center justify-center bg-black/80 backdrop-blur-sm p-4"
          @click.self="closePayModal"
        >
          <div class="glass-card w-full max-w-md max-h-[calc(100dvh-2rem)] overflow-y-auto p-5 rounded-2xl relative" :class="{ 'payment-qr-modal': payMode === 'qr' }">
            <button
              class="absolute top-1 right-1 min-h-11 min-w-11 flex items-center justify-center text-white/50 hover:text-white transition-colors"
              aria-label="Close payment"
              @click="closePayModal"
            >
              <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M6 18L18 6M6 6l12 12" />
              </svg>
            </button>

            <h3 class="text-base font-semibold text-white mb-3 pr-8">Buy this file</h3>
            <div v-if="payMode !== 'qr'" class="payment-file-preview mx-auto w-24 h-16 rounded-xl overflow-hidden flex items-center justify-center" :class="fileIconBg(payItem.mime_type)">
              <img v-if="payItem.mime_type.startsWith('image/') && previewUrls[payItem.id]"
                :src="previewUrls[payItem.id]" :alt="payItem.filename" class="w-full h-full object-cover"
                :style="(isPaidItem(payItem.access) && !isOwned(payItem)) ? 'filter: blur(16px); transform: scale(1.15);' : ''" />
              <video v-else-if="payItem.mime_type.startsWith('video/') && previewUrls[payItem.id]"
                :src="previewUrls[payItem.id]" class="w-full h-full object-cover pointer-events-none" muted autoplay loop playsinline />
              <svg v-else class="w-8 h-8" :class="fileIconColor(payItem.mime_type)" fill="none" stroke="currentColor" viewBox="0 0 24 24" aria-hidden="true">
                <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" :d="fileIconPath(payItem.mime_type)" />
              </svg>
            </div>
            <p class="payment-file-name text-sm text-white text-center mt-2 break-words">{{ payItem.filename.split('/').pop() }}</p>
            <p v-if="payMode === 'choose' || payMode === 'ecash-confirm'" class="text-xs text-white/50 text-center mt-1 mb-4">{{ getItemPrice(payItem.access) }} sats</p>

            <div v-if="paymentLookupPending || automaticDeliveryPending" role="status" aria-live="polite" class="py-10 flex flex-col items-center gap-3 text-center">
              <svg class="w-7 h-7 animate-spin text-white/80" fill="none" viewBox="0 0 24 24" aria-hidden="true">
                <circle class="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" stroke-width="4" />
                <path class="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.4 0 0 5.4 0 12h4z" />
              </svg>
              <PaymentButtonProgress :label="paymentLookupPending ? 'Checking payment…' : 'Opening your file…'" :success="lnReceipt?.state === 'succeeded' || onchainAttempt?.paid === true" />
              <span v-if="automaticDeliveryPending" class="text-xs text-white/50">You can close this window and open the file again later.</span>
            </div>
            <template v-else>
            <!-- Step 1: choose a payment method — only the methods the SELLER
                 accepts for this item are offered -->
            <div v-if="payMode === 'choose'" class="space-y-3">
              <p v-if="acceptsMethod(payItem.access, 'fedimint')" class="text-xs text-white/60">Fedimint file purchases are temporarily unavailable. Choose another accepted payment method; previously purchased files remain available.</p>
              <button
                v-if="!hasBlockingLightningForCashu && acceptsMethod(payItem.access, 'ecash')"
                class="w-full glass-button px-4 py-3 rounded-xl flex items-center justify-start gap-3 text-left"
                :disabled="paymentActionBusy"
                @click="prepareEcashPay"
              >
                <svg class="w-6 h-6 text-green-400 shrink-0" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M3 10h18M7 15h1m4 0h1m-7 4h12a3 3 0 003-3V8a3 3 0 00-3-3H6a3 3 0 00-3 3v8a3 3 0 003 3z" />
                </svg>
                <span>
                  <span class="block text-base text-white">{{ ecashPreparing ? 'Checking your wallets…' : 'Pay from this node’s ecash wallet' }}</span>
                  <span class="block text-sm text-white/50">Using your Cashu balance</span>
                </span>
              </button>

              <button
                v-if="acceptsMethod(payItem.access, 'lightning')"
                class="w-full glass-button px-4 py-3 rounded-xl flex items-center justify-start gap-3 text-left"
                :disabled="paymentActionBusy"
                @click="hasReadyExternalInvoice ? reopenExternalInvoice() : payWithLightning()"
              >
                <svg class="w-6 h-6 text-yellow-400 shrink-0" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M13 10V3L4 14h7v7l9-11h-7z" />
                </svg>
                <span>
                  <PaymentButtonProgress v-if="lnPaying" label="Paying…" /><span v-else class="block text-base text-white">{{ hasReadyExternalInvoice ? 'Open saved Lightning invoice' : lnPaying ? (hasBlockingLightningReceipt ? 'Checking payment…' : 'Paying…') : (canRetryNative ? `Retry Lightning · ${lnReceipt?.price_sats} sats` : hasBlockingLightningReceipt ? 'Continue payment' : 'Pay with my Lightning node') }}</span>
                  <span class="block text-sm text-white/50">{{ hasReadyExternalInvoice ? 'Pay it from another wallet, or choose a different method' : canRetryNative ? 'Creates a new attempt only after the original failed' : hasBlockingLightningReceipt ? (lnReceipt?.operation_id ? 'Continue with your Lightning payment' : 'Checking payment status') : 'Pays the seller’s invoice from your node’s Lightning wallet' }}</span>
                </span>
              </button>

              <button
                v-if="acceptsMethod(payItem.access, 'lightning') || canOfferOnchain(payItem.access)"
                class="w-full glass-button px-4 py-3 rounded-xl flex items-center justify-start gap-3 text-left"
                :disabled="paymentActionBusy"
                @click="openQrPay"
              >
                <svg class="w-6 h-6 text-amber-400 shrink-0" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M10.5 1.5H8.25A2.25 2.25 0 006 3.75v16.5a2.25 2.25 0 002.25 2.25h7.5A2.25 2.25 0 0018 20.25V3.75a2.25 2.25 0 00-2.25-2.25H13.5m-3 0V3h3V1.5m-3 0h3m-3 18.75h3" />
                </svg>
                <span>
                  <span class="block text-base text-white">Pay from another wallet (QR)</span>
                  <span class="block text-sm text-white/50">Scan an on-chain or Lightning QR with any wallet</span>
                </span>
              </button>

              <button
                v-if="canOfferOnchain(payItem.access)"
                class="w-full glass-button px-4 py-3 rounded-xl flex items-center justify-start gap-3 text-left"
                :disabled="paymentActionBusy"
                @click="payOnchain"
              >
                <svg class="w-6 h-6 text-orange-400 shrink-0" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M13.828 10.172a4 4 0 00-5.656 0l-4 4a4 4 0 105.656 5.656l1.102-1.101m-.758-4.899a4 4 0 005.656 0l4-4a4 4 0 00-5.656-5.656l-1.1 1.1" />
                </svg>
                <span>
                  <PaymentButtonProgress v-if="onchainPaying" label="Processing payment…" /><span v-else class="block text-base text-white">{{ onchainPaying ? 'Checking payment…' : onchainAttempt?.paid ? 'Open file' : (onchainAttempt?.plan_sha256 || onchainAttempt?.template_sha256) ? 'Continue payment' : onchainAttempt?.external_exposure ? 'Continue payment' : 'Pay with my node on-chain' }}</span>
                  <span class="block text-sm text-white/50">Pay from your Bitcoin wallet · confirm the network fee before sending</span>
                </span>
              </button>

              <label v-if="canOfferOnchain(payItem.access) && !(onchainAttempt?.plan_sha256 || onchainAttempt?.template_sha256)" class="block text-sm text-white/70">Maximum network fee (sats)
                <input v-model="onchainFeeCap" type="number" min="1" step="1" class="mt-1 w-full min-h-11 rounded-xl bg-white/10 px-3" :disabled="paymentActionBusy" />
              </label>
              <p v-if="(onchainAttempt?.plan_sha256 || onchainAttempt?.template_sha256)" class="text-sm text-white/70 break-words">Original Bitcoin payment: {{ onchainAttempt.price_sats }} sats + {{ onchainAttempt.fee_sats }} sats network fee · {{ onchainAttempt.network }}. Confirming resumes this same funding plan; the seller address is allocated only after Pay.</p>
              <button v-if="onchainAttempt && ['address_requested', 'offer_prepared', 'plan_prepared'].includes(onchainAttempt.phase) && !onchainAttempt.change_allocation_ambiguous" type="button" class="glass-button w-full min-h-11 rounded-xl px-3 py-2" :disabled="paymentActionBusy" @click="cancelOriginalOnchain">Cancel if no address was issued</button>
              <p v-if="onchainAttempt?.change_allocation_ambiguous" class="text-sm text-amber-300">Reconnecting to your wallet. Your payment details are saved.</p>
              <p v-if="lnError" class="text-xs text-red-400 px-1">{{ lnError }}</p>
            </div>

            <!-- Step 1b: ecash confirmation — show which wallet will be spent -->
            <div v-else-if="payMode === 'ecash-confirm' && ecashPlan" class="space-y-4">
              <div class="text-center py-2">
                <div class="text-3xl font-bold text-white">{{ ecashPlan.chosen === 'cashu' && cashuQuote ? cashuQuote.wallet_debit_sats : getItemPrice(payItem.access) }} <span class="text-lg text-white/50">sats</span></div>
                <div class="text-xs text-white/50 mt-1">from your node’s ecash wallet</div>
              </div>

              <p v-if="ecashPlan.chosen === 'cashu' && cashuQuote" class="text-sm text-white/70 text-center">
                <span class="block">Cashu · {{ cashuQuote.network === 'testnet' ? 'Testnet' : 'Mainnet' }}</span>
                <span class="block break-all">Mint: {{ cashuQuote.mint_url }}</span>
                File: {{ cashuQuote.seller_net_sats }} sats · fees/rounding: {{ cashuQuote.wallet_debit_sats - cashuQuote.seller_net_sats }} sats
              </p>

              <!-- Display other balances without offering unsafe payment paths. -->
              <div class="space-y-2">
                <button
                  v-for="b in (['cashu', 'fedimint'] as const)"
                  :key="b"
                  @click="selectEcashBackend(b)"
                  :disabled="paymentActionBusy || b !== 'cashu'"
                  class="w-full px-4 py-3 rounded-xl flex items-center gap-3 text-left border transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
                  :class="ecashPlan.chosen === b ? 'border-green-400/70 bg-green-400/10' : 'border-white/10 bg-white/5 hover:bg-white/10'"
                >
                  <span class="text-xl shrink-0">{{ b === 'cashu' ? '🥜' : '🤝' }}</span>
                  <span class="flex-1 min-w-0">
                    <span class="block text-base text-white">{{ b === 'cashu' ? 'Cashu' : 'Fedimint' }}</span>
                    <span v-if="b === 'fedimint'" class="block text-xs text-white/60">File purchases temporarily unavailable</span>
                    <span class="block text-xs text-white/50">Balance: {{ ecashBalanceOf(b).toLocaleString() }} sats<span v-if="ecashBalanceOf(b) < getItemPrice(payItem.access)"> · not enough</span></span>
                  </span>
                  <svg v-if="ecashPlan.chosen === b" class="w-5 h-5 text-green-400 shrink-0" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M5 13l4 4L19 7" />
                  </svg>
                </button>
              </div>

              <p v-if="purchaseError" class="text-sm text-red-400">{{ purchaseError }}</p>

              <button v-if="cashuQuote && cashuQuoteExpired" class="w-full glass-button px-4 py-2.5 rounded-xl text-sm text-white" :disabled="paymentActionBusy" @click="cancelExpiredCashuQuote">Choose payment method</button>

              <div class="flex gap-2 pt-1">
                <button
                  class="flex-1 glass-button px-4 py-2.5 rounded-xl text-sm text-white/70"
                  :disabled="paymentActionBusy"
                  @click="backToPaymentChoices"
                >Back</button>
                <button v-if="cashuQuote" class="flex-1 glass-button px-4 py-2.5 rounded-xl text-sm text-white/70" @click="closePayModal">Close</button>
                <button
                  class="flex-1 px-4 py-2.5 rounded-xl text-sm font-semibold text-black bg-white hover:bg-white/90 transition-colors disabled:opacity-50"
                  :disabled="!ecashPlan.chosen || paymentActionBusy || cashuQuoteExpired"
                  @click="confirmEcashPay"
                ><PaymentButtonProgress v-if="paymentActionBusy" label="Paying…" /><span v-else>{{ ecashPlan.chosen === 'cashu' && !cashuQuote ? 'Try again' : 'Pay' }}</span></button>
              </div>
            </div>

            <!-- Step 2: pay from another wallet — tabbed QR (on-chain default) -->
            <div v-else class="payment-qr-layout text-center">
              <!-- Method tabs, styled like the wallet Send/Receive modal;
                   only tabs the seller accepts are shown -->
              <div class="payment-qr-tabs flex gap-1 mb-4 p-1 bg-white/5 rounded-lg">
                <button
                  v-for="m in (['onchain', 'lightning'] as const).filter(m => m === 'onchain' ? canOfferOnchain(payItem!.access) : acceptsMethod(payItem!.access, m))"
                  :key="m"
                  @click="selectQrTab(m)"
                  class="flex-1 px-2 py-1.5 rounded text-xs font-medium transition-colors"
                  :class="qrTab === m ? 'bg-white/15 text-white' : 'text-white/50 hover:text-white/80'"
                >{{ m === 'onchain' ? 'On-chain' : 'Lightning' }}</button>
              </div>

              <!-- On-chain QR -->
              <div v-if="qrTab === 'onchain'">
                <h4 class="text-xl font-semibold text-white">Send Bitcoin</h4>
                <p class="mt-2 text-2xl font-bold text-white">{{ getItemPrice(payItem.access).toLocaleString() }} <span class="text-sm font-normal text-white/60">sats</span></p>
                <p class="payment-qr-instructions mt-2 text-sm text-white/60">Scan with your Bitcoin wallet. Your file will be ready after confirmation.</p>
                <div v-if="onchainWaiting && !onchainData" class="py-10 flex flex-col items-center gap-3">
                  <svg class="w-7 h-7 animate-spin text-white/80" fill="none" viewBox="0 0 24 24">
                    <circle class="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" stroke-width="4" />
                    <path class="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.4 0 0 5.4 0 12h4z" />
                  </svg>
                  <PaymentButtonProgress label="Preparing your address…" />
                </div>
                <template v-else-if="onchainData">
                  <div v-if="onchainQr" class="payment-qr-graphic bg-white rounded-xl p-3 inline-block my-5">
                    <img :src="onchainQr" alt="On-chain payment QR" class="w-48 h-48" />
                  </div>
                  <p class="mt-2 text-left text-xs uppercase tracking-wider text-white/45">Bitcoin address</p>
                  <code class="mt-2 block break-all text-left font-mono text-sm text-white/75">{{ onchainData.address }}</code>
                  <button class="mt-2 block min-h-11 text-left text-sm text-orange-300" @click="copyOnchain">{{ onchainCopied ? 'Copied' : 'Copy' }}</button>
                </template>
                <p v-if="onchainError" class="text-sm text-red-400 mt-3">{{ onchainError }}</p>
              </div>

              <!-- Lightning invoice QR -->
              <div v-else>
                <h4 class="text-xl font-semibold text-white">Pay with Lightning</h4>
                <p class="mt-2 text-2xl font-bold text-white">{{ getItemPrice(payItem.access).toLocaleString() }} <span class="text-sm font-normal text-white/60">sats</span></p>
                <p class="payment-qr-instructions mt-2 text-sm text-white/60">Scan the invoice with your Lightning wallet.</p>
                <div v-if="invoiceWaiting && !invoiceData" class="py-10 flex flex-col items-center gap-3">
                  <svg class="w-7 h-7 animate-spin text-white/80" fill="none" viewBox="0 0 24 24">
                    <circle class="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" stroke-width="4" />
                    <path class="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.4 0 0 5.4 0 12h4z" />
                  </svg>
                  <PaymentButtonProgress label="Preparing your invoice…" />
                </div>
                <template v-else-if="invoiceData">
                  <div v-if="invoiceQr" class="payment-qr-graphic bg-white rounded-xl p-3 inline-block my-5">
                    <img :src="invoiceQr" alt="Lightning invoice QR" class="w-48 h-48" />
                  </div>
                  <p class="mt-2 text-left text-xs uppercase tracking-wider text-white/45">Lightning invoice</p>
                  <div class="mt-2 flex min-w-0 items-center gap-2">
                    <code class="min-w-0 flex-1 truncate text-left font-mono text-sm text-white/75" :title="invoiceExpanded ? undefined : 'Expand to read the full invoice'">{{ invoiceData.bolt11 }}</code>
                    <button type="button" class="min-h-11 shrink-0 text-sm text-orange-300" @click="copyInvoice">{{ invoiceCopied ? 'Copied' : 'Copy' }}</button>
                  </div>
                  <button type="button" class="mt-1 block min-h-11 text-left text-xs text-white/60" :aria-expanded="invoiceExpanded" aria-controls="payment-full-invoice" @click="invoiceExpanded = !invoiceExpanded">{{ invoiceExpanded ? 'Hide full invoice' : 'Show full invoice' }}</button>
                  <code v-if="invoiceExpanded" id="payment-full-invoice" class="mt-1 block break-all text-left font-mono text-[11px] leading-4 text-white/75">{{ invoiceData.bolt11 }}</code>
                </template>
                <p v-if="invoiceError" class="text-sm text-red-400 mt-3">{{ invoiceError }}</p>
                <button v-if="invoiceError && !invoiceWaiting && !invoiceData" type="button" class="glass-button min-h-11 w-full mt-3 rounded-lg" :disabled="paymentActionBusy" @click="payWithInvoice">Try again</button>
              </div>

              <div class="payment-qr-footer z-10 grid gap-2 bg-black/95 backdrop-blur-sm">
                <button
                  class="min-h-11 rounded-xl bg-white px-2 py-2 text-sm font-semibold text-black"
                  @click="backToPaymentChoices"
                >
                  Back
                </button>
                <button
                  v-if="qrTab === 'lightning' ? !!invoiceData : !!onchainData"
                  class="min-h-11 w-full rounded-xl bg-white px-2 py-2 text-center text-xs font-semibold leading-tight text-black"
                  :disabled="externalChecking"
                  @click="checkExternalPayment"
                >{{ externalChecking ? 'Checking…' : "I've sent payment" }}</button>
                <span v-else></span>
                <button class="glass-button min-h-11 px-2 py-2 rounded-xl text-sm" @click="closePayModal">Cancel</button>
              </div>
            </div>
            </template>
            <button v-if="payMode === 'choose'" type="button" class="payment-dismiss glass-button w-full min-h-11 mt-3 rounded-xl text-sm" @click="closePayModal">Cancel</button>
          </div>
        </div>
      </Transition>
    </Teleport>
    <BetaFundsWarningModal :show="showFundsNotice" @continue="continueToPaymentChoices" @leave="leavePaymentChoices" />
  </div>
</template>

<script setup lang="ts">
import { rememberReceivedFile } from '@/composables/useRecentFiles'
import { parseOnchainAttempt, type OnchainAttempt } from '@/composables/peerOnchainPurchase'
import { parseCashuQuote, readCashuAttempt, keepCashuAttempt, keepAuthoritativeCashuQuote, archiveMalformedCashuAttempt, clearCashuAttempt, cashuQuoteIsExpired, EXPIRED_CASHU_QUOTE_ERROR, EXPIRED_CASHU_QUOTE_NATIVE, type CashuQuote } from '@/composables/peerCashuPurchase'
import { usePeerPaymentOperations } from '@/composables/peerPaymentOperations'
import { ref, computed, reactive, watch, onMounted, onUnmounted } from 'vue'
import { RouterLink, useRouter } from 'vue-router'
import QRCode from 'qrcode'
import { rpcClient } from '@/api/rpc-client'
import { useResourcesStore } from '@/stores/resources'
import { usePeerPreviewsStore } from '@/stores/peerPreviews'
import { useAudioPlayer } from '@/composables/useAudioPlayer'
import MediaLightbox from '@/components/cloud/MediaLightbox.vue'
import type { FileBrowserItem } from '@/api/filebrowser-client'
import { vScrollFade } from '@/directives/scrollFade'
import BackButton from '@/components/BackButton.vue'
import PaymentButtonProgress from '@/components/PaymentButtonProgress.vue'
import BetaFundsWarningModal from '@/components/BetaFundsWarningModal.vue'
import { useBetaFundsNotice } from '@/composables/useBetaFundsNotice'

const props = defineProps<{
  peerId?: string
}>()

const router = useRouter()

interface PeerNode {
  did: string
  pubkey: string
  onion: string
  name?: string
  trust_level: string
}

interface CatalogItem {
  id: string
  filename: string
  mime_type: string
  size_bytes: number
  description: string
  access: string | { paid: { price_sats: number } }
}

const resources = useResourcesStore()
const peerPreviews = usePeerPreviewsStore()
const currentPeer = ref<PeerNode | null>(null)
const downloading = ref<string | null>(null)
const playing = ref<string | null>(null)
const purchaseError = ref<string | null>(null)

// The catalog is the SAME cached entry Cloud.vue's per-peer fan-in fills
// (`cloud.peer-browse:<onion>`): arriving here from the Cloud page paints
// the file list instantly from cache and revalidates behind it.
interface PeerBrowse {
  items: CatalogItem[]
  transport: string | null
  latencyMs: number
}
const peerOnion = computed(() => props.peerId || currentPeer.value?.onion || '')
function browseEntry() {
  // persist:true matches this key's existing resources.refresh() call in
  // loadCatalog() below, which never passes `{ persist: false }` either —
  // WR-04 just makes that pre-existing decision explicit instead of relying
  // on a default.
  return resources.entry<PeerBrowse>(`cloud.peer-browse:${peerOnion.value}`, true)
}
const catalogItems = computed(() => browseEntry().data?.items ?? [])
const catalogError = computed(() => browseEntry().error ?? '')
const loading = computed(() => {
  const s = browseEntry().loadState
  return s === 'loading' || s === 'refreshing' || (s === 'idle' && !!peerOnion.value)
})
// Transport actually used to reach this peer (returned by content.browse-peer)
// so we can show a FIPS/Tor pill instead of always assuming Tor (B21).
const transport = computed(() => browseEntry().data?.transport ?? null)
const transportPill = computed(() => {
  switch (transport.value) {
    case 'fips':
      return { label: 'FIPS', cls: 'bg-green-500/20 text-green-300', title: 'Connected over the fast encrypted mesh (FIPS)' }
    case 'mesh':
      return { label: 'Mesh', cls: 'bg-green-500/20 text-green-300', title: 'Connected over the mesh' }
    case 'lan':
      return { label: 'LAN', cls: 'bg-blue-500/20 text-blue-300', title: 'Connected over the local network' }
    case 'tor':
      return { label: 'Tor', cls: 'bg-amber-500/20 text-amber-300', title: 'Connected over Tor (slower)' }
    default:
      return null
  }
})
const previewUrls = reactive<Record<string, string>>({})
const audioPlayer = useAudioPlayer()

// ─── Owned (purchased) content ───────────────────────────────────────────
// A paid item the buyer has purchased stays unlocked for them: the backend
// caches the bytes keyed by (seller onion, content_id). We load that set so the
// gallery renders owned items unblurred and opens them in-app from the local
// cache — no re-payment, and no reliance on a browser download (which silently
// fails on the mobile companion, the "paid but never unlocked" report).
const ownedKeys = ref<Set<string>>(new Set())
function ownKey(onion: string, id: string): string { return `${onion}::${id}` }
function isOwned(item: CatalogItem): boolean {
  const onion = props.peerId || currentPeer.value?.onion
  return !!onion && ownedKeys.value.has(ownKey(onion, item.id))
}
async function loadOwned() {
  try {
    const res = await rpcClient.call<{ items: { onion: string; content_id: string }[] }>({ method: 'content.owned-list', timeout: 10000 })
    const set = new Set<string>()
    for (const it of res?.items ?? []) set.add(ownKey(it.onion, it.content_id))
    ownedKeys.value = set
  } catch { /* keep last-known owned set on a transient failure */ }
}

function base64ToBlob(base64: string, mime: string): Blob {
  return new Blob([Uint8Array.from(atob(base64), c => c.charCodeAt(0))], { type: mime })
}

// Shared file viewer for owned content and free files. Owned content is
// loaded through local cached streaming; free images point straight at
// the Range-capable streaming proxy (no base64 round-trip).
const viewerItem = ref<CatalogItem | null>(null)
const viewerUrl = ref<string | null>(null)
const viewerMime = ref<string>('')
function viewerFile(item: CatalogItem, mime = item.mime_type): FileBrowserItem {
  const name = item.filename.split('/').pop() || item.filename
  return { name, path: item.id, size: item.size_bytes, modified: '', isDir: false, type: mime, extension: name.split('.').pop() || '' }
}
async function resolveViewerUrl() { if (!viewerUrl.value) throw new Error('File closed'); return viewerUrl.value }
async function resolveVideoUrl() { if (!videoPlayerUrl.value) throw new Error('Video closed'); return videoPlayerUrl.value }
async function viewOwned(item: CatalogItem) {
  const onion = props.peerId || currentPeer.value?.onion
  if (!onion) return
  playing.value = item.id
  purchaseError.value = null
  try {
    const res = await rpcClient.call<{ data?: string; owned?: boolean; owned_content_id?: string; mime_type?: string; error?: string }>({
      method: 'content.owned-get',
      params: { onion, content_id: item.id, filename: item.filename, cache_only: true },
      timeout: 60000,
    })
    if (res?.data === undefined && res?.owned !== true) { purchaseError.value = res?.error || 'Could not open your purchased file'; return }
    rememberReceivedFile({ onion, content_id: res.owned_content_id || item.id, filename: item.filename, mime_type: res.mime_type || item.mime_type, size_bytes: item.size_bytes }, 'opened')
    const mime = res.mime_type || item.mime_type
    const url = res.data !== undefined ? URL.createObjectURL(base64ToBlob(res.data, mime))
      : `/api/peer-content/${encodeURIComponent(onion)}/${encodeURIComponent(res.owned_content_id || item.id)}`
    // Audio always plays in the global bottom-bar player — never the lightbox
    // (the blob URL is intentionally not revoked while the bar plays it).
    if (mime.startsWith('audio/')) {
      audioPlayer.play(url, item.filename.split('/').pop() || item.filename)
      return
    }
    viewerUrl.value = url
    viewerMime.value = mime
    viewerItem.value = item
  } catch (e: unknown) {
    purchaseError.value = e instanceof Error ? e.message : 'Could not open your purchased file'
  } finally {
    playing.value = null
  }
}
function closeViewer() {
  // Media URL ownership transfers to MediaLightbox/PiP. Documents are never fetched by it.
  if (!/^(image|video|audio)\//.test(viewerMime.value) && viewerUrl.value?.startsWith('blob:')) URL.revokeObjectURL(viewerUrl.value)
  viewerUrl.value = null
  viewerItem.value = null
  viewerMime.value = ''
}

/**
 * Card click dispatcher: every peer file opens in the appropriate viewer.
 * - owned → in-app viewer / bottom-bar player from the purchase cache
 * - paid + playable → 10% preview (existing behaviour)
 * - paid + non-playable (blurred images etc.) → pay modal — the full content
 *   is never fetched or revealed before purchase
 * - free files → shared modal; images stream from the Range proxy
 * - free audio/video → bottom-bar player / video modal (via playMedia)
 */
function openItem(item: CatalogItem) {
  if (isOwned(item)) {
    void viewOwned(item)
    return
  }
  if (isPaidItem(item.access)) {
    if (isPlayable(item.mime_type)) void playMedia(item)
    else openPayModal(item)
    return
  }
  if (isPlayable(item.mime_type)) {
    void playMedia(item)
    return
  }
  const onion = props.peerId || currentPeer.value?.onion
  if (!onion) return
  viewerUrl.value = `/api/peer-content/${encodeURIComponent(onion)}/${encodeURIComponent(item.id)}`
  viewerMime.value = item.mime_type
  viewerItem.value = item
}


/** Viewer footer Save: owned content saves from the purchase cache; free
 *  content streams from the Range proxy. */
function saveViewerItem(item: CatalogItem) {
  if (isOwned(item)) {
    void saveOwned(item)
    return
  }
  const onion = props.peerId || currentPeer.value?.onion
  if (!onion) return
  streamDownload(`/api/peer-content/${encodeURIComponent(onion)}/${encodeURIComponent(item.id)}`, item)
}
// Save the owned file to disk from cache (the optional "downloadable" path).
async function saveOwned(item: CatalogItem) {
  const onion = props.peerId || currentPeer.value?.onion
  if (!onion) return
  try {
    const res = await rpcClient.call<{ data?: string; owned?: boolean; owned_content_id?: string; mime_type?: string; error?: string }>({
      method: 'content.owned-get',
      params: { onion, content_id: item.id, filename: item.filename, cache_only: true },
      timeout: 60000,
    })
    if (res?.owned === true) streamDownload(`/api/peer-content/${encodeURIComponent(onion)}/${encodeURIComponent(res.owned_content_id || item.id)}`, item)
    else if (res?.data) triggerDownload(res.data, item)
    else purchaseError.value = res?.error || 'Could not save your purchased file'
  } catch (e: unknown) {
    purchaseError.value = e instanceof Error ? e.message : 'Could not save your purchased file'
  }
}

// ─── Payment picker (#46) ────────────────────────────────────────────────
// When buying a paid item the user chooses how to pay: their local ecash
// wallet (instant), or a Lightning invoice drawn on the SELLER's node that
// they can pay from any external wallet by scanning a QR.
const payItem = ref<CatalogItem | null>(null)
const fundsNotice = useBetaFundsNotice()
const showFundsNotice = ref(false)
const pendingPayItem = ref<CatalogItem | null>(null)
function leavePaymentChoices() {
  showFundsNotice.value = false
  pendingPayItem.value = null
}
function continueToPaymentChoices() {
  const item = pendingPayItem.value
  fundsNotice.acknowledge()
  leavePaymentChoices()
  if (item) openPayModal(item)
}
const paymentGeneration = ref(0)
const paymentOperations = usePeerPaymentOperations(() => {
  const peer = props.peerId || currentPeer.value?.onion
  return payItem.value && peer ? { peer, item: payItem.value.id, generation: paymentGeneration.value } : null
})
const payMode = ref<'choose' | 'ecash-confirm' | 'qr'>('choose')
// Ecash confirmation step: after the user picks "pay from this node's ecash",
// we look at both balances, decide which backend covers the price, and show a
// confirm screen so they see (and can switch) which ecash is spent (#3).
type EcashBackend = 'cashu' | 'fedimint'
const ecashPlan = ref<{
  cashu: number
  fedimint: number
  ark: number
  total: number
  chosen: EcashBackend | null
} | null>(null)
const ecashPreparing = ref(false)
const cashuQuote = ref<CashuQuote | null>(null)
const cashuQuoteExpired = ref(false)
const cashuRecoveryRequired = ref(false)
const unspentCashuIntent = ref<string | null>(null)
const cashuRecoveryError = ref(false)
const hasBlockingCashuPurchase = computed(() => cashuRecoveryRequired.value || cashuRecoveryError.value)
let cashuLookup: Promise<void> = Promise.resolve()
const savedCashuPayment = ref(false)
const paymentLookupPending = ref(false)
const automaticDeliveryPending = computed(() => savedCashuPayment.value || lnReceipt.value?.state === 'succeeded' || onchainAttempt.value?.paid === true)
let paymentResumeTimer: ReturnType<typeof setTimeout> | null = null

function schedulePaymentResume(delay = 5000) {
  if (paymentResumeTimer) clearTimeout(paymentResumeTimer)
  const item = payItem.value, onion = props.peerId || currentPeer.value?.onion
  const generation = paymentGeneration.value
  if (!item || !onion) return
  paymentResumeTimer = setTimeout(async () => {
    paymentResumeTimer = null
    if (generation !== paymentGeneration.value || !activePaymentMatches(onion, item.id)) return
    if (paymentActionBusy.value) { schedulePaymentResume(); return }
    // Only resume durable operations. Never create another invoice, submit new
    // consent, or invoke a wallet payment from this background continuation.
    const operation = paymentOperations.begin('resume-payment', onion, item.id)
    if (!operation) return
    try {
      if (savedCashuPayment.value) {
        await requestCashuPurchase(item, onion, operation, false)
      } else if (cashuRecoveryError.value || onchainLookupError.value || (lnReceiptReadError.value && !invoiceOperationId.value)) {
        await Promise.all([lookupCashuPurchase(onion,item,generation), lookupNodeInvoice(onion,item,generation), lookupOnchainPurchase(onion,item,generation)])
      } else if (invoiceOperationId.value && lnReceiptReadError.value && !lnReceipt.value) {
        // A lost external creation reply may already have a saved invoice.
        // Read that local journal once. Never send another seller create or
        // poll payment status before the customer says they sent funds.
        if (invoiceOperationExternalExposure.value) {
          try { await restoreSavedExternalInvoice(item,onion,invoiceOperationId.value,()=>paymentOperations.selected(operation)) }
          catch { lnReceiptReadError.value=false; invoiceError.value='Could not display your saved invoice. Try again to reopen it.' }
        } else {
          // Native node payment recovery keeps its existing seller-confirmed
          // operation path; only receive-only external quotes use local lookup.
          await invoiceCustomerRpc<LightningReceipt>({method:'content.invoice-create',params:{onion,content_id:item.id,operation_id:invoiceOperationId.value,external_exposure:false},maxRetries:1,timeout:45000})
          if (paymentOperations.selected(operation)) await lookupNodeInvoice(onion,item,generation)
        }
      } else if (lnReceipt.value?.operation_id && lnReceipt.value.state !== 'failed' && !lnReceipt.value.external_exposure) {
        const invoice = lnReceipt.value
        const result = await invoiceCustomerRpc<InvoiceLifecycle>({method:'content.invoice-recover', params:{onion,content_id:item.id,operation_id:invoice.operation_id}, maxRetries:1, timeout:30000})
        if (!paymentOperations.selected(operation)) return
        if (keepCanceledInvoice(onion,item.id,invoice,result,()=>paymentOperations.selected(operation))) return
        if (result.paid === true) {
          keepReceipt(onion,item.id,{...invoice,state:'succeeded'},()=>paymentOperations.selected(operation))
          const file = await invoiceCustomerRpc<{owned?:boolean;data?:string;mime_type?:string;owned_content_id?:string}>({method:'content.invoice-download', params:{onion,content_id:item.id,operation_id:invoice.operation_id}, maxRetries:1, timeout:960000})
          if (paymentOperations.selected(operation) && (file.owned || file.data !== undefined)) openPurchased(item,file.data,file.mime_type,onion,file.owned_content_id)
        }
      } else if (onchainAttempt.value && !onchainAttempt.value.retired_unallocated && !onchainAttempt.value.external_exposure) {
        await pollOnchain(onchainAttempt.value.operation_id)
      }
    } catch { /* Keep the original operation and retry while this file is open. */ }
    finally {
      paymentOperations.finish(operation)
      if (generation === paymentGeneration.value && activePaymentMatches(onion,item.id)
        && (savedCashuPayment.value || cashuRecoveryError.value || onchainLookupError.value || lnReceiptReadError.value || (hasBlockingLightningReceipt.value && !lnReceipt.value?.external_exposure) || (onchainAttempt.value && !onchainAttempt.value.external_exposure))) schedulePaymentResume()
    }
  }, delay)
}
const CASHU_RECOVERY_ERROR = 'Could not confirm this Cashu payment. Reopen this file to check the original attempt before paying again.'
const INVOICE_CREATION_ERROR = 'Could not create a Lightning invoice. Try again or choose another method.'
const INVOICE_RECOVERY_ERROR = 'Could not check the Lightning payment. Please try again.'
const ONCHAIN_RECOVERY_ERROR = 'Could not confirm this Bitcoin payment. Reopen this file to check the original attempt before paying again.'
async function customerPaymentRpc<T>(options: Parameters<typeof rpcClient.call>[0], message: string): Promise<T> {
  try { return await rpcClient.call<T>(options) }
  catch (cause) {
    const reason = cause instanceof Error ? cause.message : ''
    // Only known, fixed pre-payment failures are safe customer messages. Keep
    // provider diagnostics private and never imply that a rejected quote paid.
    const known: Record<string, string> = {
      "No spendable balance at the seller's mint; no intent was created": 'Your Cashu wallet has no spendable balance for this seller. Choose another payment method.',
      'Offer uses another wallet network; no intent was created': 'This seller uses a different Bitcoin network. Choose another payment method.',
      'Authorization cancelled': 'Payment cancelled.',
      'Session expired': 'Please sign in again.',
    }
    if (reason.includes(EXPIRED_CASHU_QUOTE_NATIVE)) throw new Error(EXPIRED_CASHU_QUOTE_ERROR)
    throw new Error(known[reason] ?? message)
  }
}
function cashuCustomerRpc<T>(options: Parameters<typeof rpcClient.call>[0], message = CASHU_RECOVERY_ERROR): Promise<T> {
  return customerPaymentRpc<T>(options, message)
}
function invoiceCustomerRpc<T>(options: Parameters<typeof rpcClient.call>[0], message = INVOICE_RECOVERY_ERROR): Promise<T> {
  return customerPaymentRpc<T>(options, message)
}
function onchainCustomerRpc<T>(options: Parameters<typeof rpcClient.call>[0], message = ONCHAIN_RECOVERY_ERROR): Promise<T> {
  return customerPaymentRpc<T>(options, message)
}
async function lookupCashuPurchase(onion: string, item: CatalogItem, generation: number) {
  const selected = () => paymentGeneration.value === generation && activePaymentMatches(onion, item.id)
  try {
    const state = await cashuCustomerRpc<{attempts?: Array<{operation_id?: string;state?: string}>}>({method:'content.payment-status',params:{onion,content_id:item.id},timeout:15000})
    if (!Array.isArray(state?.attempts)) throw new Error('Could not check your payment. Reconnecting…')
    if (selected()) {
      // A readable node response cannot erase an unreadable local payment marker.
      try {
        const local = readCashuAttempt(onion,item.id)
        const active = state.attempts.filter(attempt => attempt.state !== 'cancelled_unspent')
        const onlyAttempt = active.length === 1 ? active[0] : undefined
        const intent = onlyAttempt?.state === 'intent' ? onlyAttempt.operation_id : null
        unspentCashuIntent.value = intent && /^[a-f0-9-]{36}$/i.test(intent) && (!local || (local.quote.operation_id === intent && !local.dispatched)) ? intent : null
        cashuRecoveryError.value = false
        cashuRecoveryRequired.value = Boolean(local) || state.attempts.some(attempt => attempt.state !== 'cancelled_unspent')
      } catch { cashuRecoveryError.value = true }
    }
    if (selected() && state.attempts.some(attempt => attempt.state !== 'cancelled_unspent')) {
      cashuRecoveryRequired.value=true
      savedCashuPayment.value = state.attempts.some(attempt => ['accepted_payment_unconfirmed','token_prepared_settlement_unconfirmed','settled_delivery_pending','delivered'].includes(attempt.state ?? ''))
    }
  } catch (error) {
    if (selected()) { unspentCashuIntent.value=null;cashuRecoveryError.value=true;lnError.value=error instanceof Error?error.message:'Could not verify saved purchases' }
  }
}
async function lookupNodeInvoice(onion:string,item:CatalogItem,generation:number) {
  const selected=()=>paymentGeneration.value===generation&&activePaymentMatches(onion,item.id)
  try {
    const result=await invoiceCustomerRpc<{attempt:null|{operation_id:string;price_sats:number;external_exposure:boolean;native_failed?:boolean;native_succeeded?:boolean;status:null|{payment_hash:string;bolt11:string|null;state:string;can_switch_method:boolean}}}>({method:'content.invoice-attempt',params:{onion,content_id:item.id},timeout:15000})
    if(!selected())return
    if(!Object.prototype.hasOwnProperty.call(result,'attempt'))throw Error('Could not verify saved invoice operations')
    const attempt=result.attempt;if(!attempt)return
    if (!/^[a-f0-9-]{36}$/i.test(attempt.operation_id) || !Number.isSafeInteger(attempt.price_sats) || attempt.price_sats <= 0) throw Error('Saved invoice identity is invalid; do not pay again')
    invoiceOperationId.value=attempt.operation_id
    invoiceOperationExternalExposure.value=attempt.external_exposure
    if(!attempt.status?.payment_hash){lnReceiptReadError.value=true;return}
    if (!/^[a-f0-9]{64}$/i.test(attempt.status.payment_hash) || !['prepared','dispatched','issued','cancel_requested','canceled_unpaid','settled'].includes(attempt.status.state)) throw Error('Saved invoice status is invalid; do not pay again')
    const state=attempt.status.state==='settled'||attempt.native_succeeded===true?'succeeded':(attempt.status.state==='canceled_unpaid'&&attempt.status.can_switch_method)||(!attempt.external_exposure&&attempt.native_failed===true)?'failed':'pending'
    const receipt:LightningReceipt={operation_id:attempt.operation_id,external_exposure:attempt.external_exposure,origin:attempt.external_exposure?'external':'native',bolt11:attempt.status.bolt11 || undefined,payment_hash:attempt.status.payment_hash,price_sats:attempt.price_sats,state}
    try { readReceipt(onion,item.id) } catch {
      const key=receiptKey(onion,item.id), raw=localStorage.getItem(key)
      if(raw!==null){
        if(new TextEncoder().encode(raw).length>65536) throw Error('Saved browser receipt is too large to reconcile automatically; the original node operation is retained')
        localStorage.setItem(`${key}:unreadable`,raw)
        // A valid owner-node operation is durable before replacing this supplemental copy.
        localStorage.setItem(key,JSON.stringify(receipt))
      }
    }
    const previous=readReceipt(onion,item.id)
    keepReceipt(onion,item.id,receipt,selected,previous?.state==='failed'?previous.operation_id:undefined);lnReceiptReadError.value=false
  }catch(error){if(selected()){lnReceiptReadError.value=true;lnError.value=error instanceof Error?error.message:'Could not verify original invoice; do not pay again'}}
}
async function permitFreshOtherRail(item: CatalogItem, onion: string, recoverInvoice = false, recoverOnchain = false) {
  const generation=paymentGeneration.value
  await cashuLookup
  if (paymentGeneration.value!==generation || !activePaymentMatches(onion,item.id)) return false
  // An external QR is only a receive request. It can remain in the original
  // journal while the customer chooses another rail; no node wallet send has
  // been dispatched. A node funding plan or an unreadable original stays gated.
  const externalOnchainQuote = onchainAttempt.value?.external_exposure === true
    && onchainAttempt.value.paid === false && !onchainAttempt.value.txid
    && !onchainAttempt.value.change_allocation_ambiguous
  if (!recoverOnchain && ((onchainAttempt.value && !externalOnchainQuote) || (onchainLookupError.value && !externalOnchainQuote))) {
    lnError.value='Your Bitcoin payment is still being checked.'; return false
  }
  // The initial lookup predates a quote created in this open dialog. Refresh
  // its owner state before switching, rather than treating that fresh quote
  // as an indefinitely pending payment. A dispatched local marker still wins.
  if (!unspentCashuIntent.value && cashuQuote.value && !savedCashuPayment.value && !cashuRecoveryError.value) {
    try {
      const local = readCashuAttempt(onion, item.id)
      if (local && !local.dispatched && local.quote.operation_id === cashuQuote.value.operation_id) {
        await lookupCashuPurchase(onion, item, generation)
        if (paymentGeneration.value !== generation || !activePaymentMatches(onion, item.id)) return false
      }
    } catch { cashuRecoveryError.value = true }
  }
  // Choosing a different rail is an explicit request to abandon an unspent
  // quote. Only authoritative cancellation permits the new payment; a lost
  // reply or concurrent spend keeps the original operation blocked.
  const intent = unspentCashuIntent.value
  if (intent && !cashuRecoveryError.value && !savedCashuPayment.value) {
    const operation = paymentOperations.begin('cashu-switch', onion, item.id)
    if (!operation) return false
    try {
      const local = readCashuAttempt(onion, item.id)
      if (local && (local.dispatched || local.quote.operation_id !== intent)) return false
      const result = await cashuCustomerRpc<{state?: string; operation_id?: string}>({
        method: 'content.cancel-purchase', params: {onion, operation_id: intent}, timeout: 60000, maxRetries: 1,
      }, 'Could not switch payment method yet. Please try again.')
      if (result.state !== 'cancelled_unspent' || result.operation_id !== intent) throw Error('Could not switch payment method yet. Please try again.')
      const latest = readCashuAttempt(onion, item.id)
      if (latest && (latest.dispatched || latest.quote.operation_id !== intent)) return false
      if (latest) clearCashuAttempt(onion, item.id)
      if (!paymentOperations.selected(operation)) return false
      unspentCashuIntent.value = null; cashuQuote.value = null; cashuRecoveryRequired.value = false
    } catch (error) {
      if (paymentOperations.selected(operation)) lnError.value = error instanceof Error ? error.message : 'Could not switch payment method yet. Please try again.'
      return false
    } finally { paymentOperations.finish(operation) }
  }
  if (hasBlockingCashuPurchase.value) { lnError.value = cashuRecoveryError.value ? 'Could not check your saved payments. Reconnecting…' : 'Finishing your existing Cashu purchase…'; return false }
  const externalLightningQuote = lnReceipt.value?.external_exposure === true
    && lnReceipt.value.state !== 'succeeded' && lnReceipt.value.state !== 'failed'
  if (!recoverInvoice && hasBlockingLightningReceipt.value && (!externalLightningQuote || lnReceiptReadError.value)) {
    lnError.value='Your Lightning payment is still being checked.';return false
  }
  return true
}


// Pay-from-another-wallet QR view: tabbed like the wallet's Send/Receive modal,
// on-chain first (the default).
const qrTab = ref<'onchain' | 'lightning'>('onchain')
const invoiceData = ref<{ bolt11: string; payment_hash: string; price_sats: number } | null>(null)
const invoiceQr = ref('')
const invoiceWaiting = ref(false)
const externalChecking = ref(false)
const invoiceError = ref('')
const invoiceCopied = ref(false)
const invoiceExpanded = ref(false)
const invoiceOperationId = ref<string | null>(null)
const invoiceOperationExternalExposure = ref(false)
// On-chain QR (pay the seller's address from any external wallet).
const onchainAttempt = ref<OnchainAttempt | null>(null)
const onchainLookupError = ref(false)
const onchainFeeCap = ref('1000')
const onchainData = ref<{ address: string; amount_sats: number } | null>(null)
const onchainQr = ref('')
const onchainWaiting = ref(false)
const onchainError = ref('')
const onchainCopied = ref(false)
const lnPaying = ref(false)
const lnError = ref('')
type LightningReceipt = { operation_id?: string; external_exposure?: boolean; origin?: 'native' | 'external'; bolt11?: string; payment_hash: string; price_sats: number; state?: 'pending' | 'succeeded' | 'failed'; failure_reason?: string }
const lnReceipt = ref<LightningReceipt | null>(null)
const lnReceiptReadError = ref(false)
const savedLightningAction = (receipt: LightningReceipt) => receipt.external_exposure === true
  ? 'This invoice belongs to your other wallet. Open that request, or choose another method if you have not paid it.'
  : 'Your saved Lightning payment may still be processing. Reopen this file to check the same attempt before paying again.'
const canRetryNative = computed(()=>Boolean(lnReceipt.value?.operation_id && lnReceipt.value.state==='failed' && lnReceipt.value.origin==='native' && lnReceipt.value.external_exposure===false))
const hasBlockingLightningReceipt = computed(() => lnReceiptReadError.value || Boolean(lnReceipt.value && lnReceipt.value.state !== 'failed'))
const hasReadyExternalInvoice = computed(() => lnReceipt.value?.external_exposure === true
  && lnReceipt.value.origin === 'external' && lnReceipt.value.state === 'pending'
  && !!lnReceipt.value.bolt11 && !!lnReceipt.value.payment_hash && !lnReceiptReadError.value)
const hasBlockingLightningForCashu = computed(() => hasBlockingLightningReceipt.value && !(
  !lnReceiptReadError.value && lnReceipt.value?.origin === 'external'
  && !!lnReceipt.value.operation_id && lnReceipt.value.external_exposure === true
  && lnReceipt.value.state === 'pending'
))
const hasBlockingOnchainForCashu = computed(() => onchainLookupError.value || Boolean(onchainAttempt.value && !(
  onchainAttempt.value.external_exposure === true && onchainAttempt.value.phase === 'quoted'
  && onchainAttempt.value.paid === false && !onchainAttempt.value.txid
  && !onchainAttempt.value.plan_sha256 && !onchainAttempt.value.template_sha256
  && !onchainAttempt.value.change_allocation_ambiguous && !onchainAttempt.value.retired_unallocated
)))
const paymentActionBusy = computed(() => paymentOperations.busy.value || lnPaying.value || onchainPaying.value || ecashPreparing.value || downloading.value === payItem.value?.id)
function activePaymentMatches(onion: string, id: string) {
  return payItem.value?.id === id && (props.peerId || currentPeer.value?.onion) === onion
}
function receiptKey(onion: string, id: string) { return `peer-file-lightning:${onion}:${id}` }
function readReceipt(onion: string, id: string): LightningReceipt | null {
  const raw = localStorage.getItem(receiptKey(onion, id))
  if (!raw) return null
  const receipt = JSON.parse(raw) as LightningReceipt
  if ((!receipt.bolt11 && !receipt.operation_id) || !/^[a-f0-9]{64}$/i.test(receipt.payment_hash) || (receipt.state !== undefined && !['pending', 'succeeded', 'failed'].includes(receipt.state))) throw new Error('Could not read your payment details. Checking with your node…')
  return receipt
}
function keepReceipt(onion: string, id: string, receipt: LightningReceipt, selected = () => activePaymentMatches(onion, id), replaceFailedOperation?: string) {
  // Must succeed before handing an invoice to a payer. A failed transfer or
  // navigation must never turn Retry into a second payment.
  const previous = readReceipt(onion, id)
  if (previous?.operation_id && previous.operation_id !== receipt.operation_id && !(previous.state === 'failed' && replaceFailedOperation === previous.operation_id)) {
    if (selected()) lnReceipt.value=previous
    return previous
  }
  if (previous?.state === 'succeeded') {
    if (previous.payment_hash !== receipt.payment_hash || previous.price_sats !== receipt.price_sats) throw new Error('A succeeded payment already exists. Recover its original file before replacing this receipt.')
    receipt = { ...receipt, state: 'succeeded' }
  }
  if (previous?.payment_hash === receipt.payment_hash && previous.external_exposure === true) receipt = { ...receipt, external_exposure: true, origin: 'external' }
  localStorage.setItem(receiptKey(onion, id), JSON.stringify(receipt))
  if (selected()) lnReceipt.value = receipt
  return receipt
}
function keepFailedLightningAttempt(onion: string, id: string, receipt: LightningReceipt, reason: string, selected = () => activePaymentMatches(onion, id)) {
  const kept=keepReceipt(onion, id, { ...receipt, state: 'failed', failure_reason: reason }, selected)
  if(kept.operation_id!==receipt.operation_id)return
  if (selected()) lnError.value = `Lightning attempt failed: ${reason}. No sats were sent by this attempt. You can choose another payment method.`
}
type InvoiceLifecycle = { paid?: boolean; state?: string; can_switch_method?: boolean }
function keepCanceledInvoice(onion: string, id: string, receipt: LightningReceipt, result: InvoiceLifecycle | undefined, selected: () => boolean) {
  if (receipt.state === 'succeeded' || result?.paid !== false || result.state !== 'canceled' || result.can_switch_method !== true) return false
  const kept=keepReceipt(onion, id, { ...receipt, state: 'failed', failure_reason: 'Seller confirmed the invoice is canceled and unpaid' }, selected)
  if(kept.operation_id!==receipt.operation_id||kept.payment_hash!==receipt.payment_hash||kept.state!=='failed')return false
  if (selected()) lnError.value = 'The seller confirmed this invoice is canceled and unpaid. You can choose another payment method.'
  return true
}
async function recoverFailedLightningAttempt(onion: string, id: string, receipt: LightningReceipt, selected = () => activePaymentMatches(onion, id)): Promise<'failed' | 'pending' | 'other'> {
  if (receipt.state === 'succeeded') return 'other'
  // Old backends throw for terminal failures. Only LND's matching payment status
  // can distinguish that from a lost reply; never infer failure from error text.
  try {
    const result = await rpcClient.call<{ status?: string; failure_reason?: string }>({
      method: 'lnd.paymentstatus', params: { payment_hash: receipt.payment_hash }, timeout: 15000,
    })
    if (result?.status === 'failed' && receipt.origin === 'native' && receipt.external_exposure === false) {
      keepFailedLightningAttempt(onion, id, receipt, result.failure_reason || 'Payment failed', selected)
      return 'failed'
    }
    if (result?.status === 'pending' || result?.status === 'in_flight') return 'pending'
  } catch { /* unavailable/unknown is still recoverable, never permission to pay again */ }
  try {
    const result = await invoiceCustomerRpc<InvoiceLifecycle>({
      method: receipt.operation_id ? 'content.invoice-recover' : 'content.invoice-status', params: receipt.operation_id ? { onion, content_id: id, operation_id: receipt.operation_id } : { onion, content_id: id, payment_hash: receipt.payment_hash }, timeout: 15000,
    })
    if (keepCanceledInvoice(onion, id, receipt, result, selected)) return 'failed'
    if (result?.paid === true) keepReceipt(onion, id, { ...receipt, state: 'succeeded' }, selected)
    else if (result?.state === 'open' || result?.state === 'accepted') return 'pending'
  } catch { /* Seller outage or old boolean-only response cannot authorize another payment. */ }
  return 'other'
}
const onchainPaying = ref(false)
let onchainPollTimer: ReturnType<typeof setTimeout> | null = null

// Video player modal state
const videoPlayerItem = ref<CatalogItem | null>(null)
const videoPlayerUrl = ref<string | null>(null)
const videoPlayerPaid = ref(false)

const peerDisplayName = computed(() => {
  if (currentPeer.value?.name) return currentPeer.value.name
  if (currentPeer.value?.did) return truncateDid(currentPeer.value.did)
  return props.peerId ? truncateOnion(props.peerId) : 'Peer Files'
})

function goBack() {
  router.push({ name: 'cloud' })
}

onMounted(async () => {
  if (props.peerId) {
    // The peer-name lookup is cosmetic — the catalog only needs the onion we
    // already have. Serialized, it added a full mesh round-trip before the
    // files even started loading.
    await Promise.all([
      rpcClient.federationListNodes()
        .then((result) => {
          const peers = result?.nodes ?? []
          currentPeer.value = peers.find((p: PeerNode) => p.onion === props.peerId) || null
        })
        .catch(() => { /* continue with just the onion address */ }),
      loadCatalog(false),
      loadOwned(),
    ])
  }
  // No peerId → peerOnion is empty and `loading` stays false on its own.
})

function loadCatalog(force = true): Promise<void> {
  const onion = peerOnion.value
  if (!onion) return Promise.resolve()
  // Cloud's scan already fetched this same catalog. Opening it immediately
  // should reuse that result; explicit Retry/refresh still contacts the peer.
  const cached = browseEntry()
  if (!force && cached.data !== null && !cached.error && cached.fetchedAt !== null
    && Date.now() - cached.fetchedAt < 30_000) return Promise.resolve()
  return resources.refresh<PeerBrowse>(`cloud.peer-browse:${onion}`, async () => {
    const t0 = Date.now()
    const result = await rpcClient.call<{ items?: CatalogItem[]; transport?: string }>({
      method: 'content.browse-peer',
      params: { onion },
      timeout: 30000,
      // The caller has its own timeout UX; retry×3 turned one slow peer
      // into a 90s spinner.
      maxRetries: 1,
      dedup: true,
    })
    return { items: result?.items ?? [], transport: result?.transport ?? null, latencyMs: Date.now() - t0 }
  }, { persist: true }) // matches peerBrowseEntry()'s explicit persist:true for this same key
}

// Load visual previews for image and video items when catalog loads.
// Audio files don't need visual thumbnails — they show a waveform icon.
// The fan-out is capped (3 concurrent) and aborts on unmount — it used to
// fire one 30s RPC per media item all at once, unbounded.
const previewAborter = new AbortController()
const thumbnailUrls = new Set<string>()
onUnmounted(() => {
  previewAborter.abort(); closePayModal(); closeViewer()
  for (const url of thumbnailUrls) URL.revokeObjectURL(url)
  thumbnailUrls.clear()
})
const previewQueued = new Set<string>()
let previewQueue: CatalogItem[] = []
let previewWorkers = 0
const PREVIEW_CONCURRENCY = 3

function pumpPreviews(onion: string) {
  while (!previewAborter.signal.aborted && previewWorkers < PREVIEW_CONCURRENCY && previewQueue.length > 0) {
    const item = previewQueue.shift()!
    previewWorkers++
    void loadPreview(onion, item).finally(() => {
      previewWorkers--
      pumpPreviews(onion)
    })
  }
}

watch(catalogItems, (items) => {
  const onion = peerOnion.value
  if (!onion) return
  for (const item of items) {
    const isVisual = item.mime_type.startsWith('image/') || item.mime_type.startsWith('video/')
    if (isVisual && !previewUrls[item.id] && !previewQueued.has(item.id)) {
      previewQueued.add(item.id)
      previewQueue.push(item)
    }
  }
  pumpPreviews(onion)
}, { immediate: true })

async function loadPreview(onion: string, item: CatalogItem) {
  const generation = peerPreviews.currentGeneration()
  const key = JSON.stringify([onion, item.id, item.mime_type, item.size_bytes])
  const show = (blob: Blob) => {
    if (previewAborter.signal.aborted) return
    const url = URL.createObjectURL(blob)
    thumbnailUrls.add(url)
    previewUrls[item.id] = url
  }
  const cached = peerPreviews.get(key)
  if (cached) { show(cached); return }
  try {
    const result = await rpcClient.call<{ data?: string; content_type?: string }>({
      method: 'content.preview-peer',
      params: { onion, content_id: item.id },
      priority: 'background',
      timeout: 30000,
      maxRetries: 1,
      signal: previewAborter.signal,
    })
    if (!previewAborter.signal.aborted && generation === peerPreviews.currentGeneration() && result?.data) {
      const mime = result.content_type || item.mime_type
      const bytes = Uint8Array.from(atob(result.data), c => c.charCodeAt(0))
      const blob = new Blob([bytes], { type: mime })
      peerPreviews.put(key, blob)
      show(blob)
    }
  } catch {
    // Preview not available — icon fallback is fine
  }
}

function truncateDid(did: string): string {
  if (did.length <= 24) return did
  return did.slice(0, 16) + '...' + did.slice(-8)
}

function truncateOnion(onion: string): string {
  if (onion.length <= 20) return onion
  return onion.slice(0, 12) + '...'
}

function formatSize(bytes: number): string {
  if (bytes === 0) return '0 B'
  const units = ['B', 'KB', 'MB', 'GB']
  const i = Math.floor(Math.log(bytes) / Math.log(1024))
  return (bytes / Math.pow(1024, i)).toFixed(i > 0 ? 1 : 0) + ' ' + units[i]
}

function fileIconBg(mime: string): string {
  if (mime.startsWith('image/')) return 'bg-blue-500/15'
  if (mime.startsWith('audio/')) return 'bg-orange-500/15'
  if (mime.startsWith('video/')) return 'bg-pink-500/15'
  if (mime.startsWith('text/')) return 'bg-green-500/15'
  return 'bg-white/10'
}

function fileIconColor(mime: string): string {
  if (mime.startsWith('image/')) return 'text-blue-400'
  if (mime.startsWith('audio/')) return 'text-orange-400'
  if (mime.startsWith('video/')) return 'text-pink-400'
  if (mime.startsWith('text/')) return 'text-green-400'
  return 'text-white/60'
}

function fileIconPath(mime: string): string {
  if (mime.startsWith('image/')) return 'M4 16l4.586-4.586a2 2 0 012.828 0L16 16m-2-2l1.586-1.586a2 2 0 012.828 0L20 14m-6-6h.01M6 20h12a2 2 0 002-2V6a2 2 0 00-2-2H6a2 2 0 00-2 2v12a2 2 0 002 2z'
  if (mime.startsWith('audio/')) return 'M9 19V6l12-3v13M9 19c0 1.105-1.343 2-3 2s-3-.895-3-2 1.343-2 3-2 3 .895 3 2zm12-3c0 1.105-1.343 2-3 2s-3-.895-3-2 1.343-2 3-2 3 .895 3 2zM9 10l12-3'
  if (mime.startsWith('video/')) return 'M15 10l4.553-2.276A1 1 0 0121 8.618v6.764a1 1 0 01-1.447.894L15 14M5 18h8a2 2 0 002-2V8a2 2 0 00-2-2H5a2 2 0 00-2 2v8a2 2 0 002 2z'
  return 'M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z'
}

function accessLabel(access: CatalogItem['access']): string {
  if (access === 'free') return 'Free'
  if (access === 'peersonly') return 'Peers Only'
  if (typeof access === 'object' && 'paid' in access) return `${access.paid.price_sats} sats`
  return String(access)
}

function accessBadgeClass(access: CatalogItem['access']): string {
  if (access === 'free') return 'bg-green-500/15 text-green-400'
  if (access === 'peersonly') return 'bg-blue-500/15 text-blue-400'
  if (typeof access === 'object' && 'paid' in access) return 'bg-orange-500/15 text-orange-400'
  return 'bg-white/10 text-white/50'
}

function isMediaMime(mime: string): boolean {
  return mime.startsWith('image/') || mime.startsWith('video/') || mime.startsWith('audio/')
}

function isPlayable(mime: string): boolean {
  return mime.startsWith('video/') || mime.startsWith('audio/')
}

function isPaidItem(access: CatalogItem['access']): boolean {
  return typeof access === 'object' && 'paid' in access
}

function getItemPrice(access: CatalogItem['access']): number {
  if (typeof access === 'object' && 'paid' in access) return access.paid.price_sats
  return 0
}

// The native seller rejects outputs below its 546-sat dust floor before an
// on-chain offer exists. Keep smaller prices on the seller's other rails.
function canOfferOnchain(access: CatalogItem['access']): boolean {
  return acceptsMethod(access, 'onchain') && getItemPrice(access) >= 546
}

/** Payment methods the seller accepts for this item. Missing/empty = all
 *  (items shared before sellers could restrict methods). */
function acceptsMethod(access: CatalogItem['access'], method: string): boolean {
  if (typeof access !== 'object' || !('paid' in access)) return true
  const accepted = (access.paid as { accepted?: string[] }).accepted
  if (!Array.isArray(accepted) || accepted.length === 0) return true
  return accepted.includes(method)
}

async function downloadFile(item: CatalogItem) {
  const onion = props.peerId || currentPeer.value?.onion
  if (!onion) return
  purchaseError.value = null

  // Already purchased: save from the local cache, no payment.
  if (isOwned(item)) {
    await saveOwned(item)
    return
  }

  const price = getItemPrice(item.access)
  if (price > 0) {
    // Let the buyer choose how to pay (local ecash vs external-wallet QR).
    openPayModal(item)
    return
  }

  // Free / peers-only download: stream straight from the Range-capable proxy
  // (B3) to disk instead of pulling the whole file as a base64 blob over RPC.
  // The old base64-over-RPC path buffered the entire file in node memory AND
  // the browser, which failed outright for large files (#38). A tiny probe
  // first surfaces the real server error (peer unreachable on mesh and Tor)
  // instead of a generic failure (#30).
  downloading.value = item.id
  try {
    const streamUrl = `/api/peer-content/${encodeURIComponent(onion)}/${encodeURIComponent(item.id)}`
    const probe = await probePeerContent(streamUrl)
    if (probe !== true) {
      purchaseError.value = probe
      return
    }
    streamDownload(streamUrl, item)
  } catch (e: unknown) {
    purchaseError.value = e instanceof Error ? e.message : 'Download failed'
  } finally {
    downloading.value = null
  }
}

function openPayModal(item: CatalogItem) {
  if (!fundsNotice.acknowledged.value) {
    pendingPayItem.value = item
    showFundsNotice.value = true
    return
  }
  paymentOperations.releaseExternalQuote()
  if (paymentResumeTimer) { clearTimeout(paymentResumeTimer); paymentResumeTimer = null }
  savedCashuPayment.value = false
  ecashPreparing.value = false
  ecashPlan.value = null
  if (onchainPollTimer) { clearTimeout(onchainPollTimer); onchainPollTimer = null }
  paymentGeneration.value++
  cashuQuote.value = null
  cashuQuoteExpired.value = false
  cashuRecoveryRequired.value = false
  unspentCashuIntent.value = null
  cashuRecoveryError.value = false
  try {
    const saved = readCashuAttempt(props.peerId || currentPeer.value?.onion || '', item.id)
    if (saved) { cashuQuote.value = saved.quote; cashuRecoveryRequired.value = true }
  } catch { cashuRecoveryError.value = true }
  payItem.value = item
  payMode.value = 'choose'
  qrTab.value = 'onchain'
  invoiceData.value = null
  invoiceQr.value = ''
  invoiceWaiting.value = false
  externalChecking.value = false
  invoiceError.value = ''
  invoiceCopied.value = false
  invoiceExpanded.value = false
  invoiceOperationId.value = null
  invoiceOperationExternalExposure.value = false
  onchainAttempt.value = null
  onchainLookupError.value = false
  onchainData.value = null
  onchainQr.value = ''
  onchainWaiting.value = false
  onchainError.value = ''
  onchainCopied.value = false
  lnPaying.value = false
  lnError.value = ''
  lnReceipt.value = null
  lnReceiptReadError.value = false
  try {
    lnReceipt.value = readReceipt(props.peerId || currentPeer.value?.onion || '', item.id)
    if (lnReceipt.value?.state === 'failed') lnError.value = `Previous Lightning attempt failed: ${lnReceipt.value.failure_reason || 'Payment failed'}. You can choose another method.`
  } catch { lnReceiptReadError.value = true; lnError.value = 'Could not read your payment details. Checking with your node…' }
  onchainPaying.value = false
  // Opening the chooser is local UI, not a request to reconcile all wallets.
  // The selected payment endpoint resolves its own retained operation when
  // the customer proceeds. Cancel must never wait for a payment RPC.
  paymentLookupPending.value = false
  cashuLookup = Promise.resolve()

}

function closePayModal() {
  paymentOperations.releaseExternalQuote()
  if (paymentResumeTimer) { clearTimeout(paymentResumeTimer); paymentResumeTimer = null }
  savedCashuPayment.value = false
  paymentGeneration.value++
  if (onchainPollTimer) { clearTimeout(onchainPollTimer); onchainPollTimer = null }
  payItem.value = null
  payMode.value = 'choose'
  ecashPlan.value = null
  cashuQuote.value = null
  cashuQuoteExpired.value = false
  cashuRecoveryRequired.value = false
  unspentCashuIntent.value = null
  cashuRecoveryError.value = false
  ecashPreparing.value = false
  invoiceWaiting.value = false
  externalChecking.value = false
  onchainWaiting.value = false
  onchainPaying.value = false
}

function backToPaymentChoices() {
  paymentOperations.releaseExternalQuote()
  externalChecking.value = false
  if (onchainPollTimer) { clearTimeout(onchainPollTimer); onchainPollTimer = null }
  payMode.value = 'choose'
}

/**
 * Open the "pay from another wallet" view: tabbed QR like the wallet's
 * Send/Receive modal, defaulting to the on-chain tab (so a QR is shown
 * immediately for any external wallet).
 */
function openQrPay() {
  payMode.value = 'qr'
  invoiceError.value = ''
  invoiceWaiting.value = false
  externalChecking.value = false
  onchainError.value = ''
  // Start on the first tab the seller actually accepts.
  if (payItem.value && !canOfferOnchain(payItem.value.access)) {
    qrTab.value = 'lightning'
    if (!invoiceData.value) payWithInvoice()
  } else {
    qrTab.value = 'onchain'
    if (!onchainData.value) loadOnchainQr()
  }
}

/** Switch receive-only QR tabs without checking payment or cancelling either request. */
function selectQrTab(tab: 'onchain' | 'lightning') {
  if (qrTab.value === tab) return
  paymentOperations.releaseExternalQuote()
  externalChecking.value = false
  qrTab.value = tab
  if (tab === 'onchain') {
    if (!onchainData.value && !onchainWaiting.value) {
      loadOnchainQr()
    }
  } else {
    if (onchainPollTimer) { clearTimeout(onchainPollTimer); onchainPollTimer = null }
    onchainPaying.value = false
    if (!invoiceData.value && !invoiceWaiting.value) {
      payWithInvoice()
    }
  }
}

/**
 * On-chain QR: ask the seller for a fresh address + amount, render a
 * `bitcoin:` QR for any external wallet. The customer explicitly checks for
 * payment after sending; merely displaying the QR never polls the seller.
 */
async function lookupOnchainPurchase(onion: string, item: CatalogItem, generation: number) {
  const selected=()=>generation===paymentGeneration.value && activePaymentMatches(onion,item.id)
  try {
    const result=await onchainCustomerRpc<{attempt?:unknown}>({method:'content.onchain-attempt',params:{onion,content_id:item.id},timeout:15000,maxRetries:1})
    if(!selected()) return
    if(!result || !Object.prototype.hasOwnProperty.call(result,'attempt')) throw Error('Could not verify original on-chain operation; do not pay again')
    onchainAttempt.value=result.attempt===null?null:parseOnchainAttempt(result.attempt)
    onchainLookupError.value=false
  } catch(error) {if(selected()){onchainLookupError.value=true;lnError.value=error instanceof Error?error.message:'Could not verify original on-chain purchase'}}
}
async function cancelOriginalOnchain() {
  const item=payItem.value,onion=props.peerId||currentPeer.value?.onion,original=onchainAttempt.value
  if(!item||!onion||!original||paymentActionBusy.value)return
  const operation=paymentOperations.begin('onchain-cancel',onion,item.id);if(!operation)return
  try {
    const result=parseOnchainAttempt(await onchainCustomerRpc({method:'content.onchain-cancel',params:{onion,content_id:item.id,operation_id:original.operation_id},timeout:60000,maxRetries:1}, 'Waiting for Bitcoin payment cancellation confirmation.'))
    if(result.operation_id!==original.operation_id || !result.retired_unallocated || !result.can_switch_method)throw Error('Seller has not confirmed that no address was allocated. Keep the original operation.')
    if(!paymentOperations.selected(operation))return
    onchainAttempt.value=null;onchainLookupError.value=false;lnError.value='Unallocated on-chain request canceled. You can choose another method.'
  }catch(error){if(paymentOperations.selected(operation))lnError.value=error instanceof Error?error.message:'Reconnecting to your wallet…'}
  finally{paymentOperations.finish(operation)}
}
async function loadOnchainQr() {
  const item=payItem.value,onion=props.peerId || currentPeer.value?.onion
  if(!item || !onion) return
  onchainWaiting.value = true; onchainError.value = ''
  if(!onchainAttempt.value && getItemPrice(item.access)<546){onchainWaiting.value=false;onchainError.value='On-chain payment requires at least 546 sats.';return}
  const operation=paymentOperations.begin('onchain-qr',onion,item.id);if(!operation){onchainWaiting.value=false;onchainError.value='Another payment action is finishing. Please try again.';return}
  onchainWaiting.value=true;onchainError.value=''
  try {
    if(onchainLookupError.value) throw Error('Checking your Bitcoin payment…')
    const result=await onchainCustomerRpc<unknown>({method:'content.onchain-expose',params:{onion,content_id:item.id,price_sats:onchainAttempt.value?.price_sats ?? getItemPrice(item.access),...(onchainAttempt.value?{operation_id:onchainAttempt.value.operation_id}:{})},timeout:60000,maxRetries:1})
    const attempt=parseOnchainAttempt(result)
    if(!onchainAttempt.value && attempt.price_sats!==getItemPrice(item.access))throw Error('The seller changed the payment amount; do not pay')
    if(!paymentOperations.selected(operation))return
    onchainAttempt.value=attempt.retired_unallocated?null:attempt
    if(attempt.retired_unallocated){onchainPaying.value=false;return}
    if(attempt.paid){await recoverOnchainDownload(item,onion,attempt,paymentGeneration.value);return}
    if(!attempt.address || !attempt.external_exposure) throw Error('Reconnecting to your wallet…')
    const image=await QRCode.toDataURL(`bitcoin:${attempt.address}?amount=${(attempt.price_sats/1e8).toFixed(8)}`,{margin:1,width:240})
    if(!paymentOperations.selected(operation))return
    onchainData.value={address:attempt.address,amount_sats:attempt.price_sats};onchainQr.value=image
    onchainPaying.value=false
  }catch(error){if(paymentOperations.selected(operation))onchainError.value=error instanceof Error?error.message:'Checking your Bitcoin payment…'}
  finally {if(paymentOperations.finish(operation))onchainWaiting.value=false}
}

async function copyOnchain() {
  const original = onchainData.value
  const generation = paymentGeneration.value
  if (!original) return
  const selected = () => generation === paymentGeneration.value && onchainData.value === original && payItem.value !== null
  try {
    await navigator.clipboard.writeText(original.address)
    if (!selected()) return
    onchainCopied.value = true
    setTimeout(() => { if (selected()) onchainCopied.value = false }, 1500)
  } catch { /* clipboard denied */ }
}

/** Review and confirm the node's saved transaction; never call generic sendcoins. */
async function payOnchain() {
  const item=payItem.value,onion=props.peerId || currentPeer.value?.onion
  if(!item || !onion || paymentActionBusy.value || !await permitFreshOtherRail(item,onion,false,true))return
  if(!onchainAttempt.value && getItemPrice(item.access)<546){lnError.value='On-chain payment requires at least 546 sats.';return}
  const operation=paymentOperations.begin('onchain-send',onion,item.id);if(!operation)return
  const selected=()=>paymentOperations.selected(operation)
  onchainPaying.value=true;lnError.value='';let polling=false
  try {
    if(onchainLookupError.value)throw Error('Could not check your Bitcoin payment. Reconnecting…')
    let attempt=onchainAttempt.value
    if(attempt?.paid){await recoverOnchainDownload(item,onion,attempt,paymentGeneration.value);return}
    if(attempt?.external_exposure) {
      lnError.value='This address belongs to your external wallet request. Use that request or choose another payment method.'
      return
    }
    if(!attempt || attempt.phase==='address_requested') {
      attempt=parseOnchainAttempt(await onchainCustomerRpc({method:'content.onchain-create',params:{onion,content_id:item.id,price_sats:attempt?.price_sats ?? getItemPrice(item.access),...(attempt?{operation_id:attempt.operation_id}:{})},timeout:60000,maxRetries:1}))
      if(!onchainAttempt.value && attempt.price_sats!==getItemPrice(item.access))throw Error('The seller changed the payment amount; do not pay')
      if(!selected())return
      onchainAttempt.value=attempt.retired_unallocated?null:attempt
      if(attempt.retired_unallocated)return
      if(attempt.phase==='address_requested')throw Error('The original seller offer is unresolved. Preserve this operation; no replacement address will be requested.')
    }
    if(!attempt.plan_sha256 && !attempt.template_sha256) {
      const cap=Number(onchainFeeCap.value)
      if(!Number.isSafeInteger(cap)||cap<=0)throw Error('Enter a positive whole-sat maximum fee')
      attempt=parseOnchainAttempt(await rpcClient.call({method:'content.onchain-prepare',params:{onion,content_id:item.id,operation_id:attempt.operation_id,max_fee_sats:cap},timeout:60000,maxRetries:1}))
      if(selected())onchainAttempt.value=attempt.retired_unallocated?null:attempt
      return // A separate click confirms the actual saved fee and transaction.
    }
    if(!selected())return
    attempt=parseOnchainAttempt(await onchainCustomerRpc({method:'content.onchain-pay',params:{onion,content_id:item.id,operation_id:attempt.operation_id,template_sha256:attempt.template_sha256,plan_sha256:attempt.plan_sha256},timeout:120000,maxRetries:1}))
    if(!selected())return
    onchainAttempt.value=attempt.retired_unallocated?null:attempt;if(attempt.retired_unallocated)return;polling=true;void pollOnchain(attempt.operation_id)
  }catch(error){if(selected())lnError.value=error instanceof Error?error.message:'Checking your Bitcoin payment…'}
  finally{if(paymentOperations.finish(operation)&&!polling)onchainPaying.value=false}
}
type OnchainPollScope={item:CatalogItem;onion:string;operationId:string;generation:number}
function onchainScopeSelected(scope:OnchainPollScope){return paymentGeneration.value===scope.generation&&activePaymentMatches(scope.onion,scope.item.id)}
async function recoverOnchainDownload(item:CatalogItem,onion:string,attempt:OnchainAttempt,generation:number) {
  const dl=await onchainCustomerRpc<{owned?:boolean;owned_content_id?:string;mime_type?:string}>({method:'content.onchain-download',params:{onion,content_id:item.id,operation_id:attempt.operation_id},timeout:960000,maxRetries:1})
  if(generation!==paymentGeneration.value||!activePaymentMatches(onion,item.id))return
  onchainPaying.value=false
  if(dl.owned===true)openPurchased(item,undefined,dl.mime_type,onion,dl.owned_content_id)
  else lnError.value='Payment received. Downloading your file…'
}
async function pollOnchain(operationId:string,original?:OnchainPollScope,repeat=true) {
  const item=original?.item||payItem.value,onion=original?.onion||props.peerId||currentPeer.value?.onion
  if(!item||!onion)return
  const scope=original||{item,onion,operationId,generation:paymentGeneration.value}
  const selected=()=>onchainScopeSelected(scope)&&(repeat||(payMode.value==='qr'&&qrTab.value==='onchain'))
  if(!selected())return
  try {
    const attempt=parseOnchainAttempt(await onchainCustomerRpc({method:'content.onchain-recover',params:{onion,content_id:item.id,operation_id:scope.operationId},timeout:60000,maxRetries:1}))
    if(!selected())return
    onchainAttempt.value=attempt.retired_unallocated?null:attempt
    if(attempt.retired_unallocated){onchainPaying.value=false;return}
    if(attempt.paid){await recoverOnchainDownload(item,onion,attempt,scope.generation);return}
    if(!repeat)onchainError.value='No payment received yet. You can check again later.'
  }catch(error){if(selected()){
    const message=error instanceof Error?error.message:'Could not check your payment. Try again.'
    if(repeat)lnError.value=message
    else onchainError.value=message
  }}
  if(repeat&&selected()&&onchainPaying.value)onchainPollTimer=setTimeout(()=>pollOnchain(scope.operationId,scope),5000)
}

/** Spendable balance for a given ecash backend in the current plan. */
function ecashBalanceOf(b: EcashBackend): number {
  if (!ecashPlan.value) return 0
  return b === 'cashu' ? ecashPlan.value.cashu : ecashPlan.value.fedimint
}

/**
 * Read balances and obtain the durable Cashu quote for explicit confirmation.
 * Other ecash balances are informative and never selected as a fallback.
 */
async function prepareEcashPay() {
  const item = payItem.value
  const onion = props.peerId || currentPeer.value?.onion
  if (!item || !onion || paymentActionBusy.value) return
  if (hasBlockingLightningForCashu.value) { lnError.value = 'Check the saved Lightning attempt before choosing another method.'; return }
  const generation = paymentGeneration.value
  await cashuLookup
  if (paymentGeneration.value !== generation || !activePaymentMatches(onion, item.id)) return
  if (hasBlockingLightningForCashu.value) {lnError.value='Your Lightning payment is still being checked.';return}
  if(hasBlockingOnchainForCashu.value){lnError.value='Your Bitcoin payment is still being checked.';return}
  const operation = paymentOperations.begin('prepare-ecash', onion, item.id)
  if (!operation) return
  ecashPreparing.value = true
  purchaseError.value = null
  try {
    let cashu = 0
    let fedimint = 0
    let ark = 0
    try {
      const res = await rpcClient.call<{ cashu_sats?: number; fedimint_sats?: number; ark_sats?: number; total_sats?: number; balance_sats?: number }>({
        method: 'wallet.ecash-balance',
      })
      cashu = res?.cashu_sats ?? res?.balance_sats ?? 0
      fedimint = res?.fedimint_sats ?? 0
      ark = res?.ark_sats ?? 0
    } catch {
      // Couldn't read balances — let the user try anyway (auto backend).
    }
    if (!paymentOperations.selected(operation)) return
    const total = cashu + fedimint
    // Only Cashu currently has recoverable ecash peer-file payments.
    // Never fall through to another wallet when its quote cannot be funded.
    const chosen: EcashBackend | null =
      acceptsMethod(item.access, 'ecash') || hasBlockingCashuPurchase.value ? 'cashu' : null
    ecashPlan.value = { cashu, fedimint, ark, total, chosen }
    if (!chosen) {
      purchaseError.value = 'Fedimint file purchases are temporarily unavailable. Ark cannot pay for peer files yet. Choose another accepted payment method.'
    }
    payMode.value = 'ecash-confirm'
    if (chosen === 'cashu') await requestCashuPurchase(item, onion, operation, false)
  } catch (error) {
    if (paymentOperations.selected(operation)) purchaseError.value = error instanceof Error ? error.message : 'Could not check your Cashu payment. Reconnecting…'
  } finally {
    if (paymentOperations.finish(operation)) ecashPreparing.value = false
  }
}

/**
 * Shared post-payment success handling for ALL payment rails (ecash,
 * lightning-from-node, external invoice QR, on-chain): mark the item owned,
 * open it in-app — audio autoplays in the global bottom-bar player,
 * image/video open in the viewer modal — and refresh the owned list.
 * A browser download used to fire here instead, which silently fails on the
 * mobile companion ("paid but never unlocked"); the viewer's Save button
 * still offers an explicit download.
 */
function openPurchased(item: CatalogItem, base64Data: string | undefined, mimeType?: string, seller?: string, cachedId?: string) {
  const onion = seller || props.peerId || currentPeer.value?.onion
  const url = base64Data !== undefined
    ? URL.createObjectURL(base64ToBlob(base64Data, mimeType || item.mime_type))
    : `/api/peer-content/${encodeURIComponent(onion || "")}/${encodeURIComponent(cachedId || item.id)}`
  if (onion) {
    try { localStorage.removeItem(receiptKey(onion, item.id)) } catch { /* owned cache remains authoritative */ }
    lnReceipt.value = null
  }
  if (onion) ownedKeys.value = new Set(ownedKeys.value).add(ownKey(onion, item.id))
  if (onion) rememberReceivedFile({ onion, content_id: cachedId || item.id, filename: item.filename, mime_type: mimeType || item.mime_type, size_bytes: item.size_bytes })
  const mime = mimeType || item.mime_type
  if (mime.startsWith('audio/')) {
    // Straight to the bottom-bar player — the blob URL intentionally stays
    // alive while the bar owns playback.
    audioPlayer.play(
      url,
      item.filename.split('/').pop() || item.filename,
    )
  } else {
    viewerUrl.value = url
    viewerMime.value = mime
    viewerItem.value = item
  }
  closePayModal()
  void loadOwned()
}

type CashuPurchaseReply = Partial<Omit<CashuQuote, 'state'>> & { state?: string; owned?: boolean; owned_content_id?: string; mime_type?: string; error?: string }
async function requestCashuPurchase(item: CatalogItem, onion: string, operation: NonNullable<ReturnType<typeof paymentOperations.begin>>, confirm: boolean) {
  const selected = () => paymentOperations.selected(operation)
  let saved: ReturnType<typeof readCashuAttempt> = null
  let unreadable = false
  try { saved = readCashuAttempt(onion, item.id) } catch { unreadable = true }
  // A corrupt browser marker may query/recover node-owned state, but cannot
  // supply consent or authorize a newly selected payment.
  const quote = unreadable ? null : saved?.quote || (selected() ? cashuQuote.value : null)
  if (confirm && quote && cashuQuoteIsExpired(quote)) throw new Error(EXPIRED_CASHU_QUOTE_ERROR)
  if (confirm && quote) keepCashuAttempt(onion, item.id, quote, true)
  let result: CashuPurchaseReply
  try { result = await cashuCustomerRpc<CashuPurchaseReply>({
    method: 'content.purchase',
    params: { onion, content_id: item.id, filename: item.filename,
      max_wallet_debit: confirm && quote ? quote.wallet_debit_sats : Number.MAX_SAFE_INTEGER,
      ...(confirm && quote ? { consent: { operation_id: quote.operation_id, envelope_sha256: quote.envelope_sha256, wallet_debit_sats: quote.wallet_debit_sats } } : {}) },
    timeout: 960000, maxRetries: 1,
  }) } catch (error) {
    // This exact native rejection occurs before seller acceptance and wallet
    // authorization. Other failures remain dispatched for journal recovery.
    if (confirm && quote && error instanceof Error && error.message === EXPIRED_CASHU_QUOTE_ERROR && !saved?.dispatched) {
      keepCashuAttempt(onion, item.id, quote, false)
    }
    throw error
  }
  if (result?.state === 'confirmation_required') {
    if (selected()) savedCashuPayment.value = false
    const next = parseCashuQuote(result)
    keepAuthoritativeCashuQuote(onion, item.id, next)
    if (selected()) { cashuQuote.value = next; cashuQuoteExpired.value = false; cashuRecoveryRequired.value = true; cashuRecoveryError.value = false }
    return
  }
  if (result?.state === 'delivered' && result.owned === true && result.owned_content_id) {
    archiveMalformedCashuAttempt(onion, item.id)
    clearCashuAttempt(onion, item.id)
    if (selected()) openPurchased(item, undefined, result.mime_type, onion, result.owned_content_id)
    return
  }
  if (result?.state === 'cancelled_unspent') {
    archiveMalformedCashuAttempt(onion, item.id)
    clearCashuAttempt(onion, item.id)
    if (selected()) { savedCashuPayment.value = false; cashuQuote.value = null; cashuQuoteExpired.value = false; cashuRecoveryRequired.value = false; cashuRecoveryError.value = false; payMode.value = 'choose' }
    return
  }
  throw new Error('Payment is processing. Your file will open when it completes.')
}
async function selectEcashBackend(backend: EcashBackend) {
  if (!ecashPlan.value || paymentActionBusy.value) return
  if (backend !== 'cashu') { purchaseError.value = 'This wallet cannot pay for peer files yet. Fedimint file purchases are temporarily unavailable.'; return }
  ecashPlan.value.chosen = backend
  if (backend === 'cashu') await prepareEcashPay()
}
/** Confirm the reviewed Cashu quote; other ecash rails are not recoverable yet. */
async function confirmEcashPay() {
  const item = payItem.value
  const onion = props.peerId || currentPeer.value?.onion
  const method = ecashPlan.value?.chosen
  if (!item || !onion || !method || paymentActionBusy.value || hasBlockingLightningForCashu.value || hasBlockingOnchainForCashu.value) return
  if (method !== 'cashu') { purchaseError.value = 'This wallet cannot pay for peer files yet. Fedimint file purchases are temporarily unavailable.'; return }
  const operation = paymentOperations.begin('ecash-send', onion, item.id)
  if (!operation) return
  purchaseError.value = null
  try {
    await requestCashuPurchase(item, onion, operation, true)
  } catch (e: unknown) {
    if (paymentOperations.selected(operation)) {
      purchaseError.value = e instanceof Error ? e.message : 'Could not complete payment.'
      if (e instanceof Error && e.message === EXPIRED_CASHU_QUOTE_ERROR) {
        cashuQuoteExpired.value = true
      } else if (!(e instanceof Error && e.message === 'Payment cancelled.')) { savedCashuPayment.value = true; schedulePaymentResume() }
    }
  } finally {
    paymentOperations.finish(operation)
  }
}

async function cancelExpiredCashuQuote() {
  const item = payItem.value
  const onion = props.peerId || currentPeer.value?.onion
  const quote = cashuQuote.value
  if (!item || !onion || !quote || !cashuQuoteExpired.value || paymentActionBusy.value) return
  const operation = paymentOperations.begin('cancel-expired-cashu', onion, item.id)
  if (!operation) return
  purchaseError.value = null
  try {
    const local = readCashuAttempt(onion, item.id)
    if (!local || local.dispatched || local.quote.operation_id !== quote.operation_id) throw new Error('This payment needs recovery before a new quote can be requested.')
    const result = await cashuCustomerRpc<{state?: string; operation_id?: string}>({
      method: 'content.cancel-purchase', params: { onion, operation_id: quote.operation_id }, timeout: 60000, maxRetries: 1,
    }, 'Could not change payment method. Your previous payment is still saved.')
    if (result.state !== 'cancelled_unspent' || result.operation_id !== quote.operation_id) throw new Error('Could not change payment method. Your previous payment is still saved.')
    if (!paymentOperations.selected(operation)) return
    const latest = readCashuAttempt(onion, item.id)
    if (!latest || latest.dispatched || latest.quote.operation_id !== quote.operation_id) throw new Error('Saved payment changed during cancellation; check the original attempt.')
    clearCashuAttempt(onion, item.id)
    cashuQuote.value = null; cashuQuoteExpired.value = false; unspentCashuIntent.value = null
    cashuRecoveryRequired.value = false; cashuRecoveryError.value = false; savedCashuPayment.value = false
    payMode.value = 'choose'
  } catch (error) {
    if (paymentOperations.selected(operation)) purchaseError.value = error instanceof Error ? error.message : 'Could not change payment method. Your previous payment is still saved.'
  } finally { paymentOperations.finish(operation) }
}

/** Ask the seller for a Lightning invoice and render a receive-only QR. */
async function restoreSavedExternalInvoice(item:CatalogItem,onion:string,operationId:string|null,selected:()=>boolean) {
  const result=await invoiceCustomerRpc<{attempt:null|{operation_id:string;price_sats:number;external_exposure:boolean;status:null|{payment_hash:string;bolt11:string|null;state:string}}}>({
    method:'content.invoice-attempt',params:{onion,content_id:item.id,...(operationId?{operation_id:operationId}:{})},timeout:15000,
  })
  if(!selected())return
  const attempt=result.attempt, status=attempt?.status
  if(!attempt || (operationId && attempt.operation_id!==operationId) || !/^[a-f0-9-]{36}$/i.test(attempt.operation_id)
    || attempt.price_sats!==getItemPrice(item.access) || attempt.external_exposure!==true
    || status?.state!=='issued' || !/^[a-f0-9]{64}$/i.test(status.payment_hash) || !status.bolt11)
    throw Error('Your saved invoice is not ready. Try again or choose another method.')
  invoiceOperationId.value=attempt.operation_id
  invoiceOperationExternalExposure.value=true
  const receipt=keepReceipt(onion,item.id,{operation_id:attempt.operation_id,price_sats:attempt.price_sats,
    payment_hash:status.payment_hash,bolt11:status.bolt11,origin:'external',external_exposure:true,state:'pending'},selected)
  if(receipt.operation_id!==attempt.operation_id || !selected())return
  lnReceipt.value=receipt
  invoiceData.value={...receipt,bolt11:status.bolt11}
  let image=''
  try { image=await QRCode.toDataURL(status.bolt11.toUpperCase(),{margin:1,width:240}) } catch { /* Copy remains usable. */ }
  if(selected()){invoiceQr.value=image;invoiceError.value='';lnReceiptReadError.value=false}
}
async function payWithInvoice() {
  const item = payItem.value
  const onion = props.peerId || currentPeer.value?.onion
  if (!item || !onion) return
  invoiceWaiting.value = true; invoiceError.value = ''
  const operation = paymentOperations.begin('invoice', onion, item.id)
  if (!operation) { invoiceWaiting.value = false; invoiceError.value = 'Another payment action is finishing. Please try again.'; return }
  payMode.value = 'qr'
  invoiceError.value = ''
  invoiceWaiting.value = true
  let localRecoveryAttempted=false
  try {
    const saved = readReceipt(onion, item.id)
    const res = saved?.external_exposure===true && saved.state==='pending' && saved.bolt11 && saved.payment_hash
      ? saved
      : saved?.operation_id && saved.state !== 'failed'
      ? await invoiceCustomerRpc<LightningReceipt & {paid?:boolean;error?:string}>({method:'content.invoice-recover',params:{onion,content_id:item.id,operation_id:saved.operation_id,external_exposure:true},timeout:45000,maxRetries:1})
      : (saved?.state === 'failed' ? null : saved) || await invoiceCustomerRpc<LightningReceipt & {paid?:boolean;error?:string}>({method:'content.invoice-create',params:{onion,content_id:item.id,price_sats:getItemPrice(item.access),external_exposure:true},timeout:45000,maxRetries:1},INVOICE_CREATION_ERROR)
    if (paymentOperations.selected(operation) && res?.operation_id) { invoiceOperationId.value=res.operation_id; invoiceOperationExternalExposure.value=true }
    if (!res?.bolt11 || !res?.payment_hash) {
      localRecoveryAttempted=true
      await restoreSavedExternalInvoice(item,onion,res?.operation_id || invoiceOperationId.value,()=>paymentOperations.selected(operation))
      return
    }
    const receipt = keepReceipt(onion,item.id,{...saved,...res,origin:'external',external_exposure:true,state:saved?.state==='succeeded'||('paid' in res && res.paid===true)?'succeeded':'pending'},()=>paymentOperations.selected(operation))
    // Preserve this request even if the modal closed; never expose it in a new modal.
    if (!paymentOperations.selected(operation)) return
    lnReceiptReadError.value=false
    lnReceipt.value = receipt
    invoiceData.value = {...receipt,bolt11:res.bolt11}
    let image = ''
    try { image = await QRCode.toDataURL(res.bolt11.toUpperCase(), { margin: 1, width: 240 }) } catch { /* raw invoice remains usable */ }
    if (!paymentOperations.selected(operation)) return
    invoiceQr.value = image
  } catch (error) {
    if (paymentOperations.selected(operation)) {
      if (!localRecoveryAttempted) {
        localRecoveryAttempted=true
        try { await restoreSavedExternalInvoice(item,onion,invoiceOperationId.value,()=>paymentOperations.selected(operation)); return }
        catch { /* Keep the original error and saved operation. */ }
      }
      invoiceError.value = error instanceof Error ? error.message : 'Could not request an invoice'
    }
  } finally {
    if (paymentOperations.finish(operation)) {
      invoiceWaiting.value = false
      if (invoiceOperationId.value && !lnReceipt.value) lnReceiptReadError.value = true
    }
  }
}

/** Reopen the saved receive-only request without a seller status check or node send. */
async function reopenExternalInvoice() {
  if (!hasReadyExternalInvoice.value || paymentActionBusy.value) return
  qrTab.value = 'lightning'
  payMode.value = 'qr'
  await payWithInvoice()
}

/** A separate user gesture creates a new attempt only after proven native failure. */
async function retryNativeLightning() {
  const item=payItem.value,onion=props.peerId||currentPeer.value?.onion,original=lnReceipt.value
  if(!item||!onion||!original?.operation_id||original.state!=='failed'||original.external_exposure!==false||original.origin!=='native'||paymentActionBusy.value)return
  const generation=paymentGeneration.value
  await cashuLookup
  if(generation!==paymentGeneration.value||!activePaymentMatches(onion,item.id)||hasBlockingCashuPurchase.value)return
  const operation=paymentOperations.begin('native-retry',onion,item.id);if(!operation)return
  const selected=()=>paymentOperations.selected(operation)
  try {
    const result=await invoiceCustomerRpc<LightningReceipt & {paid?:boolean;error?:string}>({method:'content.invoice-retry-native',params:{onion,content_id:item.id,operation_id:original.operation_id,price_sats:original.price_sats},timeout:45000,maxRetries:1})
    if(!result.operation_id||!result.payment_hash||result.operation_id===original.operation_id||result.price_sats!==original.price_sats)throw Error('Your invoice is being prepared. No payment has been sent.')
    const kept=keepReceipt(onion,item.id,{...result,origin:result.external_exposure?'external':'native',external_exposure:result.external_exposure??false,state:result.paid?'succeeded':'pending'},selected,original.operation_id)
    if(!selected()||kept.operation_id!==result.operation_id)return
    if(kept.external_exposure){lnError.value='Waiting for payment from your other wallet.';return}
    invoiceOperationId.value=result.operation_id;invoiceOperationExternalExposure.value=result.external_exposure??false;lnReceiptReadError.value=false
    paymentOperations.finish(operation)
    await payWithLightning()
  }catch(error){
    if(selected()){
      await lookupNodeInvoice(onion,item,generation)
      if(selected())lnError.value=error instanceof Error?error.message:'Your invoice is not available yet. Reconnecting…'
    }
  }finally{paymentOperations.finish(operation)}
}

/** Only authenticated seller terminal evidence releases an externally payable invoice. */
/**
 * Pay the seller's invoice straight from THIS node's Lightning wallet, then
 * release the file. Keep the invoice before payment so uncertain outcomes can
 * retry seller verification and delivery without sending a second payment.
 */
async function payWithLightning() {
  if(canRetryNative.value){await retryNativeLightning();return}
  const item = payItem.value
  const onion = props.peerId || currentPeer.value?.onion
  if (!item || !onion || paymentActionBusy.value) return
  // A damaged browser copy cannot authorize a fresh spend. On this explicit
  // node-wallet action, recover its original owner-node operation first.
  if (lnReceiptReadError.value) {
    await lookupNodeInvoice(onion, item, paymentGeneration.value)
    if (lnReceiptReadError.value && invoiceOperationId.value) {
      try {
        const id = invoiceOperationId.value
        const result = await invoiceCustomerRpc<LightningReceipt>({method:'content.invoice-create',params:{onion,content_id:item.id,operation_id:id,external_exposure:false},timeout:45000,maxRetries:1})
        if (result.operation_id !== id || !/^[a-f0-9]{64}$/i.test(result.payment_hash || '') || result.price_sats !== getItemPrice(item.access)) throw Error('Original invoice is not ready. No payment was sent.')
        keepReceipt(onion,item.id,{...result,origin:result.external_exposure?'external':'native',state:'pending'})
        lnReceiptReadError.value = false
        lnError.value = 'Invoice ready. Press Pay again to use this node’s Lightning wallet.'
      } catch { lnError.value = 'Original invoice is not ready. No payment was sent.' }
      return
    }
    if (lnReceiptReadError.value) return
  }
  if (!await permitFreshOtherRail(item, onion, true)) return
  const operation = paymentOperations.begin('lightning', onion, item.id)
  if (!operation) return
  const selected = () => paymentOperations.selected(operation)
  lnPaying.value = true
  lnError.value = ''
  let inv: LightningReceipt | null = null
  try {
    inv = readReceipt(onion, item.id)
    if (inv && inv.state !== 'failed') {
      const state = await recoverFailedLightningAttempt(onion, item.id, inv, selected)
      if (state === 'failed') return
      if (inv.external_exposure !== false) {
        // Only a receipt explicitly bound to a native node-wallet attempt can
        // reach the node spend path. External and legacy/unknown exposure
        // remain pending when seller status is unavailable or ambiguous.
        const retained = readReceipt(onion, item.id)
        if (retained?.state !== 'succeeded') {
          if (selected()) lnError.value = savedLightningAction(inv)
          return
        }
        inv = retained
      }
      if (state === 'pending' && inv.state !== 'succeeded' && (!inv.operation_id || inv.external_exposure)) {
        if (selected()) lnError.value = savedLightningAction(inv)
        return
      }
    }
    if (!selected()) return
    if (!inv || inv.state === 'failed') {
      const result = await invoiceCustomerRpc<{ bolt11?: string; payment_hash?: string; operation_id?: string; external_exposure?: boolean; price_sats?: number; paid?: boolean; state?: string; error?: string }>({
        method: 'content.invoice-create', params: { onion, content_id: item.id, price_sats: getItemPrice(item.access), external_exposure:false }, timeout: 45000, maxRetries: 1,
      })
      if (selected() && result?.operation_id) { invoiceOperationId.value = result.operation_id; invoiceOperationExternalExposure.value = false }
      if (!result?.operation_id || !result.payment_hash) {
        if (selected() && result?.operation_id) lnReceiptReadError.value = true
        throw new Error('The seller invoice response was incomplete. Reopen this file to recover the original request before paying again.')
      }
      if (!selected()) return
      if(result.price_sats!==undefined && result.price_sats!==getItemPrice(item.access) && result.paid!==true)throw Error('The original invoice has different terms. Review its saved price before paying.')
      inv = { operation_id: result.operation_id, origin:'native', external_exposure:result.external_exposure ?? false, payment_hash:result.payment_hash, price_sats:result.price_sats ?? getItemPrice(item.access), state:result.paid===true?'succeeded':'pending' }
      keepReceipt(onion,item.id,inv,selected)
    }
    if(inv.operation_id && inv.state!=='succeeded') {
      if(!selected())return
      const pay=await rpcClient.call<{status:string;failure_reason?:string}>({method:'content.invoice-pay',params:{onion,content_id:item.id,operation_id:inv.operation_id},timeout:120000,maxRetries:1})
      if(pay.status==='failed' && inv.external_exposure===false){keepFailedLightningAttempt(onion,item.id,inv,pay.failure_reason||'Payment failed',selected);return}
      if(pay.status!=='succeeded'){if(selected())lnError.value='Your node Lightning payment is processing. Reopen this file to check the same attempt before paying again.';return}
      inv={...inv,state:'succeeded'};keepReceipt(onion,item.id,inv,selected)
    }
    const dl = await invoiceCustomerRpc<{ data?: string; owned?: boolean; owned_content_id?: string; mime_type?: string; error?: string }>({
      method: inv.operation_id ? 'content.invoice-download' : 'content.download-peer-invoice',
      params: inv.operation_id ? {onion,content_id:item.id,operation_id:inv.operation_id} : { onion, content_id: item.id, payment_hash: inv.payment_hash, filename: item.filename, price_sats: inv.price_sats, cache_only: true },
      timeout: 960000,
    })
    if (!selected()) return
    if (dl?.data !== undefined || dl?.owned === true) openPurchased(item, dl.data, dl.mime_type, onion)
    else lnError.value = 'Downloading your file…'
  } catch (e: unknown) {
    // A lost creation response can omit the operation ID entirely. Read the
    // buyer journal before deciding whether there is a payment to continue.
    if (!inv && selected()) await lookupNodeInvoice(onion,item,operation.generation)
    if (inv && inv.state !== 'failed' && inv.state !== 'succeeded' && await recoverFailedLightningAttempt(onion, item.id, inv, selected) === 'failed') return
    if (selected()) lnError.value = (e instanceof Error ? e.message : 'Payment or download could not be confirmed')
  } finally {
    if (paymentOperations.finish(operation)) {
      lnPaying.value = false
      if (lnReceipt.value?.state !== 'failed' && (lnReceipt.value?.operation_id || invoiceOperationId.value)) schedulePaymentResume()
    }
  }
}

type InvoicePollScope = { item: CatalogItem; onion: string; invoice: LightningReceipt; generation: number }
function invoiceScopeSelected(scope: InvoicePollScope) {
  return paymentGeneration.value === scope.generation && activePaymentMatches(scope.onion, scope.item.id)
    && payMode.value === 'qr' && qrTab.value === 'lightning'
    && invoiceData.value?.payment_hash === scope.invoice.payment_hash
}
async function pollInvoice(scope: InvoicePollScope) {
  if (!invoiceScopeSelected(scope)) return
  const { item, onion, invoice: inv } = scope
  try {
    const res = await invoiceCustomerRpc<InvoiceLifecycle>({
      method: inv.operation_id ? 'content.invoice-recover' : 'content.invoice-status',
      params: inv.operation_id ? {onion,content_id:item.id,operation_id:inv.operation_id} : { onion, content_id: item.id, payment_hash: inv.payment_hash, filename: item.filename, price_sats: inv.price_sats, cache_only: true }, timeout: 30000,
    })
    if (!invoiceScopeSelected(scope)) return
    if (keepCanceledInvoice(onion, item.id, inv, res, () => invoiceScopeSelected(scope))) {
      invoiceWaiting.value = false
      invoiceData.value = null
      invoiceQr.value = ''
      payMode.value = 'choose'
      return
    }
    if (res?.paid === true) {
      localStorage.setItem(receiptKey(onion, item.id), JSON.stringify({ ...inv, state: 'succeeded' }))
      const dl = await invoiceCustomerRpc<{ data?: string; owned?: boolean; owned_content_id?: string; mime_type?: string; error?: string }>({
        method: inv.operation_id ? 'content.invoice-download' : 'content.download-peer-invoice',
        params: inv.operation_id ? {onion,content_id:item.id,operation_id:inv.operation_id} : { onion, content_id: item.id, payment_hash: inv.payment_hash, filename: item.filename, price_sats: inv.price_sats, cache_only: true }, timeout: 960000, maxRetries: 1,
      })
      if (!invoiceScopeSelected(scope)) return
      if (dl?.data !== undefined || dl?.owned === true) openPurchased(item, dl.data, dl.mime_type, onion, dl.owned_content_id)
      else invoiceError.value = 'Payment received. Check again to open your file.'
      return
    }
    invoiceError.value = 'No payment received yet. You can check again later.'
  } catch (error) {
    if (invoiceScopeSelected(scope)) invoiceError.value = error instanceof Error ? error.message : INVOICE_RECOVERY_ERROR
  }
}

/** A receive-only request is checked once, after the customer explicitly says it was sent. */
async function checkExternalPayment() {
  const item=payItem.value,onion=props.peerId||currentPeer.value?.onion
  if(!item||!onion||payMode.value!=='qr'||externalChecking.value||paymentActionBusy.value)return
  if(qrTab.value==='lightning'&&(!invoiceData.value||!lnReceipt.value))return
  if(qrTab.value==='onchain'&&(!onchainData.value||!onchainAttempt.value))return
  const operation=paymentOperations.begin('external-check',onion,item.id)
  if(!operation)return
  externalChecking.value=true
  if(qrTab.value==='lightning')invoiceError.value=''
  else onchainError.value=''
  try{
    if(qrTab.value==='lightning'){
      await pollInvoice({item,onion,invoice:lnReceipt.value!,generation:paymentGeneration.value})
    }else{
      await pollOnchain(onchainAttempt.value!.operation_id,undefined,false)
    }
  }finally{
    if(paymentOperations.finish(operation))externalChecking.value=false
  }
}

async function copyInvoice() {
  const original = invoiceData.value
  const generation = paymentGeneration.value
  if (!original) return
  const selected = () => generation === paymentGeneration.value && invoiceData.value === original && payItem.value !== null
  try {
    await navigator.clipboard.writeText(original.bolt11)
    if (!selected()) return
    invoiceCopied.value = true
    setTimeout(() => { if (selected()) invoiceCopied.value = false }, 2000)
  } catch { /* clipboard denied */ }
}

/** Play audio/video inline. For free items, downloads full file; for paid, uses the preview. */
async function playMedia(item: CatalogItem) {
  const onion = props.peerId || currentPeer.value?.onion
  if (!onion) return

  const paid = isPaidItem(item.access)

  // Free content: stream via the Range-capable proxy (B3) so the player can
  // seek and start instantly, instead of downloading the whole file as a
  // base64 blob into a non-seekable Blob URL (which broke video/large audio).
  if (!paid) {
    const streamUrl = `/api/peer-content/${encodeURIComponent(onion)}/${encodeURIComponent(item.id)}`
    if (item.mime_type.startsWith('audio/')) {
      audioPlayer.play(streamUrl, item.filename.split('/').pop() || item.filename)
    } else if (item.mime_type.startsWith('video/')) {
      videoPlayerItem.value = item
      videoPlayerUrl.value = streamUrl
      videoPlayerPaid.value = false
    }
    return
  }

  // Paid content: use the preview/download flow below.
  // If we already have a preview blob URL, use it
  const existingUrl = previewUrls[item.id]
  if (existingUrl) {
    if (item.mime_type.startsWith('audio/')) {
      audioPlayer.play(existingUrl, item.filename.split('/').pop() || item.filename)
    } else if (item.mime_type.startsWith('video/')) {
      videoPlayerItem.value = item
      videoPlayerUrl.value = existingUrl
      videoPlayerPaid.value = paid
    }
    return
  }

  // Download the content (preview for paid, full for free)
  playing.value = item.id
  try {
    const method = paid ? 'content.preview-peer' : 'content.download-peer'
    const result = await rpcClient.call<{ data?: string; content_type?: string }>({
      method,
      params: { onion, content_id: item.id },
      timeout: 120000,
    })

    if (result?.data) {
      const mime = result.content_type || item.mime_type
      const bytes = Uint8Array.from(atob(result.data), c => c.charCodeAt(0))
      const blob = new Blob([bytes], { type: mime })
      const blobUrl = URL.createObjectURL(blob)
      previewUrls[item.id] = blobUrl

      if (item.mime_type.startsWith('audio/')) {
        audioPlayer.play(blobUrl, item.filename.split('/').pop() || item.filename)
      } else if (item.mime_type.startsWith('video/')) {
        videoPlayerItem.value = item
        videoPlayerUrl.value = blobUrl
        videoPlayerPaid.value = paid
      }
    } else {
      purchaseError.value = 'No preview data returned — peer may be offline'
    }
  } catch (e: unknown) {
    purchaseError.value = e instanceof Error ? e.message : 'Failed to load media — peer may be offline'
  } finally {
    playing.value = null
  }
}

function closeVideoPlayer() {
  videoPlayerItem.value = null
  videoPlayerUrl.value = null
  videoPlayerPaid.value = false
}

/**
 * Probe the streaming proxy with a 1-byte Range request so we can report the
 * real failure reason (peer offline on both mesh and Tor) before kicking off a
 * browser-managed download that can't surface HTTP status. Returns `true` on
 * success, or a human-readable error string. Aborts immediately on success so
 * a large body is never drained.
 */
async function probePeerContent(url: string): Promise<true | string> {
  const controller = new AbortController()
  try {
    const res = await fetch(url, {
      headers: { Range: 'bytes=0-0' },
      signal: controller.signal,
    })
    if (res.ok || res.status === 206) {
      controller.abort()
      return true
    }
    let msg = `Peer returned an error (${res.status})`
    try {
      const body = await res.json()
      if (body?.error) msg = String(body.error)
    } catch {
      // non-JSON error body — keep the status-based message
    }
    return msg
  } catch (e) {
    return e instanceof Error ? e.message : 'Could not reach the peer — it may be offline'
  }
}

/**
 * Stream a free file to disk via the Range-capable proxy. The browser manages
 * the transfer with constant memory (no base64, no in-memory Blob), so large
 * files download reliably (#38). Same-origin, so the session cookie rides along.
 */
function streamDownload(url: string, item: CatalogItem) {
  const a = document.createElement('a')
  a.href = url
  a.download = item.filename.split('/').pop() || item.filename
  document.body.appendChild(a)
  a.click()
  a.remove()
}

function triggerDownload(base64Data: string, item: CatalogItem) {
  const blob = new Blob(
    [Uint8Array.from(atob(base64Data), c => c.charCodeAt(0))],
    { type: item.mime_type },
  )
  const url = URL.createObjectURL(blob)
  const a = document.createElement('a')
  a.href = url
  a.download = item.filename.split('/').pop() || item.filename
  a.click()
  URL.revokeObjectURL(url)
}

defineExpose({ loadCatalog })
</script>

<style scoped>
.payment-qr-modal {
  max-height: calc(100dvh - 2rem);
  overflow-y: auto;
  overscroll-behavior: contain;
}
.payment-qr-layout {
  min-width: 0;
}
.payment-qr-footer {
  /* Keep Copy above the actions in the same scrollport at short mobile heights. */
  position: static;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1.6fr) minmax(0, 1fr);
  margin: 0.75rem -1.25rem -1.25rem;
  padding: 0.5rem 1.25rem calc(0.5rem + env(safe-area-inset-bottom));
}
.fade-enter-active,
.fade-leave-active {
  transition: opacity 0.2s ease;
}
.fade-enter-from,
.fade-leave-to {
  opacity: 0;
}
@media (max-width: 360px) and (max-height: 650px) {
  .payment-qr-tabs { margin-bottom: 0.5rem; }
  .payment-qr-instructions { margin-top: 0.25rem; font-size: 0.75rem; line-height: 1rem; }
  .payment-qr-graphic { margin-top: 0.5rem; margin-bottom: 0.5rem; padding: 0.5rem; }
  .payment-qr-graphic img { width: 10rem; height: 10rem; }
}
</style>

<style scoped>
@media (max-width: 920px) {
  .peer-files-identity { gap: 8px; }
  .peer-files-connections { width: auto; align-self: center; }
  .peer-files-connections .mode-switcher-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 100%;
    min-width: 0;
    min-height: 32px;
    padding: 4px 10px;
    white-space: nowrap;
    line-height: 1.2;
    font-size: 12px;
  }
}
@media (max-width: 767px) {
  .peer-file-grid { gap: 0.75rem; }
  .peer-file-grid > .glass-card { min-width: 0; }
  .peer-file-grid > .glass-card > .mt-auto { flex-wrap: wrap; gap: 0.5rem; padding: 0.75rem; }
}
</style>

<style>
/* Only the peer-files route owns its inner scroll area. Other dashboard and
   own-file pages retain their existing layout and scroll behavior. */
.dashboard-scroll-panel:has(> .peer-files-page) { overflow: hidden; display: flex; flex-direction: column; }
.dashboard-scroll-panel > .peer-files-page { flex: 1 1 0%; min-height: 0; height: auto; }
.dashboard-scroll-panel:has(> .peer-files-page) > .dashboard-bottom-spacer { display: none; }
</style>
