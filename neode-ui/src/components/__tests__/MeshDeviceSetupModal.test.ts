import { mount, flushPromises } from '@vue/test-utils'
import { reactive } from 'vue'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import MeshDeviceSetupModal from '../mesh/MeshDeviceSetupModal.vue'

const state = reactive({
  flashFlowPath: null as string | null,
  detectedSetupPath: null as string | null,
  undismissedDetectedDevices: [] as string[],
  status: {
    device_type: 'meshcore',
    detected_device_info: [{ path: '/dev/fixture', vid: '10c4', pid: 'ea60' }],
  },
  flashDevice: vi.fn(),
  flashStatus: vi.fn(),
  closeFlashFlow: vi.fn(),
  closeDetectedSetup: vi.fn(),
  dismissDetectedDevice: vi.fn(),
  probeDevice: vi.fn(),
})
vi.mock('@/stores/mesh', () => ({ useMeshStore: () => state }))
vi.mock('@/stores/app', () => ({ useAppStore: () => ({ serverName: 'Fixture' }) }))
vi.mock('vue-router', () => ({ useRouter: () => ({ push: vi.fn() }) }))

async function open() {
  const wrapper = mount(MeshDeviceSetupModal, {
    global: { stubs: { BaseModal: { template: '<div><slot /></div>' } } },
  })
  state.flashFlowPath = '/dev/fixture'
  await flushPromises()
  return wrapper
}

