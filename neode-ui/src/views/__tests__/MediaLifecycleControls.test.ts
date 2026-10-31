import {mount, flushPromises, type VueWrapper} from '@vue/test-utils'
import {computed,defineComponent,h,nextTick,onMounted,onBeforeUnmount,ref} from 'vue'
import {createPinia, setActivePinia, disposePinia} from 'pinia'
import {createRouter, createMemoryHistory} from 'vue-router'
import {afterEach,beforeEach,describe,expect,it,vi} from 'vitest'
import AppSession from '../AppSession.vue'
import GlobalAudioPlayer from '@/components/GlobalAudioPlayer.vue'
import {useAppStore} from '@/stores/app'
import {useAppMediaBridge} from '@/composables/useAppMediaBridge'
import {useAudioPlayer} from '@/composables/useAudioPlayer'
import {rpcClient} from '@/api/rpc-client'
import {__setSignedCatalogForTests, ensureAppLaunchPolicy, ensureNodeAppAvailable, appHasMediaBridge, clearAppLaunchPolicy, resumeAppLaunchPolicy} from '../discover/curatedApps'

// Substitute only I/O transports. Parent, frame, mediator, audio player/UI,
// resolver, auth/sync/app/launcher stores and unrelated UI are all real.
vi.mock('@/api/rpc-client',()=>({rpcClient:{logout:vi.fn(async()=>{}),call:vi.fn(async()=>{throw Error('unexpected RPC')})}}))
vi.mock('@/api/websocket',()=>({wsClient:{disconnect:vi.fn(),onDisconnect:vi.fn(),onReconnect:vi.fn()},applyDataPatch:vi.fn()}))

const id='fixture-audio'
const origin='https://audio.example'
let wrapper:VueWrapper|undefined, controls:VueWrapper|undefined
let pinia:ReturnType<typeof createPinia>, store:ReturnType<typeof useAppStore>
let fetcher:ReturnType<typeof vi.fn>
const player=useAudioPlayer()
function entry(key=id){return {version:'1',manifest:{app:{id:key,metadata:{launch:{media_controls:'archipelago-v1',requires_host_frame:true}}}}}}
function install(key=id){store.data={'package-data':{[key]:{manifest:{version:'1',title:'Audio fixture'},state:'running',installed:{'interface-addresses':{main:{'lan-address':origin+'/'}}}}}} as any}
async function settle(){await flushPromises();await nextTick()}
async function mounted(key=id){
 install(key)
 const router=createRouter({history:createMemoryHistory(),routes:[{path:'/:pathMatch(.*)*',component:{template:'<div />'}}]})
 await router.push('/dashboard/apps');await router.isReady()
 wrapper=mount(AppSession,{attachTo:document.body,props:{appIdProp:key},global:{plugins:[pinia,router]}})
 controls=mount(GlobalAudioPlayer,{attachTo:document.body,global:{plugins:[pinia,router]}})
 await settle()
}
function frame(){const f=document.querySelector('iframe');expect(f).not.toBeNull();return f!}
function send(source:Window,data:unknown,eventOrigin=origin){window.dispatchEvent(new MessageEvent('message',{source,origin:eventOrigin,data}))}
function state(session:string,title='Song'){return {type:'archipelago:media-state',version:1,session,available:true,title,artist:'Artist',playing:true,position:4,duration:100}}
async function admit(){
 const f=frame(),source=f.contentWindow!,out=vi.spyOn(source,'postMessage')
 send(source,{type:'archipelago:media-ready',version:1});await settle()
 const hello=out.mock.calls.map(c=>c[0]).filter(m=>m.type==='archipelago:media-connect').slice(-1)[0]!
 expect(hello).toMatchObject({version:1,session:expect.any(String)})
 send(source,state(hello.session));await settle()
 expect(player.currentName.value).toBe('Song · Artist');expect(player.playing.value).toBe(true)
 return {f,source,out,session:hello.session as string}
}
function expectCleared(){expect(player.currentSrc.value).toBeNull();expect(player.playing.value).toBe(false);expect(document.querySelector('.audio-player-bar')).toBeNull()}
beforeEach(()=>{
 clearAppLaunchPolicy();resumeAppLaunchPolicy()
 vi.useFakeTimers({toFake:['setTimeout','clearTimeout','setInterval','clearInterval','Date']});vi.setSystemTime(new Date('2026-10-25T12:00:00Z'))
 localStorage.clear();localStorage.setItem('neode-auth','true');pinia=createPinia();setActivePinia(pinia);store=useAppStore()
 __setSignedCatalogForTests(null)
 fetcher=vi.fn(async(url:string)=>{if(url==='/api/app-catalog')return {ok:true,json:async()=>({apps:{[id]:entry()}})};throw Error('unexpected fetch '+url)})
 vi.stubGlobal('fetch',fetcher);vi.stubGlobal('requestAnimationFrame',vi.fn(()=>1));vi.stubGlobal('WebSocket',class{constructor(){throw Error('Network forbidden')}})
})
afterEach(()=>{wrapper?.unmount();controls?.unmount();wrapper=undefined;controls=undefined;player.stop();disposePinia(pinia);vi.clearAllTimers();vi.useRealTimers();vi.unstubAllGlobals();vi.restoreAllMocks();document.body.innerHTML='';__setSignedCatalogForTests(null)})

