import { describe, expect, it } from 'vitest'
import { usePeerPaymentOperations } from './peerPaymentOperations'

describe('payment operation completion ownership', () => {
  it('does not let a duplicated old completion clear the next operation in the same modal', () => {
    const ui = usePeerPaymentOperations(() => ({ peer: 'seller', item: 'file', generation: 1 }))
    const first = ui.begin('invoice', 'seller', 'file')!
    expect(ui.finish(first)).toBe(true)
    const second = ui.begin('invoice-status', 'seller', 'file')!
    expect(ui.selected(first)).toBe(false)
    expect(ui.finish(first)).toBe(false)
    expect(ui.current.value?.token).toBe(second.token)
    expect(ui.busy.value).toBe(true)
    expect(ui.finish(second)).toBe(true)
    expect(ui.busy.value).toBe(false)
  })
  it('releases only external quote UI ownership when switching tabs', () => {
    const ui = usePeerPaymentOperations(() => ({ peer: 'seller', item: 'file', generation: 1 }))
    const invoice = ui.begin('invoice', 'seller', 'file')!
    ui.releaseExternalQuote()
    expect(ui.selected(invoice)).toBe(false)
    const address = ui.begin('onchain-qr', 'seller', 'file')!
    expect(ui.finish(invoice)).toBe(false)
    expect(ui.selected(address)).toBe(true)
    ui.finish(address)
    const check = ui.begin('external-check', 'seller', 'file')!
    ui.releaseExternalQuote()
    expect(ui.selected(check)).toBe(false)
    const send = ui.begin('onchain-send', 'seller', 'file')!
    ui.releaseExternalQuote()
    expect(ui.selected(send)).toBe(true)
    expect(ui.begin('invoice', 'seller', 'file')).toBeNull()
  })
})
