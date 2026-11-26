import { describe, it, expect, vi } from 'vitest'
import { mount } from '@vue/test-utils'
import PasswordRevealInput from '../PasswordRevealInput.vue'

// #145: the reveal toggle exists so a fresh-install user typing a WiFi key
// from across the room can see what they typed. The contract: masked by
// default, one tap reveals, v-model and enter behave like a plain input.

describe('PasswordRevealInput', () => {
  it('masks by default and reveals on toggle', async () => {
    const wrapper = mount(PasswordRevealInput, {
      props: { modelValue: 'hunter2', placeholder: 'WiFi password' },
    })
    const input = wrapper.find('input')
    expect(input.attributes('type')).toBe('password')

    await wrapper.find('button').trigger('click')
    expect(input.attributes('type')).toBe('text')

    await wrapper.find('button').trigger('click')
    expect(input.attributes('type')).toBe('password')
  })

  it('syncs v-model through update:modelValue', async () => {
    const wrapper = mount(PasswordRevealInput, { props: { modelValue: '' } })
    await wrapper.find('input').setValue('s3cret')
    const emitted = wrapper.emitted('update:modelValue') as string[][]
    expect(emitted[emitted.length - 1]).toEqual(['s3cret'])
  })

  it('emits enter on Enter keyup — the WiFi modal submits from the keyboard', async () => {
    const wrapper = mount(PasswordRevealInput, { props: { modelValue: 'pw' } })
    await wrapper.find('input').trigger('keyup.enter')
    expect(wrapper.emitted('enter')).toHaveLength(1)
  })

  it('passes placeholder and disabled through to the input', () => {
    const wrapper = mount(PasswordRevealInput, {
      props: { modelValue: '', placeholder: 'WiFi password', disabled: true },
    })
    const input = wrapper.find('input')
    expect(input.attributes('placeholder')).toBe('WiFi password')
    expect(input.attributes('disabled')).toBeDefined()
  })
})


it('forwards label, validation and keyboard attributes to the actual input', async () => {
  const keydown = vi.fn()
  const wrapper = mount(PasswordRevealInput, {
    attachTo: document.body,
    props: { modelValue: 'example', inputClass: 'pr-12 custom-input' },
    attrs: { id: 'setup-password', required: true, 'aria-describedby': 'hint',
      'data-controller-no-submit': '', onKeydown: keydown },
  })
  const input = wrapper.get('input')
  expect(input.attributes('id')).toBe('setup-password')
  expect(input.attributes('required')).toBeDefined()
  expect(input.attributes('aria-describedby')).toBe('hint')
  expect(input.attributes('data-controller-no-submit')).toBeDefined()
  expect(input.classes()).toContain('custom-input')
  wrapper.vm.focus({ preventScroll: true })
  expect(document.activeElement).toBe(input.element)
  await input.trigger('keydown', { key: 'Enter' })
  expect(keydown).toHaveBeenCalledTimes(1)
  expect(wrapper.get('button').attributes('type')).toBe('button')
  wrapper.unmount()
})

it('hides again during a disabled submission and cannot reveal disabled secrets', async () => {
  const wrapper = mount(PasswordRevealInput, { props: { modelValue: 'example' } })
  await wrapper.get('button').trigger('click')
  expect(wrapper.get('button').attributes('aria-pressed')).toBe('true')
  await wrapper.setProps({ disabled: true })
  expect(wrapper.get('input').attributes('type')).toBe('password')
  expect(wrapper.get('button').attributes('disabled')).toBeDefined()
  await wrapper.get('button').trigger('click')
  expect(wrapper.get('input').attributes('type')).toBe('password')
})
