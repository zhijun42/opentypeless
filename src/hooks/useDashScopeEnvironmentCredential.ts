import { useEffect, useState } from 'react'
import { hasDashScopeEnvironmentCredential } from '../lib/tauri'

export function useDashScopeEnvironmentCredential(
  namespace: 'stt' | 'llm',
  provider: string,
  enabled: boolean,
  baseUrl?: string,
) {
  const supportsEnvironment =
    namespace === 'stt' ? provider === 'aliyun-qwen3-asr' : provider === 'qwen'
  const scope =
    enabled && supportsEnvironment ? JSON.stringify([namespace, provider, baseUrl]) : null
  const [status, setStatus] = useState<{ scope: string; available: boolean } | null>(null)

  useEffect(() => {
    if (!scope) return
    let active = true
    void Promise.resolve()
      .then(() => hasDashScopeEnvironmentCredential(namespace, provider, baseUrl))
      .then((available) => {
        if (active) setStatus({ scope, available: available === true })
      })
      .catch(() => {
        if (active) setStatus({ scope, available: false })
      })
    return () => {
      active = false
    }
  }, [scope, namespace, provider, baseUrl])

  return scope === null ? false : status?.scope === scope ? status.available : null
}
