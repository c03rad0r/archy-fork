import {mount, flushPromises, type VueWrapper} from '@vue/test-utils'
import {nextTick} from 'vue'
import {createPinia, setActivePinia, disposePinia} from 'pinia'
import {createRouter, createMemoryHistory} from 'vue-router'
import {afterEach,beforeEach,describe,expect,it,vi} from 'vitest'
import AppSession from '../AppSession.vue'
import {clearAppLaunchPolicy,resumeAppLaunchPolicy} from '../discover/curatedApps'
import {useAuthStore} from '@/stores/auth'
import GlobalAudioPlayer from '@/components/GlobalAudioPlayer.vue'
import {useAppStore} from '@/stores/app'
import {useAudioPlayer} from '@/composables/useAudioPlayer'
import {rpcClient} from '@/api/rpc-client'
import {__setSignedCatalogForTests, ensureAppLaunchPolicy} from '../discover/curatedApps'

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

describe('terminal media logout admission',()=>{
 it('fences synchronous callbacks then admits a fresh post-login frame',async()=>{
  await mounted();const a=await admit();a.out.mockClear()
  let finish!:()=>void
  vi.mocked(rpcClient.logout).mockImplementationOnce(()=>new Promise<void>(resolve=>{finish=resolve}))
  const pending=store.logout()
  try {
   expect(useAuthStore().sessionClosed).toBe(true)
   expect(player.currentSrc.value).toBeNull()
   expect(a.out).toHaveBeenCalledWith(expect.objectContaining({command:'pause',session:a.session}),origin)
   send(a.source,{...state(a.session),playing:false});send(a.source,state(a.session,'Sync stale'))
   send(a.source,{type:'archipelago:media-ready',version:1});a.f.dispatchEvent(new Event('load'))
   expect(player.currentSrc.value).toBeNull();await settle();expectCleared()
  } finally {finish();await pending;await settle()}
  vi.mocked(rpcClient.call).mockResolvedValueOnce({})
  expect(await store.checkSession({allowCookieWithoutLocalMarker:true,bootstrapDashboard:false})).toBe(true)
  install();expect(await ensureAppLaunchPolicy()).toBe(true);await settle()
  expect(frame()).not.toBe(a.f);await admit()
 })
 it('keeps failed logout terminal until fresh authentication',async()=>{
  await mounted();const a=await admit();vi.mocked(rpcClient.logout).mockRejectedValueOnce(Error('fixture denied'))
  await store.logout();await settle();expect(useAuthStore().sessionClosed).toBe(true)
  install();await settle();send(a.source,state(a.session,'Stale after failure'));expectCleared()
  expect(await ensureAppLaunchPolicy()).toBe(false)
 })
})
