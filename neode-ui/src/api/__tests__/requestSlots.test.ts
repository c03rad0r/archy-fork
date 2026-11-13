import { describe, expect, it } from 'vitest'
import { needsRpcSlots, RequestSlots } from '../requestSlots'

describe('HTTP request capacity', () => {
  it('protects HTTPS HTTP/1.1 connections and unknown protocols from background fan-out', () => {
    expect(needsRpcSlots('/rpc/v1', 'https://node.example/dashboard', 'http/1.1')).toBe(true)
    expect(needsRpcSlots('/rpc/v1', 'https://node.example/dashboard', '')).toBe(true)
    expect(needsRpcSlots('/rpc/v1', 'http://[fd00::1]/dashboard', 'http/1.1')).toBe(true)
  })

  it('preserves multiplexing only when the measured protocol belongs to the RPC origin', () => {
    for (const protocol of ['h2', 'h3']) {
      expect(needsRpcSlots('/rpc/v1', 'https://node.example/dashboard', protocol)).toBe(false)
      expect(needsRpcSlots('https://other.example/rpc/v1', 'https://node.example/dashboard', protocol)).toBe(true)
      expect(needsRpcSlots('http://node.example/rpc/v1', 'https://node.example/dashboard', protocol)).toBe(true)
    }
  })

  it('bounds active requests and admits queued work in order', async () => {
    const slots = new RequestSlots(2)
    const signal = new AbortController().signal
    const first = await slots.acquire(signal)
    const second = await slots.acquire(signal)
    const order: number[] = []
    const third = slots.acquire(signal).then(release => { order.push(3); return release })
    const fourth = slots.acquire(signal).then(release => { order.push(4); return release })
    await Promise.resolve()
    expect(order).toEqual([])
    first()
    const releaseThird = await third
    expect(order).toEqual([3])
    first() // A retry/catch/finally must not release capacity twice.
    await Promise.resolve()
    expect(order).toEqual([3])
    second()
    const releaseFourth = await fourth
    expect(order).toEqual([3, 4])
    releaseThird(); releaseFourth()
  })
  it('removes an aborted queued call without dispatching or blocking its successor', async () => {
    const slots = new RequestSlots(1)
    const signal = new AbortController().signal
    const release = await slots.acquire(signal)
    const cancelled = new AbortController()
    const pending = slots.acquire(cancelled.signal)
    const rejection = expect(pending).rejects.toMatchObject({ name: 'AbortError' })
    const next = slots.acquire(signal)
    cancelled.abort()
    await rejection
    release()
    const releaseNext = await next
    releaseNext()
    const final = await slots.acquire(signal)
    final()
  })
  it('leaves capacity for selected folders during a background peer scan', async () => {
    const slots = new RequestSlots(4)
    const signal = new AbortController().signal
    const releases = [await slots.acquire(signal, 'background'), await slots.acquire(signal, 'background')]
    let backgroundStarted = false
    const waiting = slots.acquire(signal, 'background').then(release => { backgroundStarted = true; return release })
    releases.push(await slots.acquire(signal), await slots.acquire(signal))
    expect(backgroundStarted).toBe(false)
    releases[2]!()
    await Promise.resolve()
    expect(backgroundStarted).toBe(false)
    releases[0]!()
    const finish = await waiting
    expect(backgroundStarted).toBe(true)
    releases.forEach(release => release())
    finish()
  })

  it('admits selected work before queued background requests', async () => {
    const slots = new RequestSlots(1)
    const signal = new AbortController().signal
    const first = await slots.acquire(signal)
    const order: string[] = []
    const background = slots.acquire(signal, 'background').then(release => { order.push('background'); return release })
    const foreground = slots.acquire(signal).then(release => { order.push('foreground'); return release })
    first()
    const next = await foreground
    expect(order).toEqual(['foreground'])
    next()
    const last = await background
    expect(order).toEqual(['foreground', 'background'])
    last()
  })

})
