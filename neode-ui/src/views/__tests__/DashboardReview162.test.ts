import {mount, flushPromises, type VueWrapper} from '@vue/test-utils'
import {nextTick,type App} from 'vue'
import {createPinia, setActivePinia, disposePinia} from 'pinia'
import {createRouter, createMemoryHistory} from 'vue-router'
import {afterEach,beforeEach,describe,expect,it,vi} from 'vitest'
import {finalizeEvent} from 'nostr-tools'
import {checkedRentalOffer} from '@/composables/signedRentalOffer'
import AppSession from '../AppSession.vue'
import Dashboard from '../Dashboard.vue'
import i18n from '@/i18n'
import {displayVersion} from '@/utils/version'
import {useAppLauncherStore} from '@/stores/appLauncher'
import GlobalAudioPlayer from '@/components/GlobalAudioPlayer.vue'
import {useAppStore} from '@/stores/app'
import {useAudioPlayer} from '@/composables/useAudioPlayer'
import {rpcClient} from '@/api/rpc-client'
import {__setSignedCatalogForTests, ensureAppLaunchPolicy} from '../discover/curatedApps'

// Substitute only I/O transports. Parent, frame, mediator, audio player/UI,
// resolver, auth/sync/app/launcher stores and unrelated UI are all real.
vi.mock('@/api/rpc-client',()=>({rpcClient:{logout:vi.fn(async()=>{}),call:vi.fn(async()=>{throw Error('unexpected RPC')})}}))
vi.mock('@/api/websocket',()=>({wsClient:{disconnect:vi.fn(),onDisconnect:vi.fn(),onReconnect:vi.fn()},applyDataPatch:vi.fn()}))

const id='indeedhub'
const origin='https://dashboard.example'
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
beforeEach(()=>{
 vi.stubGlobal('location', new URL(origin))
 vi.useFakeTimers({toFake:['setTimeout','clearTimeout','setInterval','clearInterval','Date']});vi.setSystemTime(new Date('2026-10-25T12:00:00Z'))
 localStorage.clear();localStorage.setItem('neode-auth','true');pinia=createPinia();setActivePinia(pinia);store=useAppStore()
 __setSignedCatalogForTests(null)
 fetcher=vi.fn(async(url:string)=>{if(url==='/api/app-catalog')return {ok:true,json:async()=>({apps:{[id]:entry()}})};throw Error('unexpected fetch '+url)})
 vi.stubGlobal('fetch',fetcher);vi.stubGlobal('requestAnimationFrame',vi.fn((callback:FrameRequestCallback)=>setTimeout(()=>callback(Date.now()),0)));vi.stubGlobal('WebSocket',class{constructor(){throw Error('Network forbidden')}})
})
afterEach(()=>{wrapper?.unmount();controls?.unmount();wrapper=undefined;controls=undefined;player.stop();disposePinia(pinia);vi.clearAllTimers();vi.useRealTimers();vi.unstubAllGlobals();vi.restoreAllMocks();document.body.innerHTML='';__setSignedCatalogForTests(null)})



const requestId='12345678-1234-4234-8234-123456789abc'
function setup(){return (wrapper!.findComponent(AppSession).vm as any).$.setupState}
function installation(){return {appId:id,appAudience:id,nodeDid:'did:key:fixture',appOrigins:[origin]}}
function registration(){return {type:'archipelago-media-registration-request',id:requestId,action:'select',intent:{version:1,requestId,nonce:'a'.repeat(64),producer:'b'.repeat(64),appAudience:id,nodeDid:'did:key:fixture',projectId:'project',priceSats:1,viewingSeconds:60,createdAt:Math.floor(Date.now()/1000),expiresAt:Math.floor(Date.now()/1000)+300}}}
function rental(){
 // Two offered rails preserve the explicit-review state this lifecycle test
 // exercises; single-Cashu offers intentionally request their quote immediately.
 const terms={nodeDid:'did:key:fixture',contentId:'registered_fixture',sha256:'a'.repeat(64),priceSats:1,viewingSeconds:60,paymentMethods:['cashu','lightning']}
 const signedEvent=finalizeEvent({kind:34235,created_at:1000,content:'',tags:[['d','fixture'],['title','Fixture'],['protocol','archipelago-rental-v1'],['t','archipelago-rental-v1'],['rental',JSON.stringify(terms)]]},new Uint8Array(32).fill(7))
 const offer={title:'Fixture',terms,signedEvent,eventId:signedEvent.id,producer:signedEvent.pubkey}
 checkedRentalOffer(offer)
 return {type:'archipelago-rental-request',id:requestId,playbackProtocol:2,offer}
}
function deferred(){let resolve!:(v:any)=>void,reject!:(e:Error)=>void;const promise=new Promise<any>((a,b)=>{resolve=a;reject=b});return {promise,resolve,reject}}
async function ready(){vi.mocked(rpcClient.call).mockReset();vi.mocked(rpcClient.call).mockResolvedValue(installation());await mounted();const a=await admit();setup().showIdentityPicker=false;await settle();vi.mocked(rpcClient.call).mockClear();return a}

