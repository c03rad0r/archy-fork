import { mount, flushPromises } from '@vue/test-utils'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import SystemShutdown from '../SystemShutdown.vue'

const { call } = vi.hoisted(() => ({ call: vi.fn() }))
vi.mock('@/api/rpc-client', () => ({ rpcClient: { call } }))
const render = () => mount(SystemShutdown, { global: { stubs: { Teleport: true } } })

describe('dashboard shutdown', () => {
  beforeEach(() => { call.mockReset(); call.mockResolvedValue({ shutdown_requested: true }) })

  it('opening and cancelling do not request shutdown; cancellation erases the password', async () => {
    const view = render()
    await view.get('button').trigger('click')
    expect(view.get('form').text()).toContain('physical access')
    expect(view.get('button[type=submit]').attributes()).toHaveProperty('disabled')
    await view.get('input').setValue('owner password')
    await view.get('button[type=button]').trigger('click')
    expect(view.find('form').exists()).toBe(false)
    await view.get('button').trigger('click')
    expect((view.get('input').element as HTMLInputElement).value).toBe('')
    expect(call).not.toHaveBeenCalled()
  })

  it('requires a password even if a submit event is dispatched directly', async () => {
    const view = render()
    await view.get('button').trigger('click')
    await view.get('form').trigger('submit')
    expect(call).not.toHaveBeenCalled()
  })

  it('sends one confirmed request and describes acknowledgement without claiming the machine is off', async () => {
    let finish!: (value: { shutdown_requested: boolean }) => void
    call.mockReturnValue(new Promise(resolve => { finish = resolve }))
    const view = render()
    await view.get('button').trigger('click')
    await view.get('input').setValue('owner password')
    await view.get('form').trigger('submit')
    await view.get('form').trigger('submit')
    expect(call).toHaveBeenCalledTimes(1)
    expect(call).toHaveBeenCalledWith({ method: 'system.shutdown', params: { confirm: true, password: 'owner password' } })
    finish({ shutdown_requested: true })
    await flushPromises()
    expect(view.find('form').exists()).toBe(false)
    expect(view.get('[role=status]').text()).toContain('Wait until the machine is off')
    expect(view.get('button').attributes()).toHaveProperty('disabled')
  })

  it('keeps a rejected request visible, clears the password, and never reports success', async () => {
    call.mockRejectedValue(new Error('Password incorrect'))
    const view = render()
    await view.get('button').trigger('click')
    await view.get('input').setValue('wrong password')
    await view.get('form').trigger('submit')
    await flushPromises()
    expect(view.get('[role=alert]').text()).toBe('Password incorrect')
    expect((view.get('input').element as HTMLInputElement).value).toBe('')
    expect(view.find('[role=status]').exists()).toBe(false)
    expect(call).toHaveBeenCalledTimes(1)
  })

  it('requires an explicit backend acknowledgement', async () => {
    call.mockResolvedValue({})
    const view = render()
    await view.get('button').trigger('click')
    await view.get('input').setValue('owner password')
    await view.get('form').trigger('submit')
    await flushPromises()
    expect(view.get('[role=alert]').text()).toContain('not acknowledged')
    expect(view.find('[role=status]').exists()).toBe(false)
  })
})
