import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import i18n from '../../i18n'
import { PersonalizationSettings } from '../PersonalizationSettings'
import { useAppStore } from '../../stores/appStore'

vi.mock('../Settings/shared/useAutoSaveConfig', () => ({ useAutoSaveConfig: vi.fn() }))
vi.mock('../../lib/tauri', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../lib/tauri')>()),
  getDefaultDictationPrompt: async (style: string, language: string) =>
    `${style}/${language} prompt`,
}))
afterEach(cleanup)
beforeEach(async () => {
  await i18n.changeLanguage('zh')
  const defaults = structuredClone(useAppStore.getInitialState().config)
  useAppStore.setState({ config: defaults, savedConfig: defaults, configCommit: null })
})

it('saves the global cleanup choice without a second tone or structure form', () => {
  render(<PersonalizationSettings browserPreview={false} />)
  fireEvent.click(screen.getByRole('combobox', { name: '润色' }))
  fireEvent.click(screen.getByRole('option', { name: '轻改' }))
  expect(useAppStore.getState().config.polish_style).toBe('minimal')
  expect(screen.queryByText('表达语气')).toBeNull()
  expect(screen.queryByText('内容结构')).toBeNull()
})

it('retains legacy instructions until the user edits additional preferences', async () => {
  const config = useAppStore.getState().config
  useAppStore.setState({
    config: {
      ...config,
      polish_custom_prompt: 'Keep names.',
      personalization: { ...config.personalization, enabled: true, rules: 'Keep API terms.' },
    },
  })
  render(<PersonalizationSettings browserPreview={false} />)
  fireEvent.click(screen.getByText('附加写作偏好'))
  expect(screen.getByRole('textbox', { name: '附加写作偏好' })).toHaveValue(
    'Keep names.\n\nKeep API terms.',
  )
  fireEvent.change(screen.getByRole('textbox', { name: '附加写作偏好' }), {
    target: { value: 'Keep names and API terms.' },
  })
  expect(useAppStore.getState().config.polish_custom_prompt).toBe('Keep names and API terms.')
  expect(useAppStore.getState().config.personalization.rules).toBe('')
  await waitFor(() =>
    expect(screen.getByRole('textbox', { name: '我的要求' })).toHaveValue('clean/zh prompt'),
  )
})

it('shows the built-in prompt and saves or restores the global dictation override', async () => {
  render(<PersonalizationSettings browserPreview={false} />)
  const editor = screen.getByRole('textbox', { name: '我的要求' })
  await waitFor(() => expect(editor).toHaveValue('clean/zh prompt'))
  fireEvent.change(editor, { target: { value: 'Keep deliberate pauses.' } })
  expect(useAppStore.getState().config.dictation_prompt).toBe('')
  fireEvent.click(screen.getByRole('button', { name: '保存提示词' }))
  expect(useAppStore.getState().config.dictation_prompt).toBe('Keep deliberate pauses.')
  fireEvent.click(screen.getByRole('button', { name: '恢复默认提示词' }))
  expect(useAppStore.getState().config.dictation_prompt).toBe('')
  expect(editor).toHaveValue('clean/zh prompt')
})

it('keeps browser preview changes isolated from actual configuration', () => {
  const original = useAppStore.getState().config
  render(<PersonalizationSettings browserPreview />)
  fireEvent.click(screen.getByRole('combobox', { name: '润色' }))
  fireEvent.click(screen.getByRole('option', { name: '专业表达' }))
  expect(useAppStore.getState().config).toBe(original)
})
