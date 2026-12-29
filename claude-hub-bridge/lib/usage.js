function toCount(value) {
  const number = Number(value)
  return Number.isFinite(number) && number > 0 ? Math.trunc(number) : 0
}

/**
 * Claude Code `result.modelUsage` / `result.usage` exact four buckets:
 * - inputTokens is the non-cached prompt input (Anthropic `input_tokens`
 *   excludes cache reads/writes, unlike Codex; never subtract cache here);
 * - outputTokens already includes thinkingTokens, so thinking tokens are never
 *   added again;
 * - cacheReadInputTokens is the cache-read bucket;
 * - cacheCreationInputTokens is the cache-write bucket.
 * `contextTokens` is the full prompt size (input + cache read + cache write)
 * used for `context_peak_tokens`.
 */
export function bucketsOfClaudeUsage(usage) {
  const inputTokens = toCount(
    usage?.inputTokens ?? usage?.input_tokens ?? usage?.input,
  )
  const outputTokens = toCount(
    usage?.outputTokens ?? usage?.output_tokens ?? usage?.output,
  )
  const cacheReadTokens = toCount(
    usage?.cacheReadInputTokens ??
      usage?.cache_read_input_tokens ??
      usage?.cache_read_tokens ??
      usage?.cacheReadTokens,
  )
  const cacheWriteTokens = toCount(
    usage?.cacheCreationInputTokens ??
      usage?.cache_creation_input_tokens ??
      usage?.cache_write_tokens ??
      usage?.cacheCreationTokens,
  )
  return {
    inputTokens,
    outputTokens,
    cacheReadTokens,
    cacheWriteTokens,
    contextTokens: inputTokens + cacheReadTokens + cacheWriteTokens,
  }
}

export const bucketsOf = bucketsOfClaudeUsage

export function modelName(value) {
  if (typeof value !== 'string' || value.trim() === '') return null
  return value.trim()
}

export function formatModel(provider, model) {
  const modelId = modelName(model)
  if (modelId === null) return null
  const providerId = modelName(provider)
  if (providerId === null || modelId.includes('/')) return modelId
  return `${providerId}/${modelId}`
}

function emptyAggregate() {
  return {
    input_tokens: 0,
    output_tokens: 0,
    cache_read_tokens: 0,
    cache_write_tokens: 0,
    context_peak_tokens: 0,
    turns: new Set(),
  }
}

/**
 * Claude usage folder with two mutually exclusive modes:
 *
 * - Exact mode: Claude Code's `result.modelUsage` is already cumulative across
 *   `--resume` for the same CLI session. Every result replaces the per-model
 *   snapshot with the latest cumulative totals, so repeated reports stay
 *   idempotent and resumes never double count.
 * - Fallback mode: when `modelUsage` is missing, `result.usage` reports one
 *   invocation's usage; samples are accumulated per turn key.
 *
 * Once an exact snapshot has been seen for a session it always wins: a later
 * result without `modelUsage` is ignored instead of re-adding already covered
 * tokens, and an exact snapshot that arrives after fallback samples supersedes
 * them because it covers the whole session.
 */
export class ClaudeUsageFolder {
  constructor() {
    this.exact = new Map()
    this.exactTurns = new Map()
    this.peaks = new Map()
    this.fallback = new Map()
  }

  get mode() {
    if (this.exact.size > 0) return 'exact'
    if (this.fallback.size > 0) return 'fallback'
    return 'none'
  }

  addExact(modelUsage) {
    if (!modelUsage || typeof modelUsage !== 'object' || Array.isArray(modelUsage)) return false
    let added = false
    for (const [rawModel, usage] of Object.entries(modelUsage)) {
      if (!usage || typeof usage !== 'object' || Array.isArray(usage)) continue
      const model = modelName(rawModel) ?? 'unknown'
      const buckets = bucketsOfClaudeUsage(usage)
      this.exact.set(model, buckets)
      const previousPeak = this.peaks.get(model) ?? 0
      this.peaks.set(model, Math.max(previousPeak, buckets.contextTokens))
      this.exactTurns.set(model, (this.exactTurns.get(model) ?? 0) + 1)
      added = true
    }
    return added
  }

  addFallback({ key, model, usage }) {
    if (this.exact.size > 0) return false
    const sampleKey = String(key ?? `seq-${this.fallback.size + 1}`)
    this.fallback.set(sampleKey, {
      key: sampleKey,
      model: modelName(model) ?? 'unknown',
      buckets: bucketsOfClaudeUsage(usage),
    })
    return true
  }

