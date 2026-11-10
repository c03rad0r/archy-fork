<template>
  <section class="shot-editor" aria-label="Review screenshot pixels">
    <header><strong>Crop or hide private details</strong><button type="button" aria-label="Close screenshot editor" @click="$emit('cancel')">×</button></header>
    <p>Drag a rectangle, then crop or cover it. Check names, addresses, balances and other private information before attaching.</p>
    <div class="canvas-wrap">
      <canvas ref="canvas" @pointerdown="start" @pointermove="move" @pointerup="end" @pointercancel="end" />
      <div v-if="selection" class="selection" :style="selectionStyle" />
    </div>
    <div class="actions"><button type="button" :disabled="!selection" @click="crop">Crop to selection</button><button type="button" :disabled="!selection" @click="mask">Cover selection</button><button type="button" @click="save">Use this screenshot</button></div>
    <p v-if="error" role="alert">{{ error }}</p>
  </section>
</template>
<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
const props = defineProps<{ blob: Blob }>()
const emit = defineEmits<{ apply: [blob: Blob]; cancel: [] }>()
const canvas = ref<HTMLCanvasElement | null>(null)
const error = ref('')
const selection = ref<{ x: number; y: number; w: number; h: number } | null>(null)
let anchor: { x: number; y: number } | null = null
const selectionStyle = computed(() => {
  const s = selection.value, c = canvas.value
  return s && c ? { left: `${s.x / c.width * 100}%`, top: `${s.y / c.height * 100}%`, width: `${s.w / c.width * 100}%`, height: `${s.h / c.height * 100}%` } : {}
})
onMounted(async () => {
  try {
    const image = await createImageBitmap(props.blob)
    try {
      const c = canvas.value
      if (!c) return
      const scale = Math.min(1, 1920 / image.width, 1080 / image.height)
      c.width = Math.max(1, Math.floor(image.width * scale)); c.height = Math.max(1, Math.floor(image.height * scale))
      c.getContext('2d')?.drawImage(image, 0, 0, c.width, c.height)
    } finally { image.close() }
  } catch { error.value = 'Could not open this screenshot.' }
})
function point(event: PointerEvent) {
  const c = canvas.value!
  const r = c.getBoundingClientRect()
  return { x: Math.max(0, Math.min(c.width, Math.round((event.clientX - r.left) * c.width / r.width))), y: Math.max(0, Math.min(c.height, Math.round((event.clientY - r.top) * c.height / r.height))) }
}
function start(event: PointerEvent) { anchor = point(event); selection.value = null; canvas.value?.setPointerCapture(event.pointerId) }
function move(event: PointerEvent) {
  if (!anchor) return
  const p = point(event)
  selection.value = { x: Math.min(p.x, anchor.x), y: Math.min(p.y, anchor.y), w: Math.abs(p.x - anchor.x), h: Math.abs(p.y - anchor.y) }
}
function end() { anchor = null; if (selection.value && (!selection.value.w || !selection.value.h)) selection.value = null }
function mask() {
  const c = canvas.value, s = selection.value, ctx = c?.getContext('2d')
  if (!ctx || !s) return
  ctx.fillStyle = '#000000'; ctx.fillRect(s.x, s.y, s.w, s.h); selection.value = null
}
function crop() {
  const c = canvas.value, s = selection.value
  if (!c || !s) return
  const copy = document.createElement('canvas'); copy.width = s.w; copy.height = s.h
  copy.getContext('2d')?.drawImage(c, s.x, s.y, s.w, s.h, 0, 0, s.w, s.h)
  c.width = s.w; c.height = s.h; c.getContext('2d')?.drawImage(copy, 0, 0); selection.value = null
}
function save() {
  error.value = ''
  canvas.value?.toBlob(blob => {
    if (!blob) { error.value = 'Could not encode screenshot.'; return }
    if (blob.size > 1024 * 1024) { error.value = 'Crop the screenshot further to stay under 1 MiB.'; return }
    emit('apply', blob)
  }, 'image/png')
}
</script>
<style scoped>
.shot-editor{padding:1rem;border:1px solid currentColor;border-radius:.8rem}header,.actions{display:flex;align-items:center;justify-content:space-between;gap:.6rem;flex-wrap:wrap}header button{margin-left:auto;font-size:1.5rem;line-height:1}.canvas-wrap{position:relative;width:fit-content;max-width:100%;margin:1rem auto}canvas{display:block;max-width:100%;max-height:55vh;touch-action:none}.selection{position:absolute;pointer-events:none;border:2px dashed #3b82f6;box-sizing:border-box;background:#3b82f622}button{padding:.5rem .8rem;border:1px solid currentColor;border-radius:.5rem}button:disabled{opacity:.45}p{margin:.75rem 0;font-size:.9rem}
</style>
