import { mount } from '@vue/test-utils'
import { beforeEach, expect, it, vi } from 'vitest'
import RentalPurchaseConsent from '../RentalPurchaseConsent.vue'
beforeEach(()=>{
 HTMLDialogElement.prototype.showModal=vi.fn(function(this:HTMLDialogElement){this.open=true})
 HTMLDialogElement.prototype.close=vi.fn(function(this:HTMLDialogElement){this.open=false})
})
it('shows the total in a modal dialog and emits approval only from its explicit Pay button', async()=>{
 const wrapper=mount(RentalPurchaseConsent,{props:{request:{title:'Film',terms:{priceSats:8,viewingSeconds:3600,paymentMethods:['cashu']}} as any,quote:{wallet_debit_sats:10,network:'mainnet'},phase:'confirm',error:'',paymentMethod:'cashu'}})
 expect(wrapper.find('dialog').element.open).toBe(true)
 expect(wrapper.text()).toContain('Total wallet debit, including fees')
 expect(wrapper.findAll('input[type="radio"]')).toHaveLength(0)
 expect(wrapper.emitted('approve')).toBeUndefined()
 await wrapper.findAll('button').find(b=>b.text().startsWith('Pay 10'))!.trigger('click')
 expect(wrapper.emitted('approve')).toHaveLength(1)
 await wrapper.setProps({phase:'paying'})
 expect(wrapper.findAll('button').find(b=>b.text()==='Check purchase')!.attributes('disabled')).toBeDefined()
 await wrapper.setProps({request:null})
 expect(wrapper.find('dialog').element.open).toBe(false)
 wrapper.unmount()
})