  #fallbackRows() {
    const byModel = new Map()
    for (const sample of this.fallback.values()) {
      let aggregate = byModel.get(sample.model)
      if (!aggregate) {
        aggregate = emptyAggregate()
        byModel.set(sample.model, aggregate)
      }
      aggregate.input_tokens += sample.buckets.inputTokens
      aggregate.output_tokens += sample.buckets.outputTokens
      aggregate.cache_read_tokens += sample.buckets.cacheReadTokens
      aggregate.cache_write_tokens += sample.buckets.cacheWriteTokens
      aggregate.context_peak_tokens = Math.max(
        aggregate.context_peak_tokens,
        sample.buckets.contextTokens,
      )
      aggregate.turns.add(sample.key)
    }
    return byModel
  }

  rows() {
    const rows = []
    if (this.exact.size > 0) {
      for (const [model, buckets] of this.exact) {
        const total =
          buckets.inputTokens +
          buckets.outputTokens +
          buckets.cacheReadTokens +
          buckets.cacheWriteTokens
        if (total === 0) continue
        rows.push({
          model,
          input_tokens: buckets.inputTokens,
          output_tokens: buckets.outputTokens,
          cache_read_tokens: buckets.cacheReadTokens,
          cache_write_tokens: buckets.cacheWriteTokens,
          context_peak_tokens: this.peaks.get(model) ?? buckets.contextTokens,
          turns_count: this.exactTurns.get(model) ?? 1,
        })
      }
      return rows
    }
    for (const [model, aggregate] of this.#fallbackRows()) {
      const total =
        aggregate.input_tokens +
        aggregate.output_tokens +
        aggregate.cache_read_tokens +
        aggregate.cache_write_tokens
      if (total === 0) continue
      rows.push({
        model,
        input_tokens: aggregate.input_tokens,
        output_tokens: aggregate.output_tokens,
        cache_read_tokens: aggregate.cache_read_tokens,
        cache_write_tokens: aggregate.cache_write_tokens,
        context_peak_tokens: aggregate.context_peak_tokens,
        turns_count: aggregate.turns.size,
      })
    }
    return rows
  }

  totalTokens() {
    if (this.exact.size > 0) {
      let total = 0
      for (const buckets of this.exact.values()) {
        total +=
          buckets.inputTokens +
          buckets.outputTokens +
          buckets.cacheReadTokens +
          buckets.cacheWriteTokens
      }
      return total
    }
    let total = 0
    for (const sample of this.fallback.values()) {
      total +=
        sample.buckets.inputTokens +
        sample.buckets.outputTokens +
        sample.buckets.cacheReadTokens +
        sample.buckets.cacheWriteTokens
    }
    return total
  }
}

export const UsageFolder = ClaudeUsageFolder

/**
 * Claude Code usage reporter. Every `result` event folds its exact cumulative
 * `modelUsage` (or accumulated `result.usage` fallback) into the ledger rows
 * for the bound Hub session and reports them as an idempotent cumulative
 * upsert with `harness: "claude_code"`, `seat: "lead"`,
 * `source: "exact_events"`.
 */
export class ClaudeUsageReporter {
  constructor({ client, logger = console }) {
    this.client = client
    this.logger = logger
    this.folders = new Map()
  }

  folder(sessionId) {
    let folder = this.folders.get(sessionId)
    if (!folder) {
      folder = new ClaudeUsageFolder()
      this.folders.set(sessionId, folder)
    }
    return folder
  }

  rows(sessionId) {
    return this.folders.get(sessionId)?.rows() ?? []
  }

  totalTokens(sessionId) {
    return this.folders.get(sessionId)?.totalTokens() ?? 0
  }

  async report({ workPackageId, initiativeId, sessionId, signal }) {
    const wpId = Number(workPackageId)
    const initId = Number(initiativeId)
    if (!Number.isSafeInteger(wpId) || wpId <= 0) return []
    if (!Number.isSafeInteger(initId) || initId <= 0) return []
    if (typeof sessionId !== 'string' || sessionId.trim() === '') return []
    if (signal?.aborted) return []
    const rows = this.rows(sessionId)
    if (rows.length === 0) return []
    const reported = []
    for (const row of rows) {
      if (signal?.aborted) break
      const payload = {
        initiative_id: initId,
        work_package_id: wpId,
        seat: 'lead',
        session_id: sessionId,
        harness: 'claude_code',
        model: row.model,
        input_tokens: row.input_tokens,
        output_tokens: row.output_tokens,
        cache_read_tokens: row.cache_read_tokens,
        cache_write_tokens: row.cache_write_tokens,
        context_peak_tokens: row.context_peak_tokens,
        turns_count: row.turns_count,
        source: 'exact_events',
      }
      try {
        const result = await this.client.post('/api/usage/report', payload, { signal })
        reported.push(result ?? payload)
      } catch (error) {
        if (signal?.aborted) return reported
        this.logger?.warn?.(
          `claude-hub-bridge: usage report failed for session ${sessionId} model ${row.model}: ${error?.message ?? error}`,
        )
      }
    }
    return reported
  }

  async syncSessionToken({ workPackageId, sessionId, tokenUsed, signal }) {
    const wpId = Number(workPackageId)
    if (!Number.isSafeInteger(wpId) || wpId <= 0) return false
    if (typeof sessionId !== 'string' || sessionId.trim() === '') return false
    if (signal?.aborted) return false
    try {
      await this.client.post(
        `/api/work-packages/${wpId}/sessions`,
        { action: 'update_usage', session_id: sessionId, token_used: tokenUsed },
        { signal },
      )
      return true
    } catch (error) {
      if (error?.status === 404 || error?.status === 409) return false
      if (signal?.aborted) return false
      this.logger?.warn?.(
        `claude-hub-bridge: session token update failed for session ${sessionId}: ${error?.message ?? error}`,
      )
      return false
    }
  }

  forget(sessionId) {
    this.folders.delete(sessionId)
  }
}
