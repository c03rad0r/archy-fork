import { mount } from '@vue/test-utils'
import { beforeEach, expect, it, vi } from 'vitest'
import RentalPurchaseConsent from '../RentalPurchaseConsent.vue'
beforeEach(()=>{
 HTMLDialogElement.prototype.showModal=vi.fn(function(this:HTMLDialogElement){this.open=true})
 HTMLDialogElement.prototype.close=vi.fn(function(this:HTMLDialogElement){this.open=false})
})
it('shows the total in a modal dialog and emits approval only from its explicit Pay button', async()=>{
 const wrapper=mount(RentalPurchaseConsent,{props:{request:{title:'Film',terms:{priceSats:8,viewingSeconds:3600,paymentMethods:['cashu']}} as any,quote:{wallet_debit_sats:10,network:'mainnet'},phase:'confirm',error:'',paymentMethod:'cashu'}})
 expect(wrapper.find('dialog').exists()).toBe(false)
 expect(wrapper.classes()).toContain('absolute')
 expect(wrapper.find('[role=dialog]').exists()).toBe(true)
 expect(wrapper.text()).toContain('Pay 10 Sats')
 expect(wrapper.text()).toContain('Total wallet debit, including fees')
 expect(wrapper.findAll('input[type="radio"]')).toHaveLength(0)
 expect(wrapper.emitted('approve')).toBeUndefined()
 await wrapper.findAll('button').find(b=>b.text().startsWith('Pay 10'))!.trigger('click')
 expect(wrapper.emitted('approve')).toHaveLength(1)
 await wrapper.setProps({phase:'paying',progress:'Preparing video: 50%. Your viewing time has not started.'})
 expect(wrapper.text()).toContain('Confirming payment');expect(wrapper.findAll('button').some(b=>b.text().startsWith('Pay '))).toBe(false)
 expect(wrapper.text()).toContain('Preparing video: 50%')
 await wrapper.setProps({request:null})
 expect(wrapper.find('[role=dialog]').exists()).toBe(false)
 wrapper.unmount()
})

it('shows the real external invoice without a node-wallet Pay button',async()=>{
 const writeText=vi.fn().mockResolvedValue(undefined)
 Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText}})
 const wrapper=mount(RentalPurchaseConsent,{props:{request:{title:'Film',terms:{priceSats:8,viewingSeconds:3600,paymentMethods:['lightning']}} as any,quote:{state:'external_payment_required',payment_origin:'external',wallet_debit_sats:0,network:'mainnet',rail:'lightning',price_sats:8,invoice:'lnbcfixture'},phase:'external',error:'',paymentMethod:'external-lightning'}})
 expect(wrapper.text()).toContain('Pay with Lightning')
 expect(wrapper.text()).toContain('Lightning invoice')
 expect(wrapper.text()).toContain('lnbcfixture')
 expect(wrapper.find('textarea[aria-label="Lightning invoice"]').exists()).toBe(false)
 await wrapper.findAll('button').find(button=>button.text()==='Copy')!.trigger('click')
 expect(writeText).toHaveBeenCalledWith('lnbcfixture')
 expect(wrapper.text()).toContain('Copied')
 expect(wrapper.text()).not.toContain('Maximum wallet debit')
 expect(wrapper.findAll('button').some(button=>button.text().startsWith('Pay '))).toBe(false)
 expect(wrapper.text()).not.toContain('Check payment')
 expect(wrapper.text()).toContain('opens automatically')
 await wrapper.findAll('button').find(button=>button.text()==='Change payment method')!.trigger('click')
 expect(wrapper.emitted('changeMethod')).toHaveLength(1)
 expect(wrapper.emitted('review')).toBeUndefined()
 expect(wrapper.emitted('approve')).toBeUndefined()
 wrapper.unmount()
})

it('reviews an external ecash token without presenting a node-wallet charge',async()=>{
 const request={title:'Film',terms:{priceSats:8,viewingSeconds:3600,paymentMethods:['cashu']}} as any
 const wrapper=mount(RentalPurchaseConsent,{props:{request,quote:null,phase:'review',error:'',paymentMethod:'external-cashu'}})
 await wrapper.get('textarea[aria-label="Ecash token"]').setValue('cashuA-private-fixture')
 await wrapper.findAll('button').find(button=>button.text()==='Continue')!.trigger('click')
 expect(wrapper.emitted('review')?.[0]).toEqual(['cashuA-private-fixture'])
 await wrapper.setProps({quote:{state:'confirmation_required',payment_origin:'external',wallet_debit_sats:9,redemption_fee_sats:1,network:'mainnet'},phase:'confirm'})
 expect(wrapper.find('textarea[aria-label="Ecash token"]').exists()).toBe(false)
 expect(wrapper.text()).toContain('Entire token, including fees')
 expect(wrapper.text()).toContain('No change is returned')
 expect(wrapper.text()).not.toContain('from node wallet')
 expect(wrapper.findAll('button').some(button=>button.text()==='Cancel payment')).toBe(true)
 wrapper.unmount()
})

it('never offers an external or node-wallet selector after Ecash was chosen',()=>{
 const wrapper=mount(RentalPurchaseConsent,{props:{request:{title:'Film',terms:{priceSats:15,viewingSeconds:3600,paymentMethods:['cashu','lightning','onchain']}} as any,quote:null,phase:'loading',error:'',paymentMethod:'cashu'}})
 expect(wrapper.findAll('input[type="radio"]')).toHaveLength(0);expect(wrapper.text()).not.toContain('External');expect(wrapper.text()).toContain('Connecting');wrapper.unmount()
})

it('uses the approved external wallet rail buttons before a payment request exists', async()=>{
 const wrapper=mount(RentalPurchaseConsent,{props:{request:{title:'Film',terms:{priceSats:546,viewingSeconds:3600,paymentMethods:['cashu','lightning','onchain']}} as any,quote:null,phase:'review',error:'',paymentMethod:'external-lightning',selectionLocked:false}})
 expect(wrapper.findAll('input[type="radio"]')).toHaveLength(0)
 await wrapper.findAll('button').find(button=>button.text()==='On-chain')!.trigger('click')
 expect(wrapper.emitted('selectMethod')?.[0]).toEqual(['external-onchain'])
 expect(wrapper.emitted('approve')).toBeUndefined()
 wrapper.unmount()
})

it('ends bounded preparation honestly without another Pay or unpaid-cancellation action',()=>{
 const wrapper=mount(RentalPurchaseConsent,{props:{request:{title:'Film',terms:{priceSats:8,viewingSeconds:3600,paymentMethods:['cashu']}} as any,quote:{wallet_debit_sats:10,network:'mainnet',approval_sent:true},phase:'review',error:'Video preparation timed out. Your original purchase is retained.',paymentMethod:'cashu'}})
 expect(wrapper.text()).toContain('Your video is taking longer than expected')
 expect(wrapper.text()).not.toContain('We couldn’t connect');expect(wrapper.text()).not.toContain('Check purchase')
 expect(wrapper.findAll('button').some(b=>b.text().startsWith('Pay ')||b.text()==='Cancel payment')).toBe(false)
 expect(wrapper.find('[aria-busy]').attributes('aria-busy')).toBe('false');wrapper.unmount()
})
