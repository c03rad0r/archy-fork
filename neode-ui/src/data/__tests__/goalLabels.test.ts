import { describe, expect, it } from 'vitest'
import en from '@/locales/en.json'
import es from '@/locales/es.json'
import { getGoalById } from '../goals'
import { flattenForSearch } from '../helpTree'

describe('operator goal labels', () => {
  it('renames the visible tab while retaining its locale key', () => {
    expect(en.home.setupTab).toBe('Goals')
    expect(es.home.setupTab).toBe('Objetivos')
  })
  it('keeps the original identity goal and help route under its new label', () => {
    expect(getGoalById('create-identity')?.title).toBe('Create another Identity')
    expect(flattenForSearch().find(item => item.id === 'goal-identity')).toMatchObject({
      label: 'Create another Identity', path: '/dashboard/goals/create-identity',
    })
  })
})