describe('review162 stale-completion inspection',()=>{
 it.each(['resolve','reject'])('registration replacement survives old validation %s',async(outcome)=>{
  const a=await ready(),old=deferred(),bridge=setup().registrationBridge,data=registration()
  vi.mocked(rpcClient.call).mockImplementationOnce(()=>old.promise)
  send(a.source,data);await settle();expect(rpcClient.call).toHaveBeenCalledTimes(1)
  useAppLauncherStore().closePanel();await settle();useAppLauncherStore().openSession(id);await settle()
  send(a.source,data);await settle();expect(bridge.request.value).not.toBeNull();expect(bridge.phase.value).toBe('select');expect(bridge.error.value).toBe('')
  if(outcome==='resolve')old.resolve(installation());else old.reject(Error('old validation failure'))
  await settle();expect(bridge.request.value).not.toBeNull();expect(bridge.phase.value).toBe('select');expect(bridge.error.value).toBe('')
 })
 it.each(['resolve','reject'])('rental replacement survives old validation %s',async(outcome)=>{
  const a=await ready(),old=deferred(),bridge=setup().rentalBridge,data=rental()
  vi.mocked(rpcClient.call).mockImplementationOnce(()=>old.promise)
  send(a.source,data);await settle();expect(rpcClient.call).toHaveBeenCalledTimes(1)
  useAppLauncherStore().closePanel();await settle();useAppLauncherStore().openSession(id);await settle()
  send(a.source,data);await settle();expect(bridge.request.value).not.toBeNull();expect(bridge.phase.value).toBe('review');expect(bridge.error.value).toBe('')
  if(outcome==='resolve')old.resolve(installation());else old.reject(Error('old validation failure'))
  await settle();expect(bridge.request.value).not.toBeNull();expect(bridge.phase.value).toBe('review');expect(bridge.error.value).toBe('')
 })
 it.each(['resolve','reject'])('late rental review completion %s cannot restore a hidden request',async(outcome)=>{
  const a=await ready(),old=deferred(),bridge=setup().rentalBridge
  send(a.source,rental());await settle();expect(bridge.request.value).not.toBeNull()
  vi.mocked(rpcClient.call).mockImplementation(async(req:any)=>req.method==='media.registration.context'?installation():old.promise)
   bridge.review();await settle();expect(rpcClient.call).toHaveBeenCalledWith(expect.objectContaining({method:'content.native-rental-checkout'}))
  useAppLauncherStore().closePanel();await settle();useAppLauncherStore().openSession(id);await settle();a.out.mockClear()
  if(outcome==='resolve')old.resolve({state:'entitled',operation_id:requestId});else old.reject(Error('late rental failure'))
  await settle();expect(bridge.request.value).toBeNull();expect(bridge.quote.value).toBeNull();expect(bridge.error.value).toBe('');expect(bridge.phase.value).toBe('review')
  expect(a.out.mock.calls.filter(c=>c[0].type==='archipelago-rental-response')).toEqual([])
  expect(vi.mocked(rpcClient.call).mock.calls.some(c=>c[0].method==='content.playback-handle')).toBe(false)
 })
})
