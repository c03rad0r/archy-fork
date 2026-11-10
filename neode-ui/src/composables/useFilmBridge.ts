import {createApp,h,reactive,ref,type App} from 'vue'
import {verifyEvent,type Event} from 'nostr-tools'
import {rpcClient} from '@/api/rpc-client'
import {installedOriginMatches} from './useMediaRegistrationBridge'
import {supportsRentalPlaybackOrigin} from './useRentalPurchaseBridge'
import FilmAllowanceConsent from '@/components/FilmAllowanceConsent.vue'
export function useFilmBridge(context:{appId:()=>string;appUrl:()=>string;frameWindow:()=>Window|null;consentBusy?:()=>boolean},otherBusy:()=>boolean){
 const request=ref(false),handles=new Map<string,{source:Window;origin:string}>();let epoch=0,app:App|undefined,element:HTMLElement|undefined,pending:{source:Window;origin:string;id:string;event:Event;epoch:number}|undefined
 const state=reactive({title:'',price:0,interval:0,cap:null as number|null,maximum:'',quote:null as null|{handle:string;network:string;maximum_wallet_debit:number;mint_url:string},busy:false,error:''})
 const current=(p:NonNullable<typeof pending>)=>pending===p&&p.epoch===epoch&&p.source===context.frameWindow()&&p.origin===new URL(context.appUrl(),location.origin).origin
 const reply=(p:{source:Window;origin:string;id:string},result?:unknown,error?:string)=>p.source.postMessage({type:'archipelago-rental-response',id:p.id,...(error?{error}:{result})},p.origin)
 function close(){app?.unmount();element?.remove();app=undefined;element=undefined;pending=undefined;request.value=false;epoch++}
 function cancel(){for(const handle of handles.keys())void rpcClient.call({method:'film.stop',params:{handle}}).catch(()=>{});handles.clear();if(pending)reply(pending,undefined,'Wallet closed.');close()}
 async function installed(origin:string){const v=await rpcClient.call<{appId:string;appOrigins:string[]}>({method:'media.registration.context',params:{}});if(v.appId!=='indeedhub'||!v.appOrigins.some(o=>installedOriginMatches(origin,o)))throw new Error('Installed app changed')}
 async function run(approve:boolean){const p=pending;if(!p||!current(p)||state.busy)return;state.busy=true;state.error='';try{
  if(otherBusy()||context.consentBusy?.())throw new Error('Finish the other native confirmation first.')
  await installed(p.origin);if(!current(p))return
  if(approve){if(!state.quote)throw new Error('Review allowance first');const handle=state.quote.handle;const result=await rpcClient.call<{handle:string;playback_url:string}>({method:'film.approve',params:{handle}});if(!current(p)){void rpcClient.call({method:'film.stop',params:{handle}});return}if(result.handle!==handle||result.playback_url!==`/api/film-playback/${handle}/index.m3u8`)throw new Error('Playback binding changed');handles.set(handle,{source:p.source,origin:p.origin});reply(p,{...result,playback_url:new URL(result.playback_url,location.origin).href});close()
  }else {if(!/^[1-9][0-9]*$/.test(state.maximum)||!Number.isSafeInteger(Number(state.maximum)))throw new Error('Enter a whole-sat wallet limit.');const q=await rpcClient.call<NonNullable<typeof state.quote>>({method:'film.quote',params:{publication:p.event,maximum_wallet_debit:Number(state.maximum)}});if(!current(p))return;if(!/^[0-9a-f]{64}$/.test(q.handle)||!Number.isSafeInteger(q.maximum_wallet_debit)||q.maximum_wallet_debit<1)throw new Error('Invalid allowance quote');state.quote=q;state.maximum=String(q.maximum_wallet_debit)}
 }catch{if(current(p))state.error='We couldn’t connect. Try again.'}finally{state.busy=false}}
 async function handle(event:MessageEvent){if(!String(event.data?.action).startsWith('film-'))return false
  if(event.data.type!=='archipelago-rental-request'||event.source!==context.frameWindow()||context.appId()!=='indeedhub'||event.origin!==new URL(context.appUrl(),location.origin).origin)return true
  const p={source:event.source as Window,origin:event.origin,id:event.data.id};if(typeof p.id!=='string'||p.id.length>64)return true
  try{if(event.data.action==='film-cancel'){if(pending?.id===p.id)cancel();return true}
   if(event.data.action==='film-request'){
    if(pending||otherBusy()||context.consentBusy?.())throw new Error('Native confirmation busy')
    if(!supportsRentalPlaybackOrigin(p.origin,location.origin))throw new Error('Use the same node address')
    const raw=event.data.publication as Event;const wire=JSON.stringify({id:raw.id,pubkey:raw.pubkey,created_at:raw.created_at,kind:raw.kind,tags:raw.tags,content:raw.content,sig:raw.sig});if(wire.length>32768)throw new Error('Publication too large');const signed:Event=JSON.parse(wire)
    if(!verifyEvent(signed)||![34235,34236].includes(signed.kind))throw new Error('Invalid signature')
    const one=(name:string)=>{const t=signed.tags.filter(t=>t[0]===name);if(t.length!==1||t[0]?.length!==2)throw new Error('Ambiguous publication');return t[0][1]!}
    if(one('protocol')!=='archipelago-film-v2')throw new Error('Invalid film');const t=JSON.parse(one('metered'))
    if(!Number.isSafeInteger(t.priceSats)||t.priceSats<1||!Number.isSafeInteger(t.intervalMicros)||t.intervalMicros<1)throw new Error('Invalid rate')
    pending={...p,event:signed,epoch};request.value=true;Object.assign(state,{title:one('title'),price:t.priceSats,interval:t.intervalMicros/1e6,cap:t.ownershipCapSats,maximum:String(t.ownershipCapSats??t.priceSats),quote:null,busy:false,error:''})
    element=document.createElement('div');document.body.append(element);app=createApp({render:()=>h(FilmAllowanceConsent,{...state,onCancel:cancel,onMaximum:(v:string)=>state.maximum=v,onReview:()=>run(false),onApprove:()=>run(true)})});app.mount(element)
  }else if(['film-status','film-stop'].includes(event.data.action)){
    const handle=event.data.handle,binding=handles.get(handle);if(!binding||binding.source!==p.source||binding.origin!==p.origin)throw new Error('Unknown film handle');await installed(p.origin);const result=await rpcClient.call({method:event.data.action==='film-stop'?'film.stop':'film.status',params:{handle}});reply(p,result)
  }else throw new Error('Unknown film action')
  }catch{reply(p,undefined,'We couldn’t connect. Try again.')}return true
 }
 function dispose(){cancel();for(const handle of handles.keys())void rpcClient.call({method:'film.stop',params:{handle}}).catch(()=>{});handles.clear()}
 return {request,handle,cancel,dispose,isBusy:()=>request.value}
}
