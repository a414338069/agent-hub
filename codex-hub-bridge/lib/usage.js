function toCount(value) {
  const number = Number(value)
  return Number.isFinite(number) && number > 0 ? Math.trunc(number) : 0
}

/**
 * Codex CLI `turn.completed.usage` uses four exact buckets:
 * - input_tokens includes cached_input_tokens, so the billable non-cached input
 *   bucket is `max(0, input_tokens - cached_input_tokens)`;
 * - cached_input_tokens maps to the cache-read bucket;
 * - cache_write_input_tokens is its own bucket;
 * - output_tokens already includes reasoning_output_tokens and must never be
 *   incremented again.
 */
export function bucketsOfCodexUsage(usage) {
  const rawInputTokens = toCount(
    usage?.input_tokens ?? usage?.inputTokens ?? usage?.input,
  )
  const cachedInputTokens = toCount(
    usage?.cached_input_tokens ??
      usage?.cachedInputTokens ??
      usage?.cache_read_input_tokens ??
      usage?.cache_read_tokens,
  )
  const cacheWriteTokens = toCount(
    usage?.cache_write_input_tokens ??
      usage?.cacheWriteInputTokens ??
      usage?.cache_write_tokens,
  )
  const outputTokens = toCount(
    usage?.output_tokens ?? usage?.outputTokens ?? usage?.output,
  )
  return {
    inputTokens: Math.max(0, rawInputTokens - cachedInputTokens),
    outputTokens,
    cacheReadTokens: cachedInputTokens,
    cacheWriteTokens,
    contextTokens: rawInputTokens,
  }
}

export const bucketsOf = bucketsOfCodexUsage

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
 * Exact four-bucket fold keyed by sample id. Re-adding the same key replaces
 * the earlier sample instead of double counting it, so repeated reports are
 * idempotent upserts on the hub ledger.
 */
export class UsageFolder {
  constructor() {
    this.samples = new Map()
  }

  get size() {
    return this.samples.size
  }

  has(key) {
    return this.samples.has(key)
  }

  add({ key, turn, model, usage }) {
    const sampleKey = String(key ?? `seq-${this.samples.size + 1}`)
    const sample = {
      key: sampleKey,
      turn: String(turn ?? sampleKey),
      model: modelName(model) ?? 'unknown',
      buckets: bucketsOfCodexUsage(usage),
    }
    this.samples.set(sampleKey, sample)
    return sample
  }

  rows() {
    const byModel = new Map()
    for (const sample of this.samples.values()) {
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
      aggregate.turns.add(sample.turn)
    }
    const rows = []
    for (const [model, aggregate] of byModel) {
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
    let total = 0
    for (const sample of this.samples.values()) {
      total +=
        sample.buckets.inputTokens +
        sample.buckets.outputTokens +
        sample.buckets.cacheReadTokens +
        sample.buckets.cacheWriteTokens
    }
    return total
  }
}

/**
 * Codex usage reporter. Every `turn.completed` adds one sample keyed by its
 * turn; each report replaces the per-model ledger rows for the bound session
 * with the folded exact totals (idempotent cumulative upsert).
 */
export class CodexUsageReporter {
  constructor({ client, logger = console }) {
    this.client = client
    this.logger = logger
    this.folders = new Map()
  }

  folder(sessionId) {
    let folder = this.folders.get(sessionId)
    if (!folder) {
      folder = new UsageFolder()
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
        harness: 'codex_cli',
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
          `codex-hub-bridge: usage report failed for session ${sessionId} model ${row.model}: ${error?.message ?? error}`,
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
        `codex-hub-bridge: session token update failed for session ${sessionId}: ${error?.message ?? error}`,
      )
      return false
    }
  }

  async record({
    workPackageId,
    initiativeId,
    sessionId,
    model,
    usage,
    turnKey,
    signal,
  }) {
    this.folder(sessionId).add({ key: turnKey, turn: turnKey, model, usage })
    return this.report({ workPackageId, initiativeId, sessionId, signal })
  }

  forget(sessionId) {
    this.folders.delete(sessionId)
  }
}
