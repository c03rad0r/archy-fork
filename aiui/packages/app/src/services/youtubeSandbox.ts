/** The remote player SDK executes only in an opaque media frame. Native UI
 * receives bounded playback state and exposes only play/pause/seek commands. */
export interface YouTubePlayer {
  playVideo(): void
  pauseVideo(): void
  seekTo(seconds: number, allowSeekAhead?: boolean): void
  getCurrentTime(): number
  getDuration(): number
  destroy(): void
}
export function createYouTubeSandbox(container: HTMLElement, videoId: string, events: { ready(): void; state(state: number): void }): YouTubePlayer {
  if (!/^[a-zA-Z0-9_-]{11}$/.test(videoId)) throw new Error('Invalid video ID')
  const frame = document.createElement('iframe')
  frame.title = 'Video player'
  frame.setAttribute('sandbox', 'allow-scripts allow-presentation')
  frame.allow = 'autoplay; encrypted-media; picture-in-picture; fullscreen'
  frame.allowFullscreen = true
  frame.referrerPolicy = 'origin'
  frame.style.cssText = 'border:0;width:100%;height:100%'
  let currentTime = 0
  let duration = 0
  let ready = false
  let destroyed = false
  const queued: { command: string; seconds?: number }[] = []
  const send = (command: string, seconds?: number) => {
    if (destroyed) return
    const message = { command, seconds }
    if (!ready) { if (queued.length < 8) queued.push(message); return }
    frame.contentWindow?.postMessage({ type: 'aiui:video-command', ...message }, '*')
  }
  const receive = (event: MessageEvent) => {
    if (event.source !== frame.contentWindow || event.origin !== 'null') return
    const data = event.data
    if (data?.type !== 'aiui:video-state') return
    if (data.ready === true && !ready) {
      ready = true
      for (const message of queued.splice(0)) send(message.command, message.seconds)
      events.ready()
    }
    if (typeof data.state === 'number' && [-1, 0, 1, 2, 3, 5].includes(data.state)) events.state(data.state)
    if (typeof data.time === 'number' && Number.isFinite(data.time) && data.time >= 0) currentTime = Math.min(data.time, 31_536_000)
    if (typeof data.duration === 'number' && Number.isFinite(data.duration) && data.duration >= 0) duration = Math.min(data.duration, 31_536_000)
  }
  window.addEventListener('message', receive)
  const parentOrigin = JSON.stringify(window.location.origin).replaceAll('<', '\\u003c')
  frame.srcdoc = `<!doctype html><html><head><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline' https://www.youtube.com https://s.ytimg.com; frame-src https://www.youtube.com https://www.youtube-nocookie.com; style-src 'unsafe-inline'; img-src https: data:; connect-src https://www.youtube.com https://www.youtube-nocookie.com; form-action 'none'; base-uri 'none'"><style>html,body,#player{width:100%;height:100%;margin:0;background:#000;overflow:hidden}</style></head><body><div id="player"></div><script>
const targetOrigin=${parentOrigin};let player=null;
const report=data=>parent.postMessage({type:'aiui:video-state',...data},targetOrigin);
window.onYouTubeIframeAPIReady=()=>{player=new YT.Player('player',{videoId:${JSON.stringify(videoId)},width:'100%',height:'100%',playerVars:{autoplay:1,controls:0,rel:0,iv_load_policy:3,fs:0,playsinline:1},events:{onReady:()=>report({ready:true}),onStateChange:event=>report({state:event.data})}});};
window.addEventListener('message',event=>{if(event.source!==parent||event.origin!==targetOrigin||event.data?.type!=='aiui:video-command'||!player)return;const {command,seconds}=event.data;if(command==='play')player.playVideo();else if(command==='pause')player.pauseVideo();else if(command==='seek'&&typeof seconds==='number'&&Number.isFinite(seconds)&&seconds>=0)player.seekTo(Math.min(seconds,31536000),true);});
setInterval(()=>{if(player?.getCurrentTime&&player?.getDuration)report({time:player.getCurrentTime(),duration:player.getDuration()});},250);
<\/script><script src="https://www.youtube.com/iframe_api"><\/script></body></html>`
  container.replaceChildren(frame)
  return {
    playVideo: () => send('play'), pauseVideo: () => send('pause'),
    seekTo: seconds => { if (Number.isFinite(seconds)) send('seek', Math.max(0, seconds)) },
    getCurrentTime: () => currentTime, getDuration: () => duration,
    destroy: () => { destroyed = true; queued.length = 0; window.removeEventListener('message', receive); frame.remove() },
  }
}
