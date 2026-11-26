/** Sample only a same-origin, locally playable file. Never probe paid peer media. */
export async function videoThumbnail(url: string): Promise<string | null> {
  if (typeof document === 'undefined') return null
  let source: URL
  try { source = new URL(url, window.location.origin) } catch { return null }
  if (source.origin !== window.location.origin) return null
  const video = document.createElement('video')
  video.preload = 'metadata'
  video.muted = true
  video.playsInline = true
  return await new Promise(resolve => {
    let settled = false
    const timer = setTimeout(() => finish(null), 4000)
    function finish(value: string | null) {
      if (settled) return
      settled = true
      clearTimeout(timer)
      video.pause()
      video.removeAttribute('src')
      video.load()
      resolve(value)
    }
    video.onerror = () => finish(null)
    video.onloadedmetadata = () => {
      if (!video.videoWidth || !video.videoHeight || !Number.isFinite(video.duration)) { finish(null); return }
      video.currentTime = Math.min(2, Math.max(0, video.duration / 10))
    }
    video.onseeked = () => {
      try {
        const canvas = document.createElement('canvas')
        canvas.width = 320
        canvas.height = Math.max(1, Math.round(320 * video.videoHeight / video.videoWidth))
        canvas.getContext('2d')?.drawImage(video, 0, 0, canvas.width, canvas.height)
        finish(canvas.toDataURL('image/jpeg', 0.72))
      } catch { finish(null) }
    }
    video.src = source.href
  })
}
