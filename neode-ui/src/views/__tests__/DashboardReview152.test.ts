import {mount, flushPromises, type VueWrapper} from '@vue/test-utils'
import {nextTick,type App} from 'vue'
import {createPinia, setActivePinia, disposePinia} from 'pinia'
import {createRouter, createMemoryHistory} from 'vue-router'
import {afterEach,beforeEach,describe,expect,it,vi} from 'vitest'
import AppSession from '../AppSession.vue'
import Dashboard from '../Dashboard.vue'
import i18n from '@/i18n'
import {displayVersion} from '@/utils/version'
import {useAppLauncherStore} from '@/stores/appLauncher'
import GlobalAudioPlayer from '@/components/GlobalAudioPlayer.vue'
import {useAppStore} from '@/stores/app'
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
async function settle(){await flushPromises();await nextTick();await vi.advanceTimersByTimeAsync(1);await flushPromises();await nextTick()}
async function mounted(key=id){
 install(key)
 const router=createRouter({history:createMemoryHistory(),routes:[{path:'/:pathMatch(.*)*',component:{template:'<div />'}}]})
 await router.push('/dashboard/apps');await router.isReady()
 await ensureAppLaunchPolicy()
 useAppLauncherStore().openSession(key)
 wrapper=mount(Dashboard,{attachTo:document.body,global:{stubs:{transition:false,'transition-group':false},plugins:[pinia,router,i18n,{install(app:App){app.config.globalProperties.$ver=displayVersion}}]}})
 controls=mount(GlobalAudioPlayer,{attachTo:document.body,global:{stubs:{transition:false,'transition-group':false},plugins:[pinia,router,i18n,{install(app:App){app.config.globalProperties.$ver=displayVersion}}]}})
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
 vi.stubGlobal('fetch',fetcher);vi.stubGlobal('requestAnimationFrame',vi.fn((callback:FrameRequestCallback)=>setTimeout(()=>callback(Date.now()),0)));vi.stubGlobal('WebSocket',class{constructor(){throw Error('Network forbidden')}})
})
afterEach(()=>{wrapper?.unmount();controls?.unmount();wrapper=undefined;controls=undefined;player.stop();disposePinia(pinia);vi.clearAllTimers();vi.useRealTimers();vi.unstubAllGlobals();vi.restoreAllMocks();document.body.innerHTML='';__setSignedCatalogForTests(null)})


