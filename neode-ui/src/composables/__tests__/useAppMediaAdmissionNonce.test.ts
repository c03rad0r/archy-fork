import { mount } from '@vue/test-utils'
import { defineComponent, ref, shallowRef } from 'vue'
import { expect, it, vi } from 'vitest'
import { useAppMediaBridge } from '../useAppMediaBridge'
import { useAudioPlayer } from '../useAudioPlayer'

vi.mock('@/stores/app', () => ({ useAppStore: () => ({data: {'package-data': {audio: {manifest: {version: '1'}}}}}) }))
vi.mock('@/stores/appLauncher', () => ({ useAppLauncherStore: () => ({mediaSessionGeneration: () => 1, retainMediaSession: () => true}) }))
vi.mock('@/views/discover/curatedApps', () => ({ appHasMediaBridge: () => true, appMediaAdmissionIsRetained: () => true }))

it('rotates each new frame admission, keeps repeated ready stable, and uses the current nonce for controls and cleanup', () => {
  const player = useAudioPlayer()
  const origin = 'https://audio.example'
  const first = {postMessage: vi.fn()}
  const frame = shallowRef({contentWindow: first} as unknown as HTMLIFrameElement)
  let bridge!: ReturnType<typeof useAppMediaBridge>
  const wrapper = mount(defineComponent({setup() {
    bridge = useAppMediaBridge(ref('audio'), ref(origin), frame, ref(false))
    return () => null
  }}))
  const send = (source: unknown, data: unknown) => bridge.handle({source, origin, data} as MessageEvent)
  const ready = {type: 'archipelago:media-ready', version: 1}
  const state = (session: string) => ({type: 'archipelago:media-state', version: 1, session,
    available: true, title: 'Live', artist: '', playing: true, position: 1, duration: 10})
  try {
    bridge.connect()
    let previous = first
    let nonce = first.postMessage.mock.lastCall![0].session
    send(first, state(nonce))
    expect(player.playing.value).toBe(true)
    for (let generation = 0; generation < 2; generation++) {
      const current = {postMessage: vi.fn()}
      frame.value = {contentWindow: current} as unknown as HTMLIFrameElement
      expect(previous.postMessage.mock.lastCall).toEqual([{type: 'archipelago:media-control', version: 1, session: nonce, command: 'pause'}, origin])
      expect(player.currentSrc.value).toBeNull()
      send(previous, ready)
      expect(current.postMessage).not.toHaveBeenCalled()
      send(current, ready)
      const next = current.postMessage.mock.lastCall![0].session
      expect(next).not.toBe(nonce)
      send(current, ready)
      expect(current.postMessage.mock.lastCall![0].session).toBe(next)
      send(current, state(nonce))
      send(previous, state(nonce))
      expect(player.currentSrc.value).toBeNull()
      send(current, state(next))
      expect(player.playing.value).toBe(true)
      player.pause()
      expect(current.postMessage.mock.lastCall![0]).toMatchObject({session: next, command: 'pause'})
      previous = current
      nonce = next
    }
    wrapper.unmount()
    expect(previous.postMessage.mock.lastCall![0]).toMatchObject({session: nonce, command: 'pause'})
    expect(player.currentSrc.value).toBeNull()
    send(previous, state(nonce))
    expect(player.currentSrc.value).toBeNull()
  } finally {
    if (wrapper.exists()) wrapper.unmount()
    player.stop()
  }
})
