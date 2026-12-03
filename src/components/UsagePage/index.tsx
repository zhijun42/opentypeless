import { useEffect, useState } from 'react'
import { ChevronLeft, ChevronRight } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { listen } from '@tauri-apps/api/event'
import { getModelUsage, type ModelUsageDay } from '../../lib/tauri'
import { PageContainer, PageHeader } from '../shared/Page'

type Period = 'day' | 'week' | 'month'
const periods = ['day', 'week', 'month'] as const

function dayKey(date: Date) {
  const pad = (value: number) => String(value).padStart(2, '0')
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`
}

function moveDate(date: Date, days: number) {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate() + days, 12)
}

function periodDays(date: Date, period: Period) {
  if (period === 'day') return [date]
  if (period === 'week') {
    const start = moveDate(date, -((date.getDay() + 6) % 7))
    return Array.from({ length: 7 }, (_, index) => moveDate(start, index))
  }
  const year = date.getFullYear()
  const month = date.getMonth()
  const length = new Date(year, month + 1, 0).getDate()
  return Array.from({ length }, (_, index) => new Date(year, month, index + 1, 12))
}

function total(rows: ModelUsageDay[]) {
  return rows.reduce(
    (sum, row) => ({
      requests: sum.requests + row.requests,
      inputTokens: sum.inputTokens + row.inputTokens,
      outputTokens: sum.outputTokens + row.outputTokens,
      audioMs: sum.audioMs + row.audioMs,
      costNanos: sum.costNanos + row.costNanos,
      unpriced: sum.unpriced + row.unpriced,
    }),
    { requests: 0, inputTokens: 0, outputTokens: 0, audioMs: 0, costNanos: 0, unpriced: 0 },
  )
}

export function UsagePage() {
  const { t, i18n } = useTranslation()
  const [date, setDate] = useState(() => new Date())
  const [period, setPeriod] = useState<Period>('week')
  const [response, setResponse] = useState<{ key: string; rows: ModelUsageDay[] | null } | null>(
    null,
  )
  const days = periodDays(date, period)
  const start = dayKey(days[0])
  const end = dayKey(days[days.length - 1])
  const key = `${start}/${end}`
  const rows = response?.key === key ? response.rows : undefined
  const all = total(rows ?? [])
  const locale = i18n.resolvedLanguage ?? i18n.language ?? 'en'
  const integer = new Intl.NumberFormat(locale)
  const minute = new Intl.NumberFormat(locale, { maximumFractionDigits: 2 })
  const money = new Intl.NumberFormat(locale, {
    style: 'currency',
    currency: 'CNY',
    minimumFractionDigits: 2,
    maximumFractionDigits: 5,
  })
  const rangeFormat = new Intl.DateTimeFormat(locale, { dateStyle: 'medium' })
  const range =
    period === 'month'
      ? new Intl.DateTimeFormat(locale, { month: 'long', year: 'numeric' }).format(date)
      : period === 'day'
        ? rangeFormat.format(date)
        : `${rangeFormat.format(days[0])} – ${rangeFormat.format(days[days.length - 1])}`
  const weekday = new Intl.DateTimeFormat(locale, { weekday: 'short' })
  const offset = period === 'month' ? (days[0].getDay() + 6) % 7 : 0

  useEffect(() => {
    let active = true
    let request = 0
    let unlisten: (() => void) | undefined
    const load = () => {
      const id = ++request
      void getModelUsage(start, end).then(
        (data) => {
          if (active && id === request) setResponse({ key, rows: data })
        },
        () => {
          if (active && id === request) setResponse({ key, rows: null })
        },
      )
    }
    load()
    void listen('model-usage:updated', load)
      .then((dispose) => {
        if (active) unlisten = dispose
        else dispose()
      })
      .catch(() => {})
    return () => {
      active = false
      unlisten?.()
    }
  }, [key, start, end])

  const move = (direction: number) =>
    setDate((current) =>
      period === 'month'
        ? new Date(current.getFullYear(), current.getMonth() + direction, 1, 12)
        : moveDate(current, direction * (period === 'week' ? 7 : 1)),
    )

  return (
    <PageContainer>
      <PageHeader title={t('usage.title')} />
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex items-center gap-2">
          <button
            type="button"
            aria-label={t('usage.previous')}
            onClick={() => move(-1)}
            className="btn-outline grid h-8 w-8 place-items-center"
          >
            <ChevronLeft size={16} />
          </button>
          <span className="min-w-40 text-sm font-medium">{range}</span>
          <button
            type="button"
            aria-label={t('usage.next')}
            onClick={() => move(1)}
            className="btn-outline grid h-8 w-8 place-items-center"
          >
            <ChevronRight size={16} />
          </button>
          <button
            type="button"
            onClick={() => setDate(new Date())}
            className="btn-outline px-2 py-1 text-xs"
          >
            {t('usage.today')}
          </button>
        </div>
        <div className="flex rounded-lg bg-fill-thin p-1">
          {periods.map((name) => (
            <button
              key={name}
              type="button"
              aria-pressed={period === name}
              onClick={() => setPeriod(name)}
              className={`rounded-md px-3 py-1 text-sm ${period === name ? 'bg-bg-primary font-medium text-text-primary' : 'text-text-secondary'}`}
            >
              {t(`usage.${name}`)}
            </button>
          ))}
        </div>
      </div>
      {rows === null ? (
        <p role="alert" className="mt-6 text-sm text-error">
          {t('common.loadFailed')}
        </p>
      ) : rows === undefined ? (
        <p role="status" className="mt-6 text-sm text-text-secondary">
          {t('common.loading')}
        </p>
      ) : (
        <>
          <div className="mt-6 grid grid-cols-1 gap-3 md:grid-cols-3">
            <section className="rounded-xl border border-border-thin bg-fill-thin p-4">
              <h2 className="text-sm font-medium">{t('usage.estimatedCost')}</h2>
              <p className="mt-2 text-2xl font-semibold tabular-nums">
                {money.format(all.costNanos / 1e9)}
              </p>
              <p className="mt-1 text-xs text-text-secondary">
                {t('usage.calls', { value: integer.format(all.requests) })}
              </p>
            </section>
            {(['asr', 'llm'] as const).map((service) => {
              const values = total(rows.filter((row) => row.service === service))
              return (
                <section key={service} className="rounded-xl border border-border-thin p-4">
                  <h2 className="text-sm font-medium">
                    {t(service === 'asr' ? 'usage.speech' : 'usage.polish')}
                  </h2>
                  <p className="mt-2 text-xl font-semibold tabular-nums">
                    {money.format(values.costNanos / 1e9)}
                  </p>
                  {service === 'asr' ? (
                    <p className="mt-1 text-xs text-text-secondary">
                      {t('usage.audio', { value: minute.format(values.audioMs / 60_000) })}
                    </p>
                  ) : (
                    <p className="mt-1 text-xs text-text-secondary">
                      {t('usage.input', { value: integer.format(values.inputTokens) })} ·{' '}
                      {t('usage.output', { value: integer.format(values.outputTokens) })}
                    </p>
                  )}
                </section>
              )
            })}
          </div>
          <p className="mt-3 text-xs text-text-secondary">{t('usage.explanation')}</p>
          {all.unpriced > 0 && (
            <p className="mt-1 text-xs text-text-secondary">
              {t('usage.excluded', { value: integer.format(all.unpriced) })}
            </p>
          )}
          {rows.length === 0 && (
            <p className="mt-4 text-sm text-text-secondary">{t('usage.empty')}</p>
          )}
          {period !== 'day' && (
            <div className="mt-6 grid grid-cols-7 gap-px overflow-hidden rounded-xl border border-border-thin bg-border-thin">
              {Array.from({ length: 7 }, (_, index) => (
                <div
                  key={index}
                  className="bg-fill-thin p-2 text-center text-xs text-text-secondary"
                >
                  {weekday.format(new Date(2026, 0, 5 + index))}
                </div>
              ))}
              {Array.from({ length: offset }, (_, index) => (
                <div key={`blank-${index}`} className="bg-fill-thin" />
              ))}
              {days.map((day) => {
                const values = total(rows.filter((row) => row.day === dayKey(day)))
                return (
                  <button
                    key={dayKey(day)}
                    type="button"
                    aria-label={rangeFormat.format(day)}
                    onClick={() => {
                      setDate(day)
                      setPeriod('day')
                    }}
                    className="flex min-h-[78px] min-w-0 flex-col gap-1 bg-bg-primary p-2 text-left hover:bg-fill-thin"
                  >
                    <span
                      className={`text-sm ${dayKey(day) === dayKey(new Date()) ? 'font-semibold text-accent' : ''}`}
                    >
                      {day.getDate()}
                    </span>
                    {values.requests > 0 && (
                      <>
                        <span className="truncate text-xs font-medium tabular-nums">
                          {money.format(values.costNanos / 1e9)}
                        </span>
                        <span className="truncate text-[10px] text-text-secondary">
                          {t('usage.tokens', {
                            value: integer.format(values.inputTokens + values.outputTokens),
                          })}
                        </span>
                      </>
                    )}
                  </button>
                )
              })}
            </div>
          )}
        </>
      )}
    </PageContainer>
  )
}