describe('mounted media mediator policy lifecycle, not PiP',()=>{
 it('real mounted global controls dispatch media commands through the real mediator',async()=>{
  install();expect(await ensureAppLaunchPolicy()).toBe(true)
  // A minimal visible=false host exercises the established background-audio
  // control surface independently of AppSession's suspension/revocation gate.
  wrapper=mount(defineComponent({setup(){
   const f=ref<HTMLIFrameElement|null>(null)
   const bridge=useAppMediaBridge(ref(id),ref(origin+'/'),computed(()=>f.value),ref(false))
   const receive=(e:MessageEvent)=>bridge.handle(e)
   onMounted(()=>window.addEventListener('message',receive));onBeforeUnmount(()=>window.removeEventListener('message',receive))
   return()=>h('iframe',{ref:f,src:origin+'/'})
  }}),{attachTo:document.body,global:{plugins:[pinia]}})
  controls=mount(GlobalAudioPlayer,{attachTo:document.body,global:{plugins:[pinia]}})
  await settle();const a=await admit();a.out.mockClear()
  const click=async(label:string)=>{const button=document.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);expect(button).not.toBeNull();button!.click();await settle()}
  await click('Pause audio');send(a.source,{...state(a.session),playing:false});await settle();await click('Play audio')
  await click('Next track');await click('Previous track');await click('Shuffle')
  expect(a.out.mock.calls.map(c=>c[0].command)).toEqual(['pause','play','next','previous','shuffle'])
  for(const [message,target] of a.out.mock.calls){expect(message).toMatchObject({type:'archipelago:media-control',version:1,session:a.session});expect(target).toBe(origin)}
  await click('Stop audio');expectCleared()
 })
 it('late policy fetch after logout cannot restore media authority or admit a stale installed snapshot',async()=>{
  let finish!:(value:unknown)=>void
  fetcher.mockImplementationOnce(()=>new Promise(resolve=>{finish=resolve}))
  await mounted();const old=frame().contentWindow!
  await store.logout();await settle();expectCleared();expect(document.querySelector('iframe')).toBeNull()
  finish({ok:true,json:async()=>({apps:{[id]:entry()}})});await settle()
  expect.soft(appHasMediaBridge(id,'1')).toBe(false)
  install();await settle()
  const f=document.querySelector('iframe')
  if(f){
   const out=vi.spyOn(f.contentWindow!,'postMessage');send(f.contentWindow!,{type:'archipelago:media-ready',version:1});await settle()
   expect.soft(out.mock.calls.filter(c=>c[0].type==='archipelago:media-connect')).toEqual([])
  }
  send(old,state('obsolete','Late prelogout frame'));await settle();expectCleared()
 })
 it('suspension revokes admitted media and rejects late state and ready messages',async()=>{
  await mounted();const a=await admit();a.out.mockClear()
  await wrapper!.setProps({suspended:true});await settle()
  expect.soft(a.out).toHaveBeenCalledWith(expect.objectContaining({type:'archipelago:media-control',command:'pause',session:a.session}),origin)
  expect.soft(player.currentSrc.value).toBeNull()
  a.out.mockClear();send(a.source,state(a.session,'Late suspended'));send(a.source,{type:'archipelago:media-ready',version:1});await settle()
  expect.soft(a.out.mock.calls.filter(c=>c[0].type==='archipelago:media-connect')).toEqual([])
  expectCleared()
 })
 it('completed real logout clears audio and ignores detached frame callbacks',async()=>{
  await mounted();const a=await admit();a.out.mockClear()
  await store.logout();await settle()
  expect(document.querySelector('iframe')).toBeNull()
  expect(a.out).toHaveBeenCalledWith(expect.objectContaining({command:'pause',session:a.session}),origin)
  expectCleared();a.out.mockClear()
  send(a.source,state(a.session,'Late logout'));send(a.source,{type:'archipelago:media-ready',version:1});a.f.dispatchEvent(new Event('load'));await settle()
  expectCleared();expect(a.out).not.toHaveBeenCalled()
 })
 it('logout fences late media callbacks before the logout transport completes',async()=>{
  await mounted();const a=await admit()
  let finish!:()=>void
  vi.mocked(rpcClient.logout).mockImplementationOnce(()=>new Promise<void>(resolve=>{finish=resolve}))
  const pending=store.logout()
  try {
   await settle();expectCleared()
   // A queued pause acknowledgement must not unsuppress a revoked controller,
   // allowing the following queued playing state to reacquire global controls.
   send(a.source,{...state(a.session),playing:false});send(a.source,state(a.session,'Late while logout pending'));await settle()
   expectCleared()
  } finally {finish();await pending;await settle()}
 })
 it('warm public denial revokes existing media through the real policy fetch contract',async()=>{
  await mounted();const a=await admit();a.out.mockClear();fetcher.mockResolvedValue({ok:false})
  const ok=await ensureAppLaunchPolicy();await settle()
  expect.soft(ok).toBe(false);expect.soft(appHasMediaBridge(id,'1')).toBe(false)
  expect.soft(a.out).toHaveBeenCalledWith(expect.objectContaining({command:'pause',session:a.session}),origin)
  expect.soft(player.currentSrc.value).toBeNull()
  a.out.mockClear();send(a.source,state(a.session,'Late denied'));send(a.source,{type:'archipelago:media-ready',version:1});await settle()
  expect.soft(a.out.mock.calls.filter(c=>c[0].type==='archipelago:media-connect')).toEqual([])
  expectCleared()
 })
 it('cold policy denial cannot attach global audio controls',async()=>{
  fetcher.mockResolvedValue({ok:false});await mounted();const source=frame().contentWindow!,out=vi.spyOn(source,'postMessage')
  send(source,{type:'archipelago:media-ready',version:1});send(source,state('forged'));await settle()
  expect(out).not.toHaveBeenCalled();expectCleared()
 })
 it('admitted audio rejects wrong-origin wrong-window and wrong-nonce late updates',async()=>{
  await mounted();const a=await admit()
  send(a.source,state(a.session,'Wrong origin'),'https://foreign.example')
  send(window,state(a.session,'Wrong Window'));send(a.source,state('wrong-session','Wrong nonce'));await settle()
  expect(player.currentName.value).toBe('Song · Artist');expect(player.currentTime.value).toBe(4)
 })
 it('passive node expiry retains same-admission audio but cannot authorize replacement acquisition',async()=>{
  // MEDIA-COPY-COORDINATOR-DISPOSITION.md:5 supersedes only passive-expiry
  // revocation. Keep the fetched deadline fixed: a refetch is not renewal.
  const node='node-demo-audio',expiresAt=new Date(Date.now()+1000).toISOString()
  fetcher.mockImplementation(async(url:string)=>({ok:true,json:async()=>url==='/api/node-app-catalog'?{scope:'single-node-demo',expires_at:expiresAt,apps:{[node]:entry(node)}}:{apps:{}}}))
  expect(await ensureNodeAppAvailable(node)).toBe(true);await mounted(node);const a=await admit();a.out.mockClear()
  await vi.advanceTimersByTimeAsync(1001);await settle()
  expect(appHasMediaBridge(node,'1')).toBe(false)
  expect(a.out.mock.calls.filter(c=>c[0].command==='pause')).toEqual([])
  expect(player.currentSrc.value).not.toBeNull();expect(player.playing.value).toBe(true)
  send(a.source,state(a.session,'Retained expired'));send(a.source,{type:'archipelago:media-ready',version:1});await settle()
  expect(player.currentName.value).toBe('Retained expired · Artist')
  const connects=a.out.mock.calls.filter(c=>c[0].type==='archipelago:media-connect')
  expect(connects).toHaveLength(1);expect(connects[0]![0].session).toBe(a.session)
  expect(appHasMediaBridge(node,'1')).toBe(false)
  // Replacement invalidates the old admission; passive expiry grants no
  // transfer or new admission, even when the same expired snapshot is fetched.
  a.out.mockClear();wrapper!.findComponent({name:'AppSessionHeader'}).vm.$emit('refresh');await settle()
  expect(frame()).not.toBe(a.f)
  expect(a.out).toHaveBeenCalledWith(expect.objectContaining({command:'pause',session:a.session}),origin);expectCleared()
  const source=frame().contentWindow!,out=vi.spyOn(source,'postMessage')
  send(source,{type:'archipelago:media-ready',version:1});send(source,state(a.session,'Expired transfer'));await settle()
  expect(out.mock.calls.filter(c=>c[0].type==='archipelago:media-connect')).toEqual([])
  expect(appHasMediaBridge(node,'1')).toBe(false);expectCleared()
 })
 it('refresh releases the old frame and rejects its late ready state and load callbacks',async()=>{
  await mounted();const a=await admit();a.out.mockClear()
  wrapper!.findComponent({name:'AppSessionHeader'}).vm.$emit('refresh');await settle()
  expect(frame()).not.toBe(a.f);expect(a.f.isConnected).toBe(false)
  expect(a.out).toHaveBeenCalledWith(expect.objectContaining({command:'pause',session:a.session}),origin);expectCleared()
  const current=vi.spyOn(frame().contentWindow!,'postMessage');a.out.mockClear()
  send(a.source,{type:'archipelago:media-ready',version:1});send(a.source,state(a.session,'Obsolete'));a.f.dispatchEvent(new Event('load'));await settle()
  expectCleared();expect(current).not.toHaveBeenCalled();expect(a.out).not.toHaveBeenCalled()
  await admit()
 })
 it('replacement frame gets a new media nonce and cannot replay the previous frame state',async()=>{
  await mounted();const a=await admit()
  wrapper!.findComponent({name:'AppSessionHeader'}).vm.$emit('refresh');await settle()
  const f=frame(),source=f.contentWindow!,out=vi.spyOn(source,'postMessage')
  send(source,{type:'archipelago:media-ready',version:1});await settle()
  const hello=out.mock.calls.map(c=>c[0]).find(m=>m.type==='archipelago:media-connect')
  expect(hello).toBeTruthy();expect.soft(hello.session).not.toBe(a.session)
  send(source,state(a.session,'Replayed old nonce'));await settle();expectCleared()
 })
 it('installed version replacement releases real audio and rejects the old version state',async()=>{
  await mounted();const a=await admit();a.out.mockClear()
  store.data!['package-data'][id]!.manifest.version='2';await settle()
  expect(a.out).toHaveBeenCalledWith(expect.objectContaining({command:'pause',session:a.session}),origin);expectCleared()
  a.out.mockClear();send(a.source,state(a.session,'Old version'));send(a.source,{type:'archipelago:media-ready',version:1});await settle()
  expectCleared();expect(a.out).not.toHaveBeenCalled()
 })
 it('teardown removes media controls and ignores queued child callbacks',async()=>{
  await mounted();const a=await admit();a.out.mockClear()
  wrapper!.unmount();wrapper=undefined;await settle()
  expect(a.out).toHaveBeenCalledWith(expect.objectContaining({command:'pause',session:a.session}),origin);expectCleared()
  a.out.mockClear();send(a.source,state(a.session,'After unmount'));send(a.source,{type:'archipelago:media-ready',version:1});await settle()
  expectCleared();expect(a.out).not.toHaveBeenCalled()
 })
})
