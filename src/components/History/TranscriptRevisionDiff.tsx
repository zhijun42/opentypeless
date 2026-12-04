/// <reference lib="es2022.intl" />

import { useMemo, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { diffArrays } from 'diff'
import type { TranscriptRevision } from '../../lib/tauri'

type Change = { kind: 'equal' | 'removed' | 'added'; text: string }

const wordSegmenter =
  typeof Intl.Segmenter === 'function'
    ? new Intl.Segmenter(undefined, { granularity: 'word' })
    : null

function tokenize(text: string) {
  if (wordSegmenter) return Array.from(wordSegmenter.segment(text), ({ segment }) => segment)
  return text.match(/[\p{Script=Latin}\p{Script=Cyrillic}\p{Number}\p{Mark}_]+|\r\n|./gsu) ?? []
}

function textChanges(before: string, after: string): Change[] {
  const oldTokens = tokenize(before)
  const newTokens = tokenize(after)
  const changes = diffArrays(oldTokens, newTokens, { maxEditLength: 256, timeout: 15 })
  if (changes) {
    return changes.map(({ added, removed, value }) => ({
      kind: added ? 'added' : removed ? 'removed' : 'equal',
      text: value.join(''),
    }))
  }

  const shortest = Math.min(oldTokens.length, newTokens.length)
  let start = 0
  while (start < shortest && oldTokens[start] === newTokens[start]) start++
  let end = 0
  while (
    start + end < shortest &&
    oldTokens[oldTokens.length - end - 1] === newTokens[newTokens.length - end - 1]
  )
    end++
  return [
    { kind: 'equal', text: oldTokens.slice(0, start).join('') },
    { kind: 'removed', text: oldTokens.slice(start, oldTokens.length - end).join('') },
    { kind: 'added', text: newTokens.slice(start, newTokens.length - end).join('') },
    { kind: 'equal', text: oldTokens.slice(oldTokens.length - end).join('') },
  ]
}

function DiffText({ changes, side }: { changes: Change[]; side: 'removed' | 'added' }) {
  return changes.map(({ kind, text }, index) => {
    if (!text || (kind !== 'equal' && kind !== side)) return null
    if (kind === 'removed') {
      return (
        <del
          key={index}
          className="rounded-sm bg-error/12 line-through decoration-error decoration-2"
        >
          {text}
        </del>
      )
    }
    if (kind === 'added') {
      return (
        <ins
          key={index}
          className="rounded-sm bg-success/15 underline decoration-success decoration-2 underline-offset-2"
        >
          {text}
        </ins>
      )
    }
    return <span key={index}>{text}</span>
  })
}

function DiffSide({
  label,
  children,
  footer,
}: {
  label: ReactNode
  children: ReactNode
  footer?: ReactNode
}) {
  return (
    <div className="min-w-0 px-3.5 py-2.5">
      <div className="mb-1 text-[12px] font-medium text-text-secondary">{label}</div>
      <p dir="auto" className="m-0 whitespace-pre-wrap break-words text-[14px] leading-[22px]">
        {children}
      </p>
      {footer && <div className="mt-1.5 text-[12px] text-text-secondary">{footer}</div>}
    </div>
  )
}

export function TranscriptRevisionDiff({
  before,
  revision,
  onOpenDetails,
}: {
  before: string
  revision: TranscriptRevision
  onOpenDetails?: () => void
}) {
  const { t } = useTranslation()
  const fragment =
    revision.segment ??
    (revision.status === 'manual' || revision.text === before ? revision.text : null)
  const sameAsOutput = fragment === before
  const changes = useMemo(
    () => (fragment === null || sameAsOutput ? null : textChanges(before, fragment)),
    [before, fragment, sameAsOutput],
  )
  const label = sameAsOutput
    ? t(revision.status === 'pending' ? 'revisions.pendingSameAsOutput' : 'revisions.sameAsOutput')
    : t(`revisions.${revision.status}`)
  const statusLabel = onOpenDetails ? (
    <button
      type="button"
      className="cursor-pointer border-none bg-transparent p-0 text-inherit underline-offset-2 hover:underline"
      onClick={onOpenDetails}
    >
      {label}
    </button>
  ) : (
    label
  )
  return (
    <div className="max-h-[32rem] divide-y divide-border-thin overflow-y-auto rounded-xl border border-border-thin bg-bg-elevated">
      <DiffSide label={t('revisions.inserted')} footer={sameAsOutput ? statusLabel : undefined}>
        {changes ? <DiffText changes={changes} side="removed" /> : before}
      </DiffSide>
      {!sameAsOutput && (
        <DiffSide label={statusLabel}>
          {changes ? (
            fragment === '' ? (
              '—'
            ) : (
              <DiffText changes={changes} side="added" />
            )
          ) : (
            <span className="text-text-tertiary">{t('revisions.fragmentUnavailable')}</span>
          )}
        </DiffSide>
      )}
    </div>
  )
}
