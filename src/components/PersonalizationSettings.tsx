import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { ChevronDown } from 'lucide-react'
import { useAppStore, type AppConfig } from '../stores/appStore'
import { getDefaultDictationPrompt } from '../lib/tauri'
import { SettingsRow } from './Settings/shared/SettingsRow'
import { Select } from './shared/Select'
import { PersonalizationAdvanced } from './PersonalizationAdvanced'
import { Toggle } from './Settings/shared/Toggle'
import { useAutoSaveConfig } from './Settings/shared/useAutoSaveConfig'

export function PersonalizationSettings({
  browserPreview,
  onContextAdaptationChange,
}: {
  browserPreview: boolean
  onContextAdaptationChange?: (enabled: boolean) => void
}) {
  const { i18n } = useTranslation()
  const chinese = i18n.language.startsWith('zh')
  const stored = useAppStore((state) => state.config)
  const updateConfig = useAppStore((state) => state.updateConfig)
  const setSavedConfig = useAppStore((state) => state.setSavedConfig)
  const [preview, setPreview] = useState<AppConfig>({
    ...stored,
    polish_enabled: true,
    polish_style: 'minimal',
    context_adaptation_enabled: true,
  })
  const [rulesOpen, setRulesOpen] = useState(!browserPreview)
  const [promptLanguage, setPromptLanguage] = useState(chinese ? 'zh' : '')
  const [loadedPrompt, setLoadedPrompt] = useState<{ key: string; text: string } | null>(null)
  const [failedPromptKey, setFailedPromptKey] = useState<string | null>(null)
  const [promptDraft, setPromptDraft] = useState<string | null>(null)
  const config = browserPreview ? preview : stored
  const promptKey = `${config.polish_style}:${promptLanguage}`
  const defaultPrompt = loadedPrompt?.key === promptKey ? loadedPrompt.text : ''
  const rules = [
    config.polish_custom_prompt.trim(),
    config.personalization.enabled ? config.personalization.rules.trim() : '',
  ]
    .filter(Boolean)
    .join('\n\n')
  const change = (patch: Partial<AppConfig>) => {
    if (browserPreview) setPreview((previous) => ({ ...previous, ...patch }))
    else updateConfig(patch)
  }
  useEffect(() => {
    if (!browserPreview && useAppStore.getState().savedConfig === null) {
      setSavedConfig(useAppStore.getState().config)
    }
  }, [browserPreview, setSavedConfig])
  useEffect(() => {
    if (browserPreview || !rulesOpen) return
    let current = true
    void getDefaultDictationPrompt(config.polish_style, promptLanguage).then(
      (prompt) => {
        if (current) {
          setLoadedPrompt({ key: promptKey, text: prompt })
          setFailedPromptKey(null)
        }
      },
      () => {
        if (current) setFailedPromptKey(promptKey)
      },
    )
    return () => {
      current = false
    }
  }, [browserPreview, config.polish_style, promptKey, promptLanguage, rulesOpen])
  const editorValue = promptDraft ?? (config.dictation_prompt || defaultPrompt)
  const promptChanged =
    promptDraft !== null && promptDraft.trim() !== (config.dictation_prompt || defaultPrompt)
  const value = config.polish_enabled ? config.polish_style : 'off'
  const options = [
    { value: 'off', label: chinese ? '关闭' : 'Off' },
    { value: 'minimal', label: chinese ? '轻改' : 'Light cleanup' },
    { value: 'clean', label: chinese ? '整理' : 'Organize' },
    { value: 'structured', label: chinese ? '结构化' : 'Structured' },
    { value: 'professional', label: chinese ? '专业表达' : 'Professional' },
    { value: 'custom', label: chinese ? '自定义' : 'Custom' },
  ]
  if (!options.some((option) => option.value === value)) {
    options.push({ value, label: chinese ? '已有自定义风格' : 'Saved style' })
  }
  return (
    <>
      {!browserPreview && <PersonalizationAutoSave />}
      <section
        aria-label={chinese ? '文字表达' : 'Writing preferences'}
        className="surface-muted mb-6 divide-y divide-border-thin px-5"
      >
        <SettingsRow
          title={chinese ? '润色' : 'Cleanup'}
          description={
            chinese
              ? '轻改保留原话，整理让表达更顺畅。'
              : 'Light cleanup preserves your wording. Organize improves readability.'
          }
        >
          <Select
            aria-label={chinese ? '润色' : 'Cleanup'}
            options={options}
            value={value}
            onChange={(next) => {
              if (next === 'custom') setRulesOpen(true)
              change(
                next === 'off'
                  ? { polish_enabled: false }
                  : { polish_enabled: true, polish_style: next as AppConfig['polish_style'] },
              )
            }}
          />
        </SettingsRow>
        <SettingsRow
          title={chinese ? '按场景调整' : 'Adapt to the app'}
          description={
            chinese
              ? '聊天、邮件等使用合适的表达方式。'
              : 'Use the appropriate presentation for chats, email and other apps.'
          }
        >
          <div className="flex justify-end">
            <Toggle
              checked={config.context_adaptation_enabled}
              disabled={!config.polish_enabled}
              ariaLabel={chinese ? '按场景调整' : 'Adapt to the app'}
              onChange={(enabled) => {
                change({ context_adaptation_enabled: enabled })
                onContextAdaptationChange?.(enabled)
              }}
            />
          </div>
        </SettingsRow>
        <button
          type="button"
          aria-expanded={rulesOpen}
          onClick={() => setRulesOpen(!rulesOpen)}
          className="flex min-h-14 w-full cursor-pointer items-center justify-between py-4 text-left text-[14px] text-text-primary hover:text-accent"
        >
          <span>
            {chinese ? '我的要求' : 'My instructions'}
            <span className="ml-2 text-[12px] text-text-tertiary">
              {config.dictation_prompt
                ? chinese
                  ? '自定义提示词'
                  : 'Custom prompt'
                : chinese
                  ? '默认提示词'
                  : 'Default prompt'}
            </span>
          </span>
          <ChevronDown size={15} className={rulesOpen ? 'rotate-180' : ''} />
        </button>
        {rulesOpen && (
          <div className="pb-4">
            <div className="mb-3 flex flex-wrap items-center justify-between gap-3">
              <p className="text-[13px] text-text-secondary">
                {chinese
                  ? '修改并保存后，所有应用的普通听写都使用这份提示词。'
                  : 'Save your changes to use this prompt for dictation in every app.'}
              </p>
              {!config.dictation_prompt && !browserPreview && (
                <Select
                  aria-label={chinese ? '默认提示词语言' : 'Default prompt language'}
                  value={promptLanguage}
                  disabled={promptDraft !== null}
                  options={[
                    { value: '', label: chinese ? '通用' : 'General' },
                    { value: 'zh', label: '中文' },
                    { value: 'ja', label: '日本語' },
                    { value: 'ko', label: '한국어' },
                  ]}
                  onChange={setPromptLanguage}
                />
              )}
            </div>
            <textarea
              aria-label={chinese ? '我的要求' : 'My instructions'}
              value={editorValue}
              disabled={
                !config.polish_enabled || (!browserPreview && !editorValue && promptDraft === null)
              }
              maxLength={12000}
              rows={12}
              onChange={(event) => setPromptDraft(event.target.value)}
              placeholder={
                browserPreview
                  ? chinese
                    ? '在桌面应用中查看默认提示词。'
                    : 'View the default prompt in the desktop app.'
                  : failedPromptKey === promptKey
                    ? chinese
                      ? '无法加载默认提示词。'
                      : 'Could not load the default prompt.'
                    : chinese
                      ? '正在加载默认提示词…'
                      : 'Loading default prompt…'
              }
              className="field-control w-full resize-y"
              spellCheck={false}
            />
            <div className="mt-3 flex flex-wrap justify-end gap-2">
              <button
                type="button"
                className="btn-ghost min-h-8 px-3"
                disabled={!config.dictation_prompt && promptDraft === null}
                onClick={() => {
                  setPromptDraft(null)
                  change({ dictation_prompt: '' })
                }}
              >
                {chinese ? '恢复默认提示词' : 'Restore default prompt'}
              </button>
              <button
                type="button"
                className="btn-primary min-h-8 px-3"
                disabled={!config.polish_enabled || !promptChanged || !promptDraft?.trim()}
                onClick={() => {
                  if (promptDraft?.trim()) {
                    change({ dictation_prompt: promptDraft.trim() })
                    setPromptDraft(null)
                  }
                }}
              >
                {chinese ? '保存提示词' : 'Save prompt'}
              </button>
            </div>
            {!config.dictation_prompt && (
              <details className="mt-4">
                <summary className="cursor-pointer text-[13px] text-text-secondary">
                  {chinese ? '附加写作偏好' : 'Additional writing preferences'}
                </summary>
                <textarea
                  aria-label={chinese ? '附加写作偏好' : 'Additional writing preferences'}
                  value={rules}
                  disabled={!config.polish_enabled}
                  maxLength={2000}
                  rows={3}
                  onChange={(event) =>
                    change({
                      polish_custom_prompt: event.target.value,
                      personalization: {
                        ...config.personalization,
                        rules: '',
                      },
                    })
                  }
                  placeholder={
                    chinese
                      ? '例如：保留口语，不加客套话，技术术语用英文。'
                      : 'For example: keep a conversational tone, avoid pleasantries and preserve technical terms.'
                  }
                  className="field-control mt-2 w-full resize-y"
                />
              </details>
            )}
          </div>
        )}
      </section>
      <PersonalizationAdvanced config={config} onChange={change} />
    </>
  )
}

function PersonalizationAutoSave() {
  useAutoSaveConfig()
  return null
}
