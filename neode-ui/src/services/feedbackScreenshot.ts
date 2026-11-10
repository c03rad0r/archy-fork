/** Explicit action only: capture stays in this browser until separately reviewed.
 * Re-encoding strips metadata, but cannot redact text or private information in
 * pixels. A preview and a removable attachment are mandatory before any upload.
 */
export interface FeedbackScreenshot {
  blob: Blob
  previewUrl: string
  width: number
  height: number
  remove: () => void
}

export async function captureFeedbackScreenshot(): Promise<FeedbackScreenshot> {
  if (!navigator.mediaDevices?.getDisplayMedia) {
    throw new Error('Screen capture is unavailable in this browser. You can attach a screenshot instead.')
  }
  const stream = await navigator.mediaDevices.getDisplayMedia({ video: true, audio: false })
  const video = document.createElement('video')
  video.muted = true
  video.srcObject = stream
  let timeout: ReturnType<typeof setTimeout> | undefined
  try {
    await Promise.race([
      video.play(),
      new Promise<never>((_, reject) => { timeout = setTimeout(() => reject(new Error('Screen capture did not become ready')), 10000) }),
    ])
    if (!video.videoWidth || !video.videoHeight) throw new Error('Screen capture has no image')
    const scale = Math.min(1, 1920 / video.videoWidth, 1080 / video.videoHeight)
    const canvas = document.createElement('canvas')
    canvas.width = Math.max(1, Math.floor(video.videoWidth * scale))
    canvas.height = Math.max(1, Math.floor(video.videoHeight * scale))
    const context = canvas.getContext('2d')
    if (!context) throw new Error('Screen capture is unavailable')
    context.drawImage(video, 0, 0, canvas.width, canvas.height)
    const blob = await new Promise<Blob>((resolve, reject) => {
      canvas.toBlob(value => value ? resolve(value) : reject(new Error('Could not encode screenshot')), 'image/png')
    })
    if (blob.size > 2 * 1024 * 1024) throw new Error('Screenshot exceeds 2 MiB. Capture a smaller window.')
    const previewUrl = URL.createObjectURL(blob)
    let removed = false
    return { blob, previewUrl, width: canvas.width, height: canvas.height, remove: () => {
      if (!removed) { URL.revokeObjectURL(previewUrl); removed = true }
    } }
  } finally {
    if (timeout !== undefined) clearTimeout(timeout)
    stream.getTracks().forEach(track => track.stop())
    video.pause()
    video.srcObject = null
  }
}
