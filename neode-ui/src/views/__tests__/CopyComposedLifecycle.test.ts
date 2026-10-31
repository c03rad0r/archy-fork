import {mount, flushPromises, type VueWrapper} from '@vue/test-utils'
import {nextTick} from 'vue'
import {createPinia, setActivePinia, disposePinia} from 'pinia'
import {createRouter, createMemoryHistory} from 'vue-router'
import {afterEach,beforeEach,describe,expect,it,vi} from 'vitest'
import AppSession from '../AppSession.vue'
import {clearAppLaunchPolicy,resumeAppLaunchPolicy} from '../discover/curatedApps'
import {useSyncStore} from '@/stores/sync'
import {useAuthStore} from '@/stores/auth'
import GlobalAudioPlayer from '@/components/GlobalAudioPlayer.vue'
import {useAppStore} from '@/stores/app'
import {useAudioPlayer} from '@/composables/useAudioPlayer'
import {rpcClient} from '@/api/rpc-client'
import {__setSignedCatalogForTests, ensureAppLaunchPolicy} from '../discover/curatedApps'

// Substitute only I/O transports. Parent, frame, mediator, audio player/UI,
// resolver, auth/sync/app/launcher stores and unrelated UI are all real.
vi.mock('@/api/rpc-client',()=>({rpcClient:{login:vi.fn(async()=>({})),logout:vi.fn(async()=>{}),call:vi.fn(async()=>{throw Error('unexpected RPC')})}}))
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

describe('composed lifecycle TOTP nonce consumers',()=>{
 for (const reopen of ['password','totp','session']) it('fences old work across replacement/logout and fresh '+reopen,async()=>{
  const auth=useAuthStore()
  await mounted();const a=await admit()
  wrapper!.findComponent({name:'AppSessionHeader'}).vm.$emit('refresh');await settle()
  expect(frame()).not.toBe(a.f)
  expect(a.out).toHaveBeenCalledWith(expect.objectContaining({command:'pause',session:a.session}),origin)
  const b=await admit();expect(b.session).not.toBe(a.session)
  send(a.source,state(b.session,'Old Window with fresh nonce'))
  send(b.source,state(a.session,'Current Window with old nonce'));await settle()
  expect(player.currentName.value).toBe('Song · Artist')
  vi.mocked(rpcClient.login).mockResolvedValueOnce({requires_totp:true});await auth.login('old-challenge')
  let finishOld!:()=>void
  const old=auth.completeLoginAfterTotp(()=>new Promise<void>(resolve=>{finishOld=resolve})).then(()=>null,e=>e)
  let finishLogout!:()=>void
  vi.mocked(rpcClient.logout).mockImplementationOnce(()=>new Promise<void>(resolve=>{finishLogout=resolve}))
  const ending=store.logout()
  expect(auth.sessionClosed).toBe(true);expect(player.currentSrc.value).toBeNull()
  expect(b.out).toHaveBeenCalledWith(expect.objectContaining({command:'pause',session:b.session}),origin)
  send(b.source,{...state(b.session),playing:false});send(b.source,state(b.session,'Pending logout'))
  send(b.source,{type:'archipelago:media-ready',version:1});b.f.dispatchEvent(new Event('load'))
  await settle();expectCleared();expect(await ensureAppLaunchPolicy()).toBe(false)
  finishLogout();await ending;await settle()
  vi.mocked(rpcClient.login).mockResolvedValueOnce({requires_totp:true});await auth.login('fresh-challenge')
  finishOld();expect(await old).toBeInstanceOf(Error)
  expect(auth.sessionClosed).toBe(true);expect(auth.isAuthenticated).toBe(false)
  expect(await ensureAppLaunchPolicy()).toBe(false);expectCleared()
  // Exercise actual auth/app forwarding and real policy/frame/audio consumers.
  const sync=useSyncStore();vi.spyOn(sync,'initializeData').mockResolvedValue(undefined)
  vi.spyOn(sync,'connectWebSocket').mockResolvedValue(undefined)
  if(reopen==='password'){vi.mocked(rpcClient.login).mockResolvedValueOnce({});await store.login('fresh')}
  if(reopen==='totp')await store.completeLoginAfterTotp(async()=>({}))
  if(reopen==='session'){vi.mocked(rpcClient.call).mockResolvedValueOnce({});expect(await store.checkSession({allowCookieWithoutLocalMarker:true,bootstrapDashboard:false})).toBe(true)}
  expect(auth.sessionClosed).toBe(false);expect(auth.isAuthenticated).toBe(true)
  install();expect(await ensureAppLaunchPolicy()).toBe(true);await settle()
  const c=await admit();expect(c.session).not.toBe(b.session);expect(c.session).not.toBe(a.session)
  send(b.source,state(c.session,'Stale window after fresh auth'))
  send(c.source,state(b.session,'Stale nonce after fresh auth'));await settle()
  expect(player.currentName.value).toBe('Song · Artist')
  send(c.source,state(c.session,'Fresh consumer'));await settle()
  expect(player.currentName.value).toBe('Fresh consumer · Artist')
  wrapper!.unmount();wrapper=undefined;await settle();expectCleared()
  expect(c.out).toHaveBeenCalledWith(expect.objectContaining({command:'pause',session:c.session}),origin)
 })
})