describe('actual Dashboard retained-panel visibility',()=>{
 it('closePanel hides and re-shows the same admission without pause or a refreshed nonce',async()=>{
  await mounted();const a=await admit(),session=(wrapper!.findComponent(AppSession).vm as any).$.uid
  const launcher=useAppLauncherStore();expect(launcher.mediaAppId).toBe(id)
  const identity=player.currentSrc.value
  a.out.mockClear()
  wrapper!.findComponent({name:'AppSessionHeader'}).vm.$emit('close');await settle()
  expect(launcher.panelAppId).toBeNull();expect(launcher.mediaAppId).toBe(id)
  expect.soft(wrapper!.find('.app-panel-container').isVisible()).toBe(false)
  expect.soft(getComputedStyle(a.f.closest('[class^="app-session-backdrop"]')!).display).toBe('none')
  expect.soft(player.playing.value).toBe(true)
  expect.soft(a.out.mock.calls.filter(c=>c[0].command==='pause')).toEqual([])
  expect(frame()).toBe(a.f);expect((wrapper!.findComponent(AppSession).vm as any).$.uid).toBe(session);expect(player.currentSrc.value).toBe(identity)
  send(a.source,state(a.session,'Hidden retained'));send(a.source,{type:'archipelago:media-ready',version:1});await settle()
  expect(player.currentName.value).toBe('Hidden retained · Artist')
  expect(a.out.mock.calls.filter(c=>c[0].type==='archipelago:media-connect').map(c=>c[0].session)).toEqual([a.session])
  a.out.mockClear()
  const pause=document.querySelector<HTMLButtonElement>('button[aria-label="Pause audio"]');expect(pause).not.toBeNull();pause!.click();await settle()
  expect(a.out).toHaveBeenCalledWith(expect.objectContaining({command:'pause',session:a.session}),origin)
  send(a.source,{...state(a.session),playing:false});await settle()
  const play=document.querySelector<HTMLButtonElement>('button[aria-label="Play audio"]');expect(play).not.toBeNull();play!.click();await settle()
  expect(a.out).toHaveBeenCalledWith(expect.objectContaining({command:'play',session:a.session}),origin)
  send(a.source,state(a.session));await settle()
  a.out.mockClear();launcher.openSession(id);await settle()
  expect(wrapper!.find('.app-panel-container').isVisible()).toBe(true)
  expect(frame()).toBe(a.f);expect((wrapper!.findComponent(AppSession).vm as any).$.uid).toBe(session);expect(player.currentSrc.value).toBe(identity)
  expect(player.playing.value).toBe(true);expect(a.out).not.toHaveBeenCalled()
  expect(getComputedStyle(a.f.closest('[class^="app-session-backdrop"]')!).display).not.toBe('none')
  send(a.source,state(a.session,'Reshown'));await settle();expect(player.currentName.value).toBe('Reshown · Artist')
 })
 it('hidden explicit suspension revokes and rejects queued callbacks',async()=>{
  await mounted();const a=await admit();useAppLauncherStore().closePanel();await settle()
  expect(player.playing.value).toBe(true);a.out.mockClear()
  // Dashboard has no suspension producer. Supply the genuine independent input
  // on its actual mounted child; do not map background visibility to suspension.
  const child=wrapper!.findComponent(AppSession)
  ;(child.vm as any).$.props.suspended=true
  await settle()
  expect(a.out).toHaveBeenCalledWith(expect.objectContaining({command:'pause',session:a.session}),origin);expectCleared()
  a.out.mockClear();send(a.source,{...state(a.session),playing:false});send(a.source,state(a.session,'Suspended'));send(a.source,{type:'archipelago:media-ready',version:1});a.f.dispatchEvent(new Event('load'));await settle()
  expectCleared();expect(a.out).not.toHaveBeenCalled()
 })
 it.each(['removal','denial'])('hidden affirmative %s revokes without renewed admission',async(kind)=>{
  await mounted();const a=await admit();useAppLauncherStore().closePanel();await settle()
  expect(player.playing.value).toBe(true);a.out.mockClear()
  fetcher.mockResolvedValue(kind==='removal'?{ok:true,json:async()=>({apps:{}})}:{ok:false})
  await ensureAppLaunchPolicy();await settle()
  expect(a.out).toHaveBeenCalledWith(expect.objectContaining({command:'pause',session:a.session}),origin);expectCleared()
  a.out.mockClear();send(a.source,{...state(a.session),playing:false});send(a.source,state(a.session,'Denied'));send(a.source,{type:'archipelago:media-ready',version:1});await settle()
  expectCleared();expect(a.out).not.toHaveBeenCalled()
 })
 it('passive expiry across hide and re-show retains identity but refuses expired replacement',async()=>{
  const node='node-demo-audio',expiresAt=new Date(Date.now()+1000).toISOString()
  fetcher.mockImplementation(async(url:string)=>({ok:true,json:async()=>url==='/api/node-app-catalog'?{scope:'single-node-demo',expires_at:expiresAt,apps:{[node]:entry(node)}}:{apps:{}}}))
  expect(await ensureNodeAppAvailable(node)).toBe(true);await mounted(node)
  const a=await admit(),identity=player.currentSrc.value;const launcher=useAppLauncherStore()
  launcher.closePanel();await settle();a.out.mockClear()
  await vi.advanceTimersByTimeAsync(1001);await settle();expect(appHasMediaBridge(node,'1')).toBe(false)
  expect(player.currentSrc.value).toBe(identity);expect(player.playing.value).toBe(true);expect(a.out).not.toHaveBeenCalled()
  launcher.openSession(node);await settle();expect(frame()).toBe(a.f);expect(a.out).not.toHaveBeenCalled()
  send(a.source,{type:'archipelago:media-ready',version:1});await settle()
  expect(a.out.mock.calls.filter(c=>c[0].type==='archipelago:media-connect').map(c=>c[0].session)).toEqual([a.session])
  expect(player.currentSrc.value).toBe(identity)
  launcher.closePanel();await settle();a.out.mockClear()
  wrapper!.findComponent({name:'AppSessionHeader'}).vm.$emit('refresh');await settle()
  expect(frame()).not.toBe(a.f);expectCleared();expect(a.out).toHaveBeenCalledWith(expect.objectContaining({command:'pause',session:a.session}),origin)
  const source=frame().contentWindow!,out=vi.spyOn(source,'postMessage')
  send(source,{type:'archipelago:media-ready',version:1});send(source,state(a.session,'Expired transfer'));await settle()
  expect(out).not.toHaveBeenCalled();expectCleared()
 })
 it('hidden logout fences callbacks before transport completion',async()=>{
  await mounted();const a=await admit();useAppLauncherStore().closePanel();await settle();a.out.mockClear()
  let finish!:()=>void;vi.mocked(rpcClient.logout).mockImplementationOnce(()=>new Promise<void>(resolve=>{finish=resolve}))
  const pending=store.logout()
  try {
   await settle();expectCleared();expect(a.out).toHaveBeenCalledWith(expect.objectContaining({command:'pause',session:a.session}),origin)
   a.out.mockClear();send(a.source,{...state(a.session),playing:false});send(a.source,state(a.session,'Logout'));send(a.source,{type:'archipelago:media-ready',version:1});await settle()
   expectCleared();expect(a.out).not.toHaveBeenCalled()
  } finally {finish();await pending;await settle()}
  expect(document.querySelector('iframe')).toBeNull();expectCleared()
 })
 it.each(['teardown','ownership-loss'])('hidden %s releases the admission',async(kind)=>{
  await mounted();const a=await admit();const launcher=useAppLauncherStore();launcher.closePanel();await settle();a.out.mockClear()
  if(kind==='teardown'){wrapper!.unmount();wrapper=undefined}else launcher.mediaAppId=null
  await settle();expectCleared();expect(a.out).toHaveBeenCalledWith(expect.objectContaining({command:'pause',session:a.session}),origin)
  a.out.mockClear();send(a.source,state(a.session,'Detached'));send(a.source,{type:'archipelago:media-ready',version:1});a.f.dispatchEvent(new Event('load'));await settle()
  expectCleared();expect(a.out).not.toHaveBeenCalled()
 })
})

