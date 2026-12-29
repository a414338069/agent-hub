function toCount(value) {
  const number = Number(value)
  return Number.isFinite(number) && number > 0 ? Math.trunc(number) : 0
}

function bucketsOf(usage) {
  return {
    inputTokens: toCount(usage?.inputTokens ?? usage?.input_tokens),
    outputTokens: toCount(usage?.outputTokens ?? usage?.output_tokens),
    cacheReadTokens: toCount(usage?.cacheReadTokens ?? usage?.cache_read_tokens),
    cacheWriteTokens: toCount(usage?.cacheWriteTokens ?? usage?.cache_write_tokens),
  }
}

function modelName(model) {
  if (typeof model !== 'string' || model.trim() === '') return null
  return model.trim()
}

function routeFromEvent(event) {
  const source = event?.data?.message?.source
  if (source && typeof source === 'object') {
    const route = modelName(source.model)
    if (route !== null) return route
  }
  const config = event?.data?.header?.config
  if (config && typeof config === 'object') {
    const route = modelName(config.model)
    if (route !== null) return route
  }
  const direct = modelName(event?.data?.model)
  if (direct !== null) return direct
  return null
}

function sampleOf(event) {
  if (event?.type === 'assistant/chunk' && event.data?.chunk?.type === 'usage') {
    return {
      usage: event.data.chunk.usage,
      turn: event.data.turn,
      step: event.data.step,
      kind: 'chunk',
    }
  }
  if (event?.type === 'assistant/message' && event.data?.usage !== undefined) {
    return {
      usage: event.data.usage,
      turn: event.data.turn,
      step: event.data.step,
      kind: 'message',
    }
  }
  return null
}

function sampleKey(event, sample) {
  const turn = sample.turn
  const step = sample.step
  if (
    (typeof turn === 'number' || typeof turn === 'string') &&
    (typeof step === 'number' || typeof step === 'string')
  ) {
    return `${turn}:${step}`
  }
  return `seq:${event?.seq ?? 'unknown'}`
}

/**
 * Exact four-bucket token fold over DSH live session events.
 *
 * Usage rides `assistant/chunk` (`data.chunk.type === 'usage'`) and
 * `assistant/message` (`data.usage`). Both can report the same (turn, step);
 * keeping one sample per key and re-aggregating from that map makes a later
 * report REPLACE the earlier sample instead of double counting it, including
 * replacements that arrive in a later snapshot slice.
 *
 * Reporting is an idempotent upsert on the hub keyed by
 * (initiative, work_package, seat, session, model); every turn/end and
 * hub_submit boundary replaces the server row with the folded exact totals.
 */
export class UsageReporter {
  constructor({ client, sessions, logger = console }) {
    this.client = client
    this.sessions = sessions
    this.logger = logger
    this.states = new Map()
  }

  #state(sessionId) {
    let state = this.states.get(sessionId)
    if (!state) {
      state = { consumed: 0, samples: new Map(), currentRoute: null }
      this.states.set(sessionId, state)
    }
    return state
  }

  #ingest(state, events) {
    for (const event of events) {
      if (!event || typeof event !== 'object') continue
      if (event.type === 'request/header' || event.type === 'assistant/message') {
        const route = routeFromEvent(event)
        if (route !== null) state.currentRoute = route
      }
      const sample = sampleOf(event)
      if (!sample) continue
      const key = sampleKey(event, sample)
      const previous = state.samples.get(key)
      const model =
        routeFromEvent(event) ??
        previous?.model ??
        state.currentRoute ??
        'unknown'
      const buckets = bucketsOf(sample.usage)
      state.samples.set(key, {
        key,
        turn:
          typeof sample.turn === 'number' || typeof sample.turn === 'string'
            ? String(sample.turn)
            : key,
        model,
        buckets,
      })
    }
  }

  #aggregate(state) {
    const byModel = new Map()
    for (const sample of state.samples.values()) {
      let aggregate = byModel.get(sample.model)
      if (!aggregate) {
        aggregate = {
          input_tokens: 0,
          output_tokens: 0,
          cache_read_tokens: 0,
          cache_write_tokens: 0,
          context_peak_tokens: 0,
          turns: new Set(),
        }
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

  /**
   * Fold newly appended events and report every model row for this session.
   * Best effort: a failed snapshot or report is logged and never breaks the
   * turn/submit boundary that triggered it.
   */
  async reportBoundary({
    workPackage,
    sessionId,
    session,
    agent,
    boundary,
    signal,
  }) {
    if (!workPackage || !sessionId) return []
    const initiativeId = Number(workPackage.initiative_id)
    const workPackageId = Number(workPackage.id)
    if (!Number.isSafeInteger(initiativeId) || initiativeId <= 0) return []
    if (!Number.isSafeInteger(workPackageId) || workPackageId <= 0) return []
    if (signal?.aborted) return []

    const state = this.#state(sessionId)
    const sessionObject =
      session ?? this.sessions.getSession?.(sessionId, agent) ?? undefined
    if (sessionObject && typeof sessionObject.snapshotEvents === 'function') {
      const count = Number(sessionObject.seq)
      const hasCount = Number.isSafeInteger(count) && count >= 0
      try {
        if (hasCount && count < state.consumed) {
          // DSH rebuilt a compressed/shortened in-memory log: positional
          // cursors from the old log are meaningless, refold from scratch.
          state.samples.clear()
          state.currentRoute = null
          state.consumed = 0
        }
        if (!hasCount || count > state.consumed) {
          const events = sessionObject.snapshotEvents(state.consumed)
          if (Array.isArray(events) && events.length > 0) {
            this.#ingest(state, events)
            state.consumed = hasCount ? count : state.consumed + events.length
          } else if (hasCount && count > state.consumed) {
            // A count-only advance with an empty slice cannot carry usage;
            // leave the cursor in place so a later snapshot can still read it.
          }
        }
      } catch (error) {
        this.logger?.warn?.(
          `agent-hub: usage snapshot failed for session ${sessionId}: ${error?.message ?? error}`,
        )
      }
    }

    const rows = this.#aggregate(state)
    if (rows.length === 0) return []
    const reported = []
    for (const row of rows) {
      if (signal?.aborted) break
      const payload = {
        initiative_id: initiativeId,
        work_package_id: workPackageId,
        seat: 'lead',
        session_id: sessionId,
        harness: 'dsh_desktop',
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
          `agent-hub: usage report (${boundary ?? 'unknown'} boundary) failed for session ${sessionId} model ${row.model}: ${error?.message ?? error}`,
        )
      }
    }
    return reported
  }

  forget(sessionId) {
    this.states.delete(sessionId)
  }
}
