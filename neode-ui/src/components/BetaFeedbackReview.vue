<template>
  <section v-if="open" class="feedback-review glass-card" role="dialog" aria-modal="true" aria-labelledby="feedback-title">
    <header><h2 id="feedback-title">Beta feedback</h2><button type="button" aria-label="Close beta feedback" @click="close">×</button></header>
    <div class="content">
      <template v-if="!published">
      <p>Reports are saved privately first. Nothing is shared until you review and publish it.</p>
      <p>Publishing sends a public issue to Archipelago’s canonical ngit repository over Nostr, labelled “feedback from beta”. It uses the public profile you choose below. This is not a private support message.</p>
      <label v-if="reports.length">Saved private reports<select :value="draft?.id ?? ''" :disabled="busy" @change="resume(($event.target as HTMLSelectElement).value)"><option value="">Choose a saved report</option><option v-for="report in reports" :key="report.id" :value="report.id">{{ report.subject }} · {{ report.published ? 'Published' : 'Saved' }}</option></select></label>
      <p v-if="unreadableReports">{{ unreadableReports }} saved report(s) could not be opened. Their private files were preserved.</p>
      <label>Public author<select v-model="identityId" :disabled="!!draft || busy"><option value="">Choose a profile</option><option v-for="identity in identities" :key="identity.id" :value="identity.id">{{ identity.name }} · {{ identity.nostr_pubkey.slice(0, 12) }}</option></select></label>
      <p v-if="draft && !identityId">The original public author is unavailable. Restore that profile to publish this saved report.</p>
      <p v-if="draft">Private report: <code>{{ draft.id }}</code></p>
      <form @submit.prevent="collect">
        <fieldset :disabled="busy || !!draft?.signed_event">
          <label>Subject<input v-model="description.subject" maxlength="160" required></label>
          <label>Description<textarea v-model="description.description" rows="3" /></label>
          <label>Steps to reproduce<textarea v-model="description.reproduction" rows="2" /></label>
          <label>Expected<textarea v-model="description.expected" rows="2" /></label>
          <label>What happened<textarea v-model="description.actual" rows="2" /></label>
          <button v-if="!draft" type="submit" :disabled="!identityId">Collect private diagnostics</button>
        </fieldset>
      </form>
      <div v-if="draft && !draft.signed_event">
        <fieldset class="diagnostics"><legend>Diagnostic sections to share</legend><label v-for="key in Object.keys(draft.diagnostics)" :key="key" class="ack"><input v-model="sections" type="checkbox" :value="key" :disabled="busy">{{ key.split('_').join(' ') }}</label></fieldset>
        <label>Optional screenshot storage<select v-model="server" :disabled="busy"><option value="">No screenshots</option><option v-for="item in destinations?.servers ?? []" :key="item" :value="item">{{ item }}</option></select></label>
        <p v-if="destinations && !destinations.servers.length">This author has no configured public Blossom server. You can publish without a screenshot.</p>
        <button type="button" :disabled="busy || !destinations" @click="prepare">Update reviewed preview</button>
        <button type="button" :disabled="busy || !draft.destination?.server || draft.attachments.length >= 3" @click="capture">Capture screenshot</button>
        <label class="file-label">Or choose a screenshot<input type="file" accept="image/png" :disabled="busy || !draft.destination?.server || draft.attachments.length >= 3" @change="chooseImage"></label>
      </div>
      <FeedbackScreenshotEditor v-if="editingImage" :blob="editingImage" @cancel="editingImage = null" @apply="attach" />
      <div v-for="image in draft?.attachments ?? []" :key="image.sha256" class="attachment">
        <img v-if="previews[image.sha256]" :src="previews[image.sha256]" alt="Screenshot that will be shared publicly">
        <p>{{ image.width }} × {{ image.height }} · {{ image.bytes }} bytes</p>
        <p v-if="image.uploaded">This copy has already been uploaded. Removing it here cannot remove the public copy.</p>
        <button v-if="!draft?.signed_event" type="button" :disabled="busy" @click="remove(image.sha256)">Remove screenshot</button>
      </div>
      <div v-if="draft?.destination" class="preview">
        <h3>Exact public report</h3>
        <p>Author: <code>{{ draft.author_pubkey }}</code></p>
        <p>Repository: Archipelago · Label: feedback from beta</p>
        <p>Issue relays: {{ draft.destination.relays.join(', ') }}</p>
        <p v-if="draft.attachments.length">Screenshot store: {{ draft.destination.server }}. Uploading makes these images public even if issue delivery fails.</p>
        <textarea :value="JSON.stringify(draft.preview, null, 2)" readonly rows="14" aria-label="Exact outgoing issue event" />
        <label class="ack"><input v-model="acknowledged" type="checkbox" :disabled="busy">I reviewed the public author, report, destinations and screenshot pixels, including private details.</label>
        <p v-if="dirty">Update the preview to include your latest edits before publishing.</p>
        <button type="button" :disabled="busy || !acknowledged || dirty || !!editingImage || !identityId || published" @click="publish">{{ draft.signed_event ? 'Retry the same report' : 'Publish feedback' }}</button>
      </div>
      <p v-if="busy" role="status">{{ progress }}</p>
      <p v-if="error" role="alert">{{ error }}</p>
      </template>
      <PaymentSuccessPane v-else :amount="0" verb="Feedback published" method-label="Archipelago · ngit" :rows="[{ label: 'Nostr event ID', value: draft?.signed_event?.id ?? '' }]" note="Your public report was acknowledged by the repository relays. This confirms delivery, not maintainer review." @done="close" />
      <details v-if="draft?.attempts.length"><summary>Delivery receipts</summary><pre>{{ JSON.stringify(draft.attempts, null, 2) }}</pre><p>These are browser-observed relay acknowledgements, retained on your node.</p></details>
    </div>
    <footer><button type="button" @click="close">Close</button></footer>
  </section>