// Review-only collateral-coupling probes: no signing/financial I/O is executed.
describe('review152 hidden non-audio authority',()=>{
 it('closing the real header prevents new invisible signer prompts',async()=>{
  await mounted();const a=await admit()
  wrapper!.findComponent({name:'AppSessionHeader'}).vm.$emit('close');await settle()
  expect(useAppLauncherStore().panelAppId).toBeNull()
  expect(getComputedStyle(a.f.closest('[class^="app-session-backdrop"]')!).display).toBe('none')
  send(a.source,{type:'nostr-request',id:'review-hidden',method:'getPublicKey',params:{}});await settle()
  const child=wrapper!.findComponent(AppSession)
  expect((child.vm as any).$.setupState.nostrBridge.showConsent.value).toBe(false)
 })
 it('direct Dashboard store hiding cancels an already pending signer prompt',async()=>{
  await mounted();const a=await admit()
  send(a.source,{type:'nostr-request',id:'review-pending',method:'getPublicKey',params:{}});await settle()
  const child=wrapper!.findComponent(AppSession)
  expect((child.vm as any).$.setupState.nostrBridge.showConsent.value).toBe(true)
  useAppLauncherStore().closePanel();await settle()
  expect((child.vm as any).$.setupState.nostrBridge.showConsent.value).toBe(false)
  expect(a.out.mock.calls.some(c=>c[0].type==='nostr-response' && c[0].id==='review-pending' && c[0].error)).toBe(true)
 })
})
