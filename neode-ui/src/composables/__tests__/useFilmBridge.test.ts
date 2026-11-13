import {beforeEach,afterEach,expect,it,vi} from 'vitest'
import {finalizeEvent} from 'nostr-tools'
import {nextTick} from 'vue'
const rpc=vi.hoisted(()=>({call:vi.fn()}))
vi.mock('@/api/rpc-client',()=>({rpcClient:rpc}))
import {useFilmBridge} from '../useFilmBridge'
const handle='a'.repeat(64)
const publication=finalizeEvent({kind:34235,created_at:1,content:'',tags:[['title','Allowance test'],['protocol','archipelago-film-v2'],['metered',JSON.stringify({priceSats:10,intervalMicros:60000000,ownershipCapSats:15})]]},new Uint8Array(32).fill(12))
let bridge:ReturnType<typeof useFilmBridge>
beforeEach(()=>{rpc.call.mockReset();rpc.call.mockImplementation(async({method})=>method==='media.registration.context'?{appId:'indeedhub',appOrigins:[location.origin]}:method==='film.quote'?{handle,network:'mainnet',mint_url:'https://mint.test',maximum_wallet_debit:15}:method==='film.approve'?{handle,playback_url:`/api/film-playback/${handle}/index.m3u8`}:{stopped:true});HTMLDialogElement.prototype.showModal=function(){this.setAttribute('open','')};HTMLDialogElement.prototype.close=function(){this.removeAttribute('open')}})
afterEach(()=>bridge?.dispose())
function fixture(){const source={postMessage:vi.fn()} as unknown as Window;bridge=useFilmBridge({appId:()=> 'indeedhub',appUrl:()=>location.origin,frameWindow:()=>source},()=>false);const send=(action:string,extra={})=>bridge.handle({data:{type:'archipelago-rental-request',id:'request-one',action,publication,...extra},source,origin:location.origin} as MessageEvent);return {source,send}}
async function click(text:string){const button=[...document.querySelectorAll('button')].find(b=>b.textContent?.includes(text));expect(button).toBeTruthy();button!.click();await new Promise(r=>setTimeout(r,0));await nextTick()}
it('requires separate review and approval before exposing playback',async()=>{const f=fixture();await f.send('film-request');expect(rpc.call).not.toHaveBeenCalled();await click('Review');expect(rpc.call.mock.calls.some(([v])=>v.method==='film.quote')).toBe(true);expect(rpc.call.mock.calls.some(([v])=>v.method==='film.approve')).toBe(false);await click('Approve');expect(f.source.postMessage).toHaveBeenCalledWith(expect.objectContaining({result:expect.objectContaining({handle,playback_url:`${location.origin}/api/film-playback/${handle}/index.m3u8`})}),location.origin);await f.send('film-stop',{handle});expect(rpc.call).toHaveBeenCalledWith({method:'film.stop',params:{handle}})})
it('rejects forged publications and unowned handles without wallet calls',async()=>{const f=fixture();await f.send('film-request',{publication:{...publication,sig:'0'.repeat(128)}});await f.send('film-status',{handle});expect(rpc.call).not.toHaveBeenCalled();expect(bridge.request.value).toBe(false)})
it('closing the originating request dismisses consent without payment',async()=>{const f=fixture();await f.send('film-request');await f.send('film-cancel');expect(bridge.request.value).toBe(false);expect(rpc.call).not.toHaveBeenCalled()})
