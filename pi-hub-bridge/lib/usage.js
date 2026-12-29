function toCount(value) {
  const number = Number(value)
  return Number.isFinite(number) && number > 0 ? Math.trunc(number) : 0
}

/**
 * Fold one Pi Usage record into exact four buckets. Pi reports camelCase
 * (`input`, `output`, `cacheRead`, `cacheWrite`); snake_case is accepted for
 * fixtures and API compatibility. `reasoning` is already included in `output`
 * and must never be added again; `cacheWrite1h` is a subset of `cacheWrite`.
 */
export function bucketsOf(usage) {
  return {
    inputTokens: toCount(usage?.input ?? usage?.inputTokens ?? usage?.input_tokens),
    outputTokens: toCount(usage?.output ?? usage?.outputTokens ?? usage?.output_tokens),
    cacheReadTokens: toCount(
      usage?.cacheRead ?? usage?.cacheReadTokens ?? usage?.cache_read_tokens,
    ),
    cacheWriteTokens: toCount(
      usage?.cacheWrite ?? usage?.cacheWriteTokens ?? usage?.cache_write_tokens,
    ),
  }
}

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
      buckets: bucketsOf(usage),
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
        sample.buckets.inputTokens +
          sample.buckets.cacheReadTokens +
          sample.buckets.cacheWriteTokens,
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
 * Extension-side usage reporter. Every turn_end replaces the per-model ledger
 * rows for the bound session with the folded exact totals.
 */
export class PiUsageReporter {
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

  totalTokens(sessionId) {
    return this.folders.get(sessionId)?.totalTokens() ?? 0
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
    const wpId = Number(workPackageId)
    const initId = Number(initiativeId)
    if (!Number.isSafeInteger(wpId) || wpId <= 0) return []
    if (!Number.isSafeInteger(initId) || initId <= 0) return []
    if (typeof sessionId !== 'string' || sessionId.trim() === '') return []
    if (signal?.aborted) return []
    const folder = this.folder(sessionId)
    folder.add({ key: turnKey, turn: turnKey, model, usage })
    const rows = folder.rows()
    if (rows.length === 0) return []
    const reported = []
    for (const row of rows) {
      if (signal?.aborted) break
      const payload = {
        initiative_id: initId,
        work_package_id: wpId,
        seat: 'lead',
        session_id: sessionId,
        harness: 'pi_agent',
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
          `pi-hub-bridge: usage report failed for session ${sessionId} model ${row.model}: ${error?.message ?? error}`,
        )
      }
    }
    return reported
  }

  forget(sessionId) {
    this.folders.delete(sessionId)
  }
}
