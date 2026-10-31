<template>
  <main class="archy-shell" aria-labelledby="page-title">
    <header class="archy-header">
      <div>
        <p class="archy-eyebrow">ARCHIPELAGO APP</p>
        <h1 id="page-title">Project workspace</h1>
        <p class="archy-muted">A small, useful starting point for a node app.</p>
      </div>
      <button class="archy-button archy-button-secondary" type="button" @click="reload">
        Refresh
      </button>
    </header>

    <section class="archy-card" aria-labelledby="items-title">
      <div class="archy-section-heading">
        <div>
          <p class="archy-eyebrow">YOUR DATA</p>
          <h2 id="items-title">Items</h2>
        </div>
        <button ref="addButton" class="archy-button" type="button" @click="addItem">Add item</button>
      </div>

      <p v-if="addError" role="alert">Could not add item: {{ addError }}</p>
      <div v-if="status === 'loading'" class="archy-state" role="status">Loading items…</div>
      <div v-else-if="status === 'error'" class="archy-state archy-state-error" role="alert">
        <strong>Items are unavailable.</strong>
        <span>Saved browser data could not be read or updated. Existing data has not been reset. Check browser storage access and try again.</span>
        <button ref="retryButton" class="archy-button archy-button-secondary" type="button" @click="reload">Try again</button>
      </div>
      <div v-else-if="items.length === 0" class="archy-state">
        <strong>No items yet.</strong>
        <span>Create one to see the app's normal success state.</span>
        <button class="archy-button archy-button-secondary" type="button" @click="addItem">Create first item</button>
      </div>
      <ul v-else class="archy-list" aria-live="polite">
        <li v-for="item in items" :key="item.id" class="archy-list-row">
          <div>
            <strong>{{ item.name }}</strong>
            <span class="archy-muted">{{ item.detail }}</span>
          </div>
          <span class="archy-status">Ready</span>
        </li>
      </ul>
    </section>

    <p class="archy-footnote">Items are saved in this browser only, not on your node or other devices. This starter does not require a host handshake.</p>
  </main>
</template>

<script setup lang="ts">
import { nextTick, onMounted, ref } from 'vue'
import { readItems, addItem as persistItem } from './items.mjs'

type Item = { id: number; name: string; detail: string }
const status = ref<'ready' | 'loading' | 'error'>('loading')
const items = ref<Item[]>([])
const addError = ref('')

const addButton = ref<HTMLButtonElement | null>(null)
const retryButton = ref<HTMLButtonElement | null>(null)

function preserveActionFocus(event?: MouseEvent) {
  const trigger = event?.currentTarget
  if (!(trigger instanceof HTMLElement) || document.activeElement !== trigger) return
  // Conditional empty/error actions disappear after success. Keep keyboard users
  // in this section, without stealing focus from a still-mounted control.
  void nextTick(() => {
    if (!trigger.isConnected && document.activeElement === document.body) {
      (status.value === 'error' ? retryButton.value : addButton.value)?.focus()
    }
  })
}

function addItem(event?: MouseEvent) {
  addError.value = ''
  try {
    items.value = persistItem(window.localStorage)
    status.value = 'ready'
  } catch (error) {
    // A refused append does not make otherwise readable saved items unavailable.
    try {
      items.value = readItems(window.localStorage)
      status.value = 'ready'
      addError.value = error instanceof Error ? error.message : 'Unable to save a new item.'
    } catch { status.value = 'error' }
  }
  preserveActionFocus(event)
}

function reload(event?: MouseEvent) {
  addError.value = ''
  status.value = 'loading'
  try {
    items.value = readItems(window.localStorage)
    status.value = 'ready'
  } catch { status.value = 'error' }
  preserveActionFocus(event)
}
onMounted(reload)
</script>
