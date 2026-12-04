import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import {
  getTranscriptRevision,
  listRecurringTranscriptRevisions,
  updateTranscriptRevision,
  type RecurringTranscriptRevision,
  type TranscriptRevision,
} from '../../lib/tauri'
import { isMacPlatform, type HistoryEntry } from '../../stores/appStore'
import { Modal } from '../shared/Modal'
import { TranscriptRevisionDiff } from './TranscriptRevisionDiff'

function ComparisonText({ label, text }: { label: string; text: string }) {
  return (
    <div className="min-w-0 flex-1">
      <h3 className="mb-1 text-[13px] font-medium text-text-secondary">{label}</h3>
      <p className="m-0 max-h-48 overflow-auto whitespace-pre-wrap break-words rounded-xl bg-fill-thin p-3 text-[14px]">
        {text || '—'}
      </p>
    </div>
  )
}

export function TranscriptRevisionDialog({
  entry,
  onClose,
}: {
  entry: HistoryEntry
  onClose: () => void
}) {
  const { t } = useTranslation()
  const [revision, setRevision] = useState<TranscriptRevision | null>()
  const [text, setText] = useState('')
  const [editing, setEditing] = useState(false)
  const [confirmingDelete, setConfirmingDelete] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState(false)
  useEffect(() => {
    let current = true
    void getTranscriptRevision(entry.id)
      .then((data) => {
        if (current) setRevision(data)
      })
      .catch(() => {
        if (current) setError(true)
      })
    return () => {
      current = false
    }
  }, [entry.id])

  const update = async (action: Parameters<typeof updateTranscriptRevision>[1]) => {
    setError(false)
    setBusy(true)
    try {
      setRevision(await updateTranscriptRevision(entry.id, action))
      setEditing(false)
      setConfirmingDelete(false)
    } catch {
      setError(true)
    } finally {
      setBusy(false)
    }
  }

  return (
    <Modal title={t('revisions.title')} onClose={onClose} dismissible={!busy} width={680}>
      <div className="flex flex-wrap gap-3">
        <ComparisonText label={t('revisions.raw')} text={entry.raw_text} />
        {!revision && <ComparisonText label={t('revisions.inserted')} text={entry.polished_text} />}
      </div>
      {revision === undefined && !error && <p role="status">{t('common.loading')}</p>}
      {revision?.status === 'pending' && (
        <p className="mb-1 mt-4 text-[13px] text-warning">{t('revisions.pendingDescription')}</p>
      )}
      {revision && (
        <div className="mt-3">
          <TranscriptRevisionDiff before={entry.polished_text} revision={revision} />
          {revision.status !== 'manual' &&
            revision.text !== (revision.segment ?? entry.polished_text) && (
              <details className="mt-3 rounded-xl border border-border-thin px-3.5 py-2.5">
                <summary className="cursor-pointer text-[13px] font-medium text-text-secondary">
                  {t('revisions.fullDraft')}
                </summary>
                <p
                  dir="auto"
                  className="mb-0 mt-2 whitespace-pre-wrap break-words text-[14px] leading-[22px]"
                >
                  {revision.text}
                </p>
              </details>
            )}
        </div>
      )}
      {(revision === null || editing) && (
        <label className="mt-4 block text-[13px] text-text-secondary">
          {t('revisions.manual')}
          {isMacPlatform() && revision === null && (
            <span className="mt-1 block text-text-tertiary">
              {t('revisions.documentShortcutHint', { apps: 'Typora / Notion' })}
            </span>
          )}
          <textarea
            className="mt-1 block min-h-24 w-full resize-y rounded-xl border border-border-thin bg-bg-elevated p-3 text-[14px] text-text-primary"
            placeholder={t('revisions.manualPlaceholder')}
            value={text}
            onChange={(event) => setText(event.target.value)}
            disabled={busy}
            maxLength={20_000}
          />
        </label>
      )}
      {error && (
        <p role="alert" className="mt-3 text-[13px] text-error">
          {t('revisions.error')}
        </p>
      )}
      {confirmingDelete && (
        <p className="mt-3 text-[13px] text-text-secondary">{t('revisions.deleteHint')}</p>
      )}
      <div className="mt-4 flex flex-wrap justify-end gap-2">
        {confirmingDelete ? (
          <>
            <button
              type="button"
              className="btn-outline px-3 py-2"
              disabled={busy}
              onClick={() => setConfirmingDelete(false)}
            >
              {t('common.cancel')}
            </button>
            <button
              type="button"
              className="btn-outline px-3 py-2 text-error"
              disabled={busy}
              onClick={() => void update({ action: 'delete' })}
            >
              {t('revisions.delete')}
            </button>
          </>
        ) : revision === null || editing ? (
          <button
            type="button"
            className="btn-outline px-3 py-2"
            disabled={busy || !text.trim()}
            onClick={() => void update({ action: 'save', text })}
          >
            {t('revisions.save')}
          </button>
        ) : revision ? (
          <>
            <button
              type="button"
              className="btn-outline px-3 py-2"
              onClick={() => setConfirmingDelete(true)}
              disabled={busy}
            >
              {t('revisions.delete')}
            </button>
            <button
              type="button"
              className="btn-outline px-3 py-2"
              disabled={busy}
              onClick={() => {
                setText(revision.segment ?? '')
                setEditing(true)
              }}
            >
              {t('revisions.enterFragment')}
            </button>
            {revision.status === 'pending' && (
              <button
                type="button"
                className="btn-outline px-3 py-2"
                disabled={busy}
                onClick={() => void update({ action: 'confirm' })}
              >
                {t('revisions.confirmSubmitted')}
              </button>
            )}
          </>
        ) : null}
      </div>
    </Modal>
  )
}

export function RecurringRevisionsDialog({ onClose }: { onClose: () => void }) {
  const { t } = useTranslation()
  const [items, setItems] = useState<RecurringTranscriptRevision[]>()
  const [error, setError] = useState(false)
  useEffect(() => {
    let current = true
    void listRecurringTranscriptRevisions()
      .then((result) => {
        if (current) setItems(result)
      })
      .catch(() => {
        if (current) setError(true)
      })
    return () => {
      current = false
    }
  }, [])
  return (
    <Modal title={t('revisions.recurring')} onClose={onClose} width={560}>
      {error ? (
        <p role="alert">{t('revisions.error')}</p>
      ) : !items ? (
        <p role="status">{t('common.loading')}</p>
      ) : (
        <>
          <p className="mb-3 text-[13px] text-text-secondary">
            {t('revisions.recurringDescription')}
          </p>
          {items.length === 0 ? (
            <p>{t('revisions.noRecurring')}</p>
          ) : (
            <ul className="max-h-80 divide-y divide-border-thin overflow-auto rounded-xl border border-border-thin">
              {items.map((item) => (
                <li
                  key={JSON.stringify([item.before, item.after])}
                  className="flex justify-between gap-3 px-3 py-2 text-[14px]"
                >
                  <span className="min-w-0 break-words">
                    {item.before} → {item.after}
                  </span>
                  <span className="shrink-0 tabular-nums text-text-secondary">
                    {t('revisions.occurrences', { count: item.count })}
                  </span>
                </li>
              ))}
            </ul>
          )}
        </>
      )}
    </Modal>
  )
}