describe('LoRa firmware board selection', () => {
  beforeEach(() => {
    state.flashFlowPath = null
    state.detectedSetupPath = null
    state.flashDevice.mockReset()
    state.flashStatus.mockReset()
    state.flashStatus.mockResolvedValue({ active: false })
    state.probeDevice.mockReset()
    state.undismissedDetectedDevices = []
  })

  it('does not infer Heltec V3 from a generic CP2102 adapter', async () => {
    const wrapper = await open()
    const board = wrapper.findAll('select')[1]!
    expect((board.element as HTMLSelectElement).value).toBe('')
    await wrapper.find('input[type="checkbox"]').setValue(true)
    const flash = wrapper.findAll('button').find(button => button.text().includes('Erase & Flash Now'))!
    expect((flash.element as HTMLButtonElement).disabled).toBe(true)
    expect(state.flashDevice).not.toHaveBeenCalled()
    await board.setValue('heltec-v3')
    await flash.trigger('click')
    expect(state.flashDevice).toHaveBeenCalledExactlyOnceWith('/dev/fixture', 'meshcore', 'heltec-v3')
    wrapper.unmount()
  })

  it('shows a failed tool preflight without entering flashing progress', async () => {
    state.flashDevice.mockRejectedValueOnce(new Error('Radio flashing tools are missing'))
    const wrapper = await open()
    await wrapper.findAll('select')[1]!.setValue('heltec-v4')
    await wrapper.find('input[type="checkbox"]').setValue(true)
    await wrapper.findAll('button').find(button => button.text().includes('Erase & Flash Now'))!.trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('Radio flashing tools are missing')
    expect(wrapper.text()).toContain('Erase & Flash Now')
    expect(state.flashStatus).toHaveBeenCalledTimes(2)
    wrapper.unmount()
  })

  it('restricts RAK4631 to Meshtastic and explains application-only UF2', async () => {
    const wrapper = await open()
    await wrapper.findAll('select')[1]!.setValue('rak4631')
    await wrapper.find('input[type="checkbox"]').setValue(true)
    const button = wrapper.findAll('button').find(b => b.text() === 'Copy UF2 Firmware')!
    expect((button.element as HTMLButtonElement).disabled).toBe(true)
    expect(wrapper.text()).toContain('Choose Meshtastic for RAK4631')
    expect(wrapper.text()).not.toContain('erases the entire chip')
    expect(wrapper.text()).toContain('Double-press')
    await wrapper.findAll('select')[0]!.setValue('meshtastic')
    await button.trigger('click')
    expect(state.flashDevice).toHaveBeenCalledExactlyOnceWith('/dev/fixture', 'meshtastic', 'rak4631')
    wrapper.unmount()
  })

  it('recovers a copied UF2 without claiming verified success or probing a stale port', async () => {
    state.flashStatus.mockResolvedValue({ active: false, done: true, stage: 'awaitingreconnect', percent: 100, log_tail: [] })
    const wrapper = await open()
    expect(wrapper.text()).toContain('Firmware copied — reconnect and check detected firmware')
    expect(wrapper.text()).toContain('Close — verification pending')
    expect(wrapper.text()).not.toContain('Flash complete')
    expect(state.probeDevice).not.toHaveBeenCalled()
    expect(state.flashDevice).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('blocks duplicate submission and shows the accepted queue', async () => {
    let accept!: () => void
    state.flashDevice.mockReturnValue(new Promise<void>(resolve => { accept = resolve }))
    const wrapper = await open()
    await wrapper.findAll('select')[1]!.setValue('heltec-v4')
    await wrapper.find('input[type="checkbox"]').setValue(true)
    const button = wrapper.findAll('button').find(b => b.text().includes('Erase & Flash Now'))!
    await button.trigger('click')
    await button.trigger('click')
    expect(state.flashDevice).toHaveBeenCalledTimes(1)
    expect(wrapper.text()).toContain('Starting…')
    accept()
    await flushPromises()
    expect(wrapper.text()).toContain('Queued — waiting for radio operation to finish')
    expect(wrapper.text()).toContain('Cancel')
    wrapper.unmount()
  })

  it('recovers a running server job instead of offering another flash', async () => {
    state.flashStatus.mockResolvedValue({ active: true, stage: 'verifying', log_tail: [] })
    const wrapper = await open()
    expect(wrapper.text()).toContain('Verifying firmware and device signature')
    expect(wrapper.text()).not.toContain('Erase & Flash Now')
    expect(state.flashDevice).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('recovers an accepted job when the submission response is lost', async () => {
    state.flashDevice.mockRejectedValueOnce(new Error('RPC timeout'))
    const wrapper = await open()
    state.flashStatus.mockResolvedValue({ active: true, stage: 'queued', log_tail: [] })
    await wrapper.findAll('select')[1]!.setValue('heltec-v4')
    await wrapper.find('input[type="checkbox"]').setValue(true)
    await wrapper.findAll('button').find(b => b.text() === 'Erase & Flash Now')!.trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('Queued — waiting')
    expect(wrapper.text()).not.toContain('Erase & Flash Now')
    expect(state.flashDevice).toHaveBeenCalledTimes(1)
    wrapper.unmount()
  })

  it('disables destructive submission while the detection probe is pending', async () => {
    let finish!: (value: unknown) => void
    state.probeDevice.mockReturnValue(new Promise(resolve => { finish = resolve }))
    const wrapper = mount(MeshDeviceSetupModal, {
      global: { stubs: { BaseModal: { template: '<div><slot /></div>' } } },
    })
    state.detectedSetupPath = '/dev/fixture'
    await flushPromises()
    await wrapper.findAll('button').find(b => b.text() === 'Flash Firmware…')!.trigger('click')
    await wrapper.findAll('select')[0]!.setValue('reticulum')
    await wrapper.findAll('select')[1]!.setValue('heltec-v4')
    await wrapper.find('input[type="checkbox"]').setValue(true)
    const button = wrapper.findAll('button').find(b => b.text() === 'Probing radio…')!
    expect((button.element as HTMLButtonElement).disabled).toBe(true)
    await button.trigger('click')
    expect(state.flashDevice).not.toHaveBeenCalled()
    finish({ kind: 'reticulum' })
    await flushPromises()
    expect(wrapper.text()).toContain('Erase & Flash Now')
    wrapper.unmount()
  })

  it('never opens over another page for a newly detected radio without an explicit setup action', async () => {
    state.undismissedDetectedDevices = ['/dev/fixture']
    const wrapper = mount(MeshDeviceSetupModal, {
      global: { stubs: { BaseModal: { props: ['show'], template: '<div v-if="show" role="dialog"><slot /></div>' } } },
    })
    await flushPromises()
    expect(wrapper.find('[role="dialog"]').exists()).toBe(false)
    expect(state.probeDevice).not.toHaveBeenCalled()
    state.probeDevice.mockResolvedValue({ kind: 'reticulum' })
    state.detectedSetupPath = '/dev/fixture'
    await flushPromises()
    expect(wrapper.find('[role="dialog"]').exists()).toBe(true)
    expect(state.probeDevice).toHaveBeenCalledWith('/dev/fixture')
    wrapper.unmount()
  })
})