</template>
<script setup lang="ts">
import { computed, onBeforeUnmount, reactive, ref, watch } from 'vue'
import type { NsiteIdentity } from '@/services/nsitePublishing'
import { feedbackIdentities, listFeedback, collectFeedback, loadFeedback, feedbackDestinations, prepareFeedback, retainedScreenshot, stageScreenshot, removeScreenshot, publishFeedback, type FeedbackDraft, type FeedbackDescription, type FeedbackOperation, type FeedbackSummary } from '@/services/betaFeedback'
import { captureFeedbackScreenshot } from '@/services/feedbackScreenshot'
import FeedbackScreenshotEditor from './FeedbackScreenshotEditor.vue'
import PaymentSuccessPane from './PaymentSuccessPane.vue'
const props = defineProps<{ open: boolean; resumeId?: string; operation?: FeedbackOperation }>()
const emit = defineEmits<{ close: []; saved: [id: string]; published: [eventId: string] }>()
const identities = ref<NsiteIdentity[]>([]), identityId = ref(''), server = ref('')
const description = reactive<FeedbackDescription>({ subject: '', description: '', reproduction: '', expected: '', actual: '' })
const draft = ref<FeedbackDraft | null>(null)
const destinations = ref<Awaited<ReturnType<typeof feedbackDestinations>> | null>(null)
const busy = ref(false), progress = ref(''), error = ref(''), acknowledged = ref(false), published = ref(false)
const reports = ref<FeedbackSummary[]>([]), unreadableReports = ref(0)
const sections = ref<string[]>([])
const editingImage = ref<Blob | null>(null), previews = reactive<Record<string, string>>({})
const dirty = computed(() => !!draft.value && (JSON.stringify(sections.value) !== JSON.stringify(draft.value.diagnostic_sections) || JSON.stringify(description) !== JSON.stringify(draft.value.description) || (server.value || null) !== draft.value.destination?.server))
function dropPreviews() { for (const key of Object.keys(previews)) { URL.revokeObjectURL(previews[key]!); delete previews[key] } }
onBeforeUnmount(dropPreviews)
watch([description, server, sections], () => { acknowledged.value = false }, { deep: true })
async function show(value: FeedbackDraft) {
  draft.value = value; emit('saved', value.id)
  if (!reports.value.some(r => r.id === value.id)) reports.value.unshift({ id: value.id, subject: value.description.subject, created_at: 0, published: false })
  for (const attachment of value.attachments) {
    if (!previews[attachment.sha256]) previews[attachment.sha256] = URL.createObjectURL(await retainedScreenshot(value, attachment.sha256))
  }
  for (const key of Object.keys(previews)) if (!value.attachments.some(a => a.sha256 === key)) { URL.revokeObjectURL(previews[key]!); delete previews[key] }
}
async function work(label: string, action: () => Promise<void>) {
  if (busy.value) return
  busy.value = true; progress.value = label; error.value = ''
  try { await action() } catch (e) { error.value = e instanceof Error ? e.message : 'Could not complete feedback. Your saved draft is retained.' }
  finally { busy.value = false }
}
watch(() => props.open, open => { if (open) void work('Opening private feedback…', async () => {
  const [profiles, savedReports] = await Promise.all([feedbackIdentities(), listFeedback()])
  identities.value = profiles; reports.value = savedReports.reports; unreadableReports.value = savedReports.unavailable
  if (props.resumeId) await restore(props.resumeId)
}) }, { immediate: true })
async function restore(id: string) {
  const saved = await loadFeedback(id)
  const identity = identities.value.find(i => i.nostr_pubkey === saved.author_pubkey)
  identityId.value = identity?.id ?? ''; acknowledged.value = false; editingImage.value = null
  published.value = saved.attempts.some(a => a.results.some(r => r.outcome === 'accepted'))
  sections.value = [...saved.diagnostic_sections]; Object.assign(description, saved.description); server.value = saved.destination?.server ?? ''
  await show(saved)
  if (!saved.signed_event) destinations.value = await feedbackDestinations(saved.author_pubkey)
}
async function resume(id: string) { if (id) await work('Opening the saved private report…', () => restore(id)) }
async function collect() { await work('Collecting bounded diagnostics…', async () => {
  const identity = identities.value.find(i => i.id === identityId.value)
  if (!identity) throw new Error('Choose a public profile first')
  const saved = await collectFeedback(identity, { ...description }, props.operation); sections.value = [...saved.diagnostic_sections]; Object.assign(description, saved.description); await show(saved)
  progress.value = 'Reading signed public destinations…'; destinations.value = await feedbackDestinations(saved.author_pubkey)
}) }
async function prepare() { await work('Preparing the exact public preview…', async () => {
  if (!draft.value || !destinations.value) return
  const saved = await prepareFeedback(draft.value, { ...description }, sections.value, destinations.value.repository, destinations.value.serverList, server.value || null)
  Object.assign(description, saved.description); acknowledged.value = false; await show(saved)
}) }
async function capture() { await work('Choose the window to capture…', async () => {
  const captured = await captureFeedbackScreenshot(); editingImage.value = captured.blob; captured.remove()
}) }
async function chooseImage(event: Event) {
  const input = event.target as HTMLInputElement, file = input.files?.[0]
  if (file) {
    const header = new Uint8Array(await file.slice(0, 24).arrayBuffer())
    const valid = header.length === 24 && header.slice(0, 8).every((b, i) => b === [137,80,78,71,13,10,26,10][i])
    const view = new DataView(header.buffer)
    if (!valid || file.size > 4 * 1024 * 1024 || view.getUint32(16) > 4096 || view.getUint32(20) > 4096) error.value = 'Choose a PNG screenshot up to 4096 × 4096 and 4 MiB.'
    else editingImage.value = file
  }
  input.value = ''
}
async function attach(blob: Blob) { await work('Saving reviewed screenshot privately…', async () => {
  if (!draft.value) return
  const saved = await stageScreenshot(draft.value, blob); editingImage.value = null; acknowledged.value = false; await show(saved)
}) }
async function remove(hash: string) { await work('Removing screenshot from the report…', async () => {
  if (!draft.value) return
  acknowledged.value = false; await show(await removeScreenshot(draft.value, hash))
}) }
async function publish() { await work('Publishing the reviewed report…', async () => {
  const identity = identities.value.find(i => i.id === identityId.value)
  if (!identity || !draft.value || dirty.value) throw new Error('Review the current report and public author first')
  const saved = await publishFeedback(draft.value, identity, acknowledged.value, value => { draft.value = value })
  await show(saved); published.value = true
  if (saved.signed_event) emit('published', saved.signed_event.id)
}) }
function close() { editingImage.value = null; acknowledged.value = false; emit('close') }
</script>
<style scoped>
.feedback-review{position:absolute;inset:0;z-index:50;display:flex;flex-direction:column;min-height:0;background:#000;color:#fff;border-radius:1rem;box-shadow:0 8px 40px #0003}header,footer{display:flex;align-items:center;justify-content:space-between;gap:1rem;padding:1rem;border-bottom:1px solid #8884;flex:none}header h2{font-size:1.2rem;font-weight:600}header button{font-size:1.5rem;line-height:1}footer{border-top:1px solid #8884;border-bottom:0;justify-content:flex-end}.content{min-height:0;overflow-y:auto;overscroll-behavior:contain;padding:1rem}label{display:block;margin:.75rem 0}input:not([type=checkbox]),textarea,select{display:block;width:100%;margin-top:.3rem;padding:.6rem;border:1px solid #8887;border-radius:.5rem;background:transparent;color:inherit}textarea{resize:vertical}button{padding:.55rem .8rem;border:1px solid #8887;border-radius:.5rem;margin:.25rem}button:disabled{opacity:.45}fieldset{border:0;padding:0;margin:0}.ack{display:flex;gap:.6rem;align-items:flex-start}.ack input{margin-top:.25rem}.attachment img{max-width:100%;max-height:45vh;object-fit:contain}.attachment,.preview{margin-top:1rem;padding:1rem;border:1px solid #8884;border-radius:.7rem}p{margin:.65rem 0;font-size:.9rem}code,pre{overflow-wrap:anywhere;white-space:pre-wrap;font-size:.8rem}.file-label{font-size:.9rem}h3{font-weight:600}.preview textarea{font:12px monospace}.feedback-review :focus-visible{outline:2px solid #3b82f6;outline-offset:2px}
</style>
