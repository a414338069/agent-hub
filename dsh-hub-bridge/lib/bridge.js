import { DEFAULT_CONFIG, normalizeConfig } from './config.js'
import { DshSessionService } from './dsh-sessions.js'
import { HubClient } from './http.js'
import {
  buildTaskText,
  selectFeedback,
} from './messages.js'
import { RotationManager } from './rotation.js'
import { SseReconnector } from './sse.js'
import { UsageReporter } from './usage.js'
import { WatchdogManager } from './watchdog.js'

const ACTIVE_DELIVERY_STATUSES = new Set(['IN_DEV', 'GATE_CHECKING', 'IN_REVIEW', 'MERGING'])

const BRIDGE_HARNESS = 'dsh_desktop'

const WAKE_TRIGGERS = new Set([
  'gate_failed',
  'review_rejected',
  'merge_conflict',
  'decision_resolved',
  'work_package_resumed',
])

// How long a gate_failed SSE echo is treated as the echo of the hub_submit
// response that just finished in this process. The normal case is the event
// arriving while the POST is in flight; the short grace window covers an SSE
// frame that lands just after the HTTP response.
const GATE_FAILED_ECHO_WINDOW_MS = 15_000

function isActiveDelivery(status) {
  return ACTIVE_DELIVERY_STATUSES.has(status)
}

// Mirrors Hub::occupies_delivery_slot in the Rust server. A paused package
// only holds a slot when it was paused from an active delivery state (or from
// BLOCKED_ON_HUMAN whose blocked_from is itself an active delivery state).
function occupiesSlot(pkg) {
  if (!pkg) return false
  if (isActiveDelivery(pkg.status)) return true
  if (pkg.status === 'PAUSED') {
    if (isActiveDelivery(pkg.paused_from)) return true
    if (pkg.paused_from === 'BLOCKED_ON_HUMAN') return isActiveDelivery(pkg.blocked_from)
    return false
  }
  if (pkg.status === 'BLOCKED_ON_HUMAN') return isActiveDelivery(pkg.blocked_from)
  return false
}

// A package claimed by another delivery seat (for example pi_agent) must not
// be recovered or woken by this bridge. NULL/empty stays backward compatible
// with hubs that predate claimed_harness.
function claimedByThisBridge(pkg) {
  const claimed = pkg?.claimed_harness
  if (claimed === undefined || claimed === null) return true
  const value = String(claimed).trim().toLowerCase()
  return value === '' || value === BRIDGE_HARNESS
}

// An initiative may snapshot the delivery-seat harnesses allowed to claim its
// work packages. A missing or empty list keeps the legacy behavior (any
// delivery seat may claim); a non-empty list only admits the listed harnesses.
export function initiativeAllowsHarness(initiative, harness) {
  const allowed = initiative?.delivery_harnesses
  if (!Array.isArray(allowed) || allowed.length === 0) return true
  const target = String(harness ?? '').trim().toLowerCase()
  if (target === '') return false
  return allowed.some((item) => String(item ?? '').trim().toLowerCase() === target)
}

function messageOf(error) {
  return error?.message ?? String(error)
}

/**
 * Long-lived bridge between one agent-hub service and one DSH Host.
 *
 * It owns three pieces of coordination state:
 * - a per-work-package serial queue and trigger-event dedupe,
 * - the strong session_id -> work_package_id binding used by Host Tools,
 * - one RotationManager/WatchdogManager pair that guards waterline and
 *   lifecycle transitions across SSE reconnects.
 */
export class HubBridge {
  constructor({ ctx, config = {}, runtime = {} }) {
    this.ctx = ctx
    this.config = normalizeConfig(config)
    this.runtime = runtime
    this.logger = runtime.logger ?? console
    this.client = new HubClient({
      baseUrl: this.config.baseUrl,
      fetchImpl: runtime.fetchImpl ?? globalThis.fetch,
    })
    this.sessions = new DshSessionService({
      ctx,
      config: this.config,
      randomUUID: runtime.randomUUID,
      logger: this.logger,
    })
    this.usage = new UsageReporter({
      client: this.client,
      sessions: this.sessions,
      logger: this.logger,
    })

    this._abort = new AbortController()
    this.signal = this._abort.signal
    this.cursor = 0
    this.packages = new Map()
    this.records = new Map()
    this.queues = new Map()
    this.sessionBindings = new Map()
    this.globallyPaused = false
    this.started = false
    this.stopped = false
    this._initialSyncComplete = false
    this._reconcilePromise = null
    this._reconcileQueued = false
    this._stopPromise = null
    // Snapshot surfaced to the settings page; kept plain so it is JSON-safe.
    this.connection = {
      state: 'disconnected',
      lastError: null,
      lastConnectedAt: null,
      lastDisconnectedAt: null,
      disconnects: 0,
    }
    this._runs = new Set()
    this._sseGeneration = 0
    this._sseAbort = null
    this.sessionActivity = new Map()
    this.usageStepThrottleMs = Number.isFinite(config.usageStepThrottleMs)
      ? Math.max(0, config.usageStepThrottleMs)
      : 30_000
    this.usageStepLastReportedAt = new Map()
    this._disposeActivity = null
    this._disposeTurnEnd = null

    this.rotation = new RotationManager({
      client: this.client,
      sessions: this.sessions,
      config: this.config,
      logger: this.logger,
      onPrompting: (info) => this.#onPrompting(info),
      onPrompted: (info) => this.#onPrompted(info),
      onPromptFailed: (info) => this.#onPromptFailed(info),
    })

    this.watchdog = new WatchdogManager({
      ctx,
      client: this.client,
      config: this.config,
      logger: this.logger,
      getBinding: (sessionId) => this.sessionBindings.get(sessionId),
      getSignal: () => this.signal,
      onTurnCompleted: (input) => this.#onTurnCompleted(input),
    })
  }

  start() {
    if (this.started) return
    this.started = true
    if (this.stopped) return
    if (typeof this.ctx?.on === 'function') {
      try {
        const dispose = this.ctx.on('agent/status', (payload) => {
          const sessionId = payload?.agent?.id ?? payload?.agent?.session?.id
          if (typeof sessionId !== 'string' || sessionId === '') return
          if (payload?.status === 'idle' || payload?.status === 'running') {
            this.sessionActivity.set(sessionId, payload.status)
          }
        })
        if (typeof dispose === 'function') this._disposeActivity = dispose
      } catch (error) {
        this.#logWarning('agent/status activity listener registration failed', error)
      }
      try {
        const dispose = this.ctx.on('session/event', (session, event) =>
          this.#onSessionEventForUsage(session, event),
        )
        if (typeof dispose === 'function') this._disposeTurnEnd = dispose
      } catch (error) {
        this.#logWarning('session/event usage listener registration failed', error)
      }
    }
    this.watchdog.start()
    this.#startSse()
  }

  async stop() {
    if (this._stopPromise) return this._stopPromise
    this.stopped = true
    this._abort.abort()
    this._sseAbort?.abort()
    this.connection.state = 'disconnected'
    try {
      this._disposeActivity?.()
    } catch {
      // Activity listener teardown is best effort.
    }
    this._disposeActivity = null
    try {
      this._disposeTurnEnd?.()
    } catch {
      // Usage listener teardown is best effort.
    }
    this._disposeTurnEnd = null
    this.sessionActivity.clear()
    this.usageStepLastReportedAt.clear()
    this.sessions.releaseHostServices()
    this.watchdog.stop()
    this._stopPromise = (async () => {
      await Promise.allSettled([...this.queues.values(), ...this._runs])
    })()
    return this._stopPromise
  }

  #startSse() {
    // Each start (and each baseUrl change) gets its own generation so late
    // callbacks from an aborted loop can be ignored.
    const generation = ++this._sseGeneration
    const controller = new AbortController()
    this._sseAbort = controller
    const signal = AbortSignal.any([this.signal, controller.signal])
    const sse = new SseReconnector({
      baseUrl: this.config.baseUrl,
      client: this.config.sseClient ?? 'dsh_bridge',
      fetchImpl: async (url, init) => {
        const response = await this.client.fetchImpl(url, init)
        if (response?.ok && generation === this._sseGeneration) {
          this.connection.state = 'connected'
          this.connection.lastConnectedAt = Date.now()
          this.connection.lastError = null
        }
        return response
      },
      getCursor: () => this.cursor,
      onBeforeConnect: async () => {
        if (generation === this._sseGeneration) this.connection.state = 'connecting'
        await this.#beforeConnect()
      },
      onEvent: (event, message) => this.#onTimelineEvent(event, message),
      onDisconnect: (error, info) => {
        if (generation !== this._sseGeneration) return
        const aborted = this.signal.aborted || controller.signal.aborted
        this.connection.state = 'disconnected'
        this.connection.lastError = aborted ? null : messageOf(error)
        this.connection.lastDisconnectedAt = Date.now()
        this.connection.disconnects += 1
        if (!this.signal.aborted) {
          this.logger?.debug?.(
            `agent-hub: SSE disconnected (attempt ${info?.attempt ?? '?'}): ${messageOf(error)}`,
          )
        }
      },
      signal,
      baseDelayMs: this.config.reconnectBaseDelayMs,
      maxDelayMs: this.config.reconnectMaxDelayMs,
      sleep: this.runtime.sleep,
      logger: this.logger,
    })
    this.sse = sse
    const run = sse
      .run()
      .catch((error) => {
        if (!signal.aborted) {
          this.logger?.error?.(`agent-hub: SSE loop stopped unexpectedly: ${messageOf(error)}`)
        }
      })
      .finally(() => {
        this._runs.delete(run)
      })
    this._runs.add(run)
  }

  getStatus() {
    return {
      started: this.started,
      stopped: this.stopped,
      baseUrl: this.config.baseUrl,
      connection: { ...this.connection },
    }
  }

  updateConfig(patch = {}) {
    if (this.stopped) {
      throw new Error('agent-hub bridge is stopped; configuration is frozen')
    }
    if (patch === null || typeof patch !== 'object' || Array.isArray(patch)) {
      throw new TypeError('config patch must be an object')
    }
    const defined = Object.fromEntries(
      Object.entries(patch).filter(([, value]) => value !== undefined),
    )
    const next = normalizeConfig({ ...this.config, ...defined })
    const previousBaseUrl = this.config.baseUrl
    this.config = next
    this.sessions.config = next
    this.rotation.config = next
    this.watchdog.config = next
    this.client.baseUrl = next.baseUrl
    if (next.baseUrl !== previousBaseUrl) {
      // The old loop observes the aborted signal and exits on its own; do not
      // await it here so a baseUrl switch reconnects immediately.
      this._sseAbort?.abort()
      if (this.started && !this.stopped) this.#startSse()
    } else if (this.sse) {
      // The reconnector reads these on every attempt, so in-place updates
      // apply to the next reconnect without restarting the loop.
      this.sse.baseUrl = next.baseUrl
      this.sse.baseDelayMs = next.reconnectBaseDelayMs
      this.sse.maxDelayMs = next.reconnectMaxDelayMs
    }
    // heartbeatIntervalMs is read when a heartbeat timer starts, so a new
    // value applies the next time a session starts running.
    return this.getStatus()
  }

  #logWarning(message, error) {
    if (this.signal.aborted) return
    this.logger?.warn?.(`agent-hub: ${message}: ${messageOf(error)}`)
  }

  #isSessionIdle(sessionId, agent = this.sessions.getAgent(sessionId)) {
    if (agent && typeof agent.status === 'string') return agent.status === 'idle'
    return this.sessionActivity.get(sessionId) === 'idle'
  }

  #upsertPackage(pkg) {
    if (!pkg || !Number.isFinite(Number(pkg.id))) return
    const normalized = { ...pkg, id: Number(pkg.id) }
    this.packages.set(normalized.id, normalized)
    const record = this.records.get(normalized.id)
    if (record) record.pkg = normalized
  }

  #record(workPackageId) {
    let record = this.records.get(workPackageId)
    if (!record) {
      record = {
        id: workPackageId,
        pkg: this.packages.get(workPackageId),
        sessionId: null,
        lastTriggerEventId: 0,
        triggerBaselineReady: false,
        rotatingSessionId: null,
        sessionIds: new Set(),
        archivedSessionIds: new Set(),
        submitInFlight: false,
        lastSubmitOutcome: null,
        lastSubmitCompletedAt: 0,
        gateEventsDuringSubmit: new Set(),
        gateEchoBudget: 0,
      }
      this.records.set(workPackageId, record)
    }
    return record
  }

  #bind(sessionId, workPackageId) {
    const existing = this.sessionBindings.get(sessionId)
    if (existing !== undefined && existing !== workPackageId) {
      throw new Error(
        `session ${sessionId} is already bound to work package ${existing}; refusing rebind to ${workPackageId}`,
      )
    }
    this.sessionBindings.set(sessionId, workPackageId)
    this.#record(workPackageId).sessionIds.add(sessionId)
  }

  /**
   * Serialize all work-package decisions (wake, session creation, archive and
   * continuation) without holding a lock across unrelated packages.
   */
  #runExclusive(workPackageId, operation) {
    const previous = this.queues.get(workPackageId) ?? Promise.resolve()
    const run = previous.catch(() => {}).then(operation)
    const tail = run.catch((error) => {
      this.#logWarning(`work package ${workPackageId} background task failed`, error)
    })
    this.queues.set(workPackageId, tail)
    void tail.finally(() => {
      if (this.queues.get(workPackageId) === tail) this.queues.delete(workPackageId)
    })
    return run
  }

  async #beforeConnect() {
    const initial = !this._initialSyncComplete
    await this.reconcile({ initial })
    this._initialSyncComplete = true
  }

  async reconcile({ initial = false } = {}) {
    if (this._reconcilePromise) {
      // A scheduling event can arrive while a reconcile is already running
      // (for example dependencies unlock two packages at once). Coalesce one
      // follow-up pass so packages committed after the in-flight snapshot are
      // still observed without waiting for a reconnect.
      if (!initial) this._reconcileQueued = true
      return this._reconcilePromise
    }
    const run = this.#doReconcile(initial).finally(() => {
      if (this._reconcilePromise === run) this._reconcilePromise = null
      if (this._reconcileQueued && !this.signal.aborted) {
        this._reconcileQueued = false
        void this.reconcile().catch((error) => {
          this.#logWarning('queued reconciliation failed', error)
        })
      }
    })
    this._reconcilePromise = run
    return run
  }

  async #doReconcile(initial) {
    const signal = this.signal
    const status = await this.client.get('/api/status', { signal })
    if (initial) {
      const latest = Number(status?.latest_event_id ?? 0)
      if (Number.isFinite(latest)) this.cursor = Math.max(this.cursor, latest)
    }
    const [packages, initiatives] = await Promise.all([
      this.client.get('/api/work-packages', { signal }),
      this.client.get('/api/initiatives', { signal }),
    ])
    if (!Array.isArray(packages)) throw new Error('GET /api/work-packages did not return an array')
    const list = [...packages].sort((a, b) => Number(a.id) - Number(b.id))
    const seen = new Set()
    for (const pkg of list) {
      this.#upsertPackage(pkg)
      seen.add(Number(pkg.id))
    }
    for (const id of [...this.packages.keys()]) {
      if (!seen.has(id)) this.packages.delete(id)
    }
    this.globallyPaused = Boolean(status?.globally_paused)
    if (this.globallyPaused) return

    const readyCandidates = list.filter((pkg) => pkg.status === 'READY_FOR_DEV')
    const allowedToClaim =
      readyCandidates.length === 0 ? false : await this.#seatMayClaim(signal)
    for (const candidate of allowedToClaim ? readyCandidates : []) {
      if (this.signal.aborted) return
      const current = this.packages.get(Number(candidate.id))
      if (!current || current.status !== 'READY_FOR_DEV') continue
      const initiative = Array.isArray(initiatives)
        ? initiatives.find((item) => Number(item.id) === Number(current.initiative_id))
        : undefined
      if (!initiative || initiative.status !== 'ACTIVE') continue
      if (!initiativeAllowsHarness(initiative, BRIDGE_HARNESS)) continue
      const occupied = [...this.packages.values()].filter(
        (pkg) => Number(pkg.initiative_id) === Number(initiative.id) && occupiesSlot(pkg),
      ).length
      if (occupied >= Number(initiative.max_concurrency)) continue
      try {
        const claimed = await this.client.post(
          `/api/work-packages/${current.id}/claim`,
          { harness: BRIDGE_HARNESS },
          { signal },
        )
        this.#upsertPackage(claimed)
        await this.#runExclusive(Number(current.id), async () => {
          await this.#wakeLocked(claimed, { reason: 'claimed', triggerId: 0 })
        })
      } catch (error) {
        if (this.signal.aborted) return
        this.#logWarning(`claim ${current.code ?? current.id} was not accepted`, error)
      }
    }

    for (const pkg of [...this.packages.values()]
      .filter((item) => item.status === 'IN_DEV' && claimedByThisBridge(item))
      .sort((a, b) => Number(a.id) - Number(b.id))) {
      if (this.signal.aborted) return
      try {
        await this.#runExclusive(Number(pkg.id), () => this.#reconcileInDevLocked(pkg))
      } catch (error) {
        this.#logWarning(`IN_DEV reconciliation for ${pkg.code ?? pkg.id} failed`, error)
      }
    }
  }

  async #seatMayClaim(signal) {
    try {
      const status = await this.client.get('/api/harness/status', { signal })
      const techLeads = status?.seats?.tech_leads
      if (!Array.isArray(techLeads)) return true
      return techLeads.some(
        (harness) => String(harness ?? '').trim().toLowerCase() === BRIDGE_HARNESS,
      )
    } catch (error) {
      if (signal?.aborted) throw error
      // Older hubs without /api/harness/status keep the previous single-seat
      // behavior; a transient status failure must not permanently stop claims.
      this.logger?.debug?.(
        `agent-hub: harness status unavailable, claiming as before: ${messageOf(error)}`,
      )
      return true
    }
  }

  async #sessionsInfo(workPackageId, signal = this.signal) {
    const response = await this.client.get(`/api/work-packages/${workPackageId}/sessions`, {
      signal,
    })
    const sessions = Array.isArray(response?.sessions) ? response.sessions : []
    const activeLead =
      sessions
        .filter(
          (session) =>
            session?.status === 'ACTIVE' &&
            String(session?.seat ?? '').toLowerCase() === 'lead',
        )
        .sort((a, b) => Number(a.seq ?? 0) - Number(b.seq ?? 0))
        .at(-1) ?? null
    return { sessions, shouldRotate: Boolean(response?.should_rotate), activeLead }
  }

  async #reconcileInDevLocked(candidate) {
    if (this.signal.aborted) return
    const workPackageId = Number(candidate.id)
    // #doReconcile already fetched the full package list. Prefer the newest
    // in-memory copy, updated by claim and submit results, so this pass does
    // not issue one redundant GET per IN_DEV package.
    const pkg = this.packages.get(workPackageId) ?? candidate
    if (pkg.status !== 'IN_DEV') return
    if (!claimedByThisBridge(pkg)) return
    const record = this.#record(workPackageId)
    let info = await this.#sessionsInfo(workPackageId)

    if (record.rotatingSessionId) {
      if (info.activeLead?.session_id === record.rotatingSessionId) return
      this.#markSessionArchivedLocked(workPackageId, record.rotatingSessionId)
      info = await this.#sessionsInfo(workPackageId)
    }
    const timeline = await this.client.get(`/api/work-packages/${workPackageId}/timeline`, {
      signal: this.signal,
    })
    const active = info.activeLead
    if (active?.harness && String(active.harness).toLowerCase() !== 'dsh') {
      this.logger?.debug?.(
        `agent-hub: work package ${workPackageId} has an active non-DSH lead session; leaving it untouched`,
      )
      return
    }
    const triggers = Array.isArray(timeline)
      ? timeline.filter((event) => WAKE_TRIGGERS.has(event?.event_type))
      : []
    const latestTriggerId = Number(triggers.at(-1)?.id ?? 0)
    if (active) {
      const sessionId = active.session_id
      this.#bind(sessionId, workPackageId)
      record.sessionId = sessionId
      if (this.rotation.isPrompted(sessionId)) {
        record.rotatingSessionId = sessionId
        const pendingDecision = triggers.some(
          (event) =>
            event?.event_type === 'decision_resolved' &&
            Number(event?.id) > record.lastTriggerEventId,
        )
        if (pendingDecision) {
          // A rotating session that is still ACTIVE has not handed off yet.
          // Never baseline away a decision directed at it; #wakeLocked will
          // deliver the latest directive (and its top-highlighted comment).
          await this.#wakeLocked(pkg, {
            reason: 'decision_resolved',
            triggerId: latestTriggerId,
            timeline,
            sessionsInfo: info,
          })
          return
        }
        record.lastTriggerEventId = Math.max(record.lastTriggerEventId, latestTriggerId)
        record.triggerBaselineReady = true
        return
      }
      if (latestTriggerId > 0 && record.lastTriggerEventId >= latestTriggerId) {
        record.triggerBaselineReady = true
        return
      }
      if (latestTriggerId === 0) {
        record.triggerBaselineReady = true
        return
      }
      if (!record.triggerBaselineReady) {
        // First observation of a pre-existing ACTIVE session in this process.
        // Timeline triggers may predate the plugin process, so treat them as
        // already delivered instead of replaying historical feedback. Events
        // arriving later (or replayed by a same-process reconnect) have ids
        // above this baseline and are delivered normally.
        record.lastTriggerEventId = latestTriggerId
        record.triggerBaselineReady = true
        return
      }
      await this.#wakeLocked(pkg, {
        reason: 'reconcile',
        triggerId: latestTriggerId,
        timeline,
        sessionsInfo: info,
      })
      return
    }

    // No active delivery session: create a successor (with the latest handoff
    // automatically injected) or the first session for a claimed package.
    await this.#wakeLocked(pkg, {
      reason: 'reconcile',
      triggerId: 0,
      timeline,
      sessionsInfo: info,
    })
  }

  async #wakeLocked(
    packageOrId,
    { reason, triggerId = 0, timeline, sessionsInfo, onlyIfNoActive = false },
  ) {
    const pkg =
      typeof packageOrId === 'number'
        ? await this.client.get(`/api/work-packages/${packageOrId}`, { signal: this.signal })
        : packageOrId
    if (!pkg || pkg.status !== 'IN_DEV') return { skipped: 'status' }
    if (!claimedByThisBridge(pkg)) return { skipped: 'foreign-claim' }
    const workPackageId = Number(pkg.id)
    const record = this.#record(workPackageId)
    if (triggerId > 0 && triggerId <= record.lastTriggerEventId) {
      return { skipped: 'duplicate' }
    }
    const info = sessionsInfo ?? (await this.#sessionsInfo(workPackageId))
    const active = info.activeLead
    if (active) {
      const sessionId = active.session_id
      if (active.harness && String(active.harness).toLowerCase() !== 'dsh') {
        return { skipped: 'foreign-session' }
      }
      this.#bind(sessionId, workPackageId)
      record.sessionId = sessionId
      if (record.rotatingSessionId === sessionId || this.rotation.isPrompted(sessionId)) {
        record.rotatingSessionId = sessionId
        if (reason === 'decision_resolved') {
          // Do not swallow a resolved-decision directive just because a
          // rotation prompt was already sent. The session is still ACTIVE
          // (often idle after an interrupted handoff), so deliver the latest
          // directive to it; a handoff later rotates as usual. A running
          // session also receives it (queued followup) so no event is lost
          // whichever side of the idle transition the decision lands on.
          const events =
            timeline ??
            (await this.client.get(`/api/work-packages/${workPackageId}/timeline`, {
              signal: this.signal,
            }))
          const agent = await this.sessions.ensureAgent(sessionId)
          const idle = this.#isSessionIdle(sessionId, agent)
          await this.sessions.followup(
            agent,
            buildTaskText({
              workPackage: pkg,
              initiative: null,
              handoff: null,
              events,
              mode: 'continue',
            }),
          )
          if (triggerId > 0) {
            record.lastTriggerEventId = Math.max(record.lastTriggerEventId, triggerId)
          }
          record.triggerBaselineReady = true
          this.logger?.debug?.(
            `agent-hub: delivered decision_resolved to rotating ${idle ? 'idle ' : ''}session ${sessionId} for ${pkg.code ?? workPackageId}`,
          )
          return { delivered: 'decision_resolved', sessionId }
        }
        record.lastTriggerEventId = Math.max(record.lastTriggerEventId, triggerId)
        record.triggerBaselineReady = true
        return { skipped: 'rotating', sessionId }
      }
      if (onlyIfNoActive) return { skipped: 'active-exists', sessionId }
      const events =
        timeline ??
        (await this.client.get(`/api/work-packages/${workPackageId}/timeline`, {
          signal: this.signal,
        }))
      const agent = await this.sessions.ensureAgent(sessionId)
      await this.sessions.followup(
        agent,
        buildTaskText({
          workPackage: pkg,
          initiative: null,
          handoff: null,
          events,
          mode: 'continue',
        }),
      )
      if (triggerId > 0) record.lastTriggerEventId = Math.max(record.lastTriggerEventId, triggerId)
      record.triggerBaselineReady = true
      this.logger?.debug?.(
        `agent-hub: ${reason} delivered followup to session ${sessionId} for ${pkg.code ?? workPackageId}`,
      )
      return { delivered: 'followup', sessionId }
    }

    if (record.rotatingSessionId) {
      this.#markSessionArchivedLocked(workPackageId, record.rotatingSessionId)
    }
    const events =
      timeline ??
      (await this.client.get(`/api/work-packages/${workPackageId}/timeline`, {
        signal: this.signal,
      }))
    const handoff = await this.client.getOptional(
      `/api/work-packages/${workPackageId}/handoffs/latest`,
      { signal: this.signal },
    )
    const text = buildTaskText({
      workPackage: pkg,
      initiative: null,
      handoff,
      events,
      mode: handoff ? 'handoff' : 'initial',
    })
    const created = await this.sessions.createSession(pkg)
    const tokenUsed = this.sessions.measureTokens(created.session) ?? 0
    try {
      await this.client.post(
        `/api/work-packages/${workPackageId}/sessions`,
        {
          action: 'register',
          harness: 'dsh',
          seat: 'lead',
          status: 'ACTIVE',
          session_id: created.sessionId,
          token_used: tokenUsed,
        },
        { signal: this.signal },
      )
    } catch (error) {
      // Best-effort handle disposal is logged but never replaces the original
      // session registration error.
      await this.sessions.dispose(created.sessionId)
      throw error
    }
    this.#bind(created.sessionId, workPackageId)
    record.sessionId = created.sessionId
    record.rotatingSessionId = null
    await this.sessions.followup(created.agent, text)
    // The first prompt above already contains the latest durable feedback.
    // Baseline every wake trigger visible in that timeline snapshot so the
    // same reconcile pass (which later visits the newly created IN_DEV
    // session) does not deliver the triggering event a second time.
    const timelineTriggerIds = Array.isArray(events)
      ? events
          .filter((event) => WAKE_TRIGGERS.has(event?.event_type))
          .map((event) => Number(event?.id))
          .filter(Number.isFinite)
      : []
    record.lastTriggerEventId = Math.max(
      record.lastTriggerEventId,
      triggerId,
      ...timelineTriggerIds,
    )
    record.triggerBaselineReady = true
    this.logger?.debug?.(
      `agent-hub: ${reason} created session ${created.sessionId} for ${pkg.code ?? workPackageId}`,
    )
    return { delivered: 'created', sessionId: created.sessionId }
  }

  #markSessionArchivedLocked(workPackageId, sessionId) {
    const record = this.#record(workPackageId)
    record.archivedSessionIds.add(sessionId)
    this.rotation.markArchived(sessionId)
    if (record.rotatingSessionId === sessionId) record.rotatingSessionId = null
    if (record.sessionId === sessionId) record.sessionId = null
    this.sessionBindings.delete(sessionId)
    this.watchdog.clearSession(sessionId)
    this.sessions.forget(sessionId)
  }

  #clearSessionMemory(sessionId) {
    this.sessionBindings.delete(sessionId)
    this.watchdog.clearSession(sessionId)
    // WatchdogManager has no bulk forget API: clear the per-session dedupe
    // keys it keeps beside the heartbeat timer so terminal sessions do not
    // leave stale bookkeeping in long-lived bridge processes.
    const marker = `:${sessionId}:`
    for (const field of ['errorReported', 'blockedReported', 'errorInFlight', 'blockedInFlight']) {
      const collection = this.watchdog[field]
      if (!collection || typeof collection.keys !== 'function') continue
      for (const key of [...collection.keys()]) {
        if (typeof key === 'string' && key.includes(marker)) collection.delete(key)
      }
    }
    this.rotation.promptedSessions?.delete?.(sessionId)
    this.rotation.archivedSessions?.delete?.(sessionId)
    this.usage.forget(sessionId)
    this.usageStepLastReportedAt.delete(sessionId)
    this.sessionActivity.delete(sessionId)
    this.sessions.forget(sessionId)
  }

  /**
   * Release every known session handle bound to a work package after a
   * terminal lifecycle event (merge succeeded or cancellation). Disposal is
   * best effort: dispose() swallows/logs Host errors and the bridge always
   * clears its own bindings, cached agents, heartbeat timers and record
   * references so a new delivery round never inherits a stale session.
   */
  async #releaseWorkPackageLocked(workPackageId, reason) {
    const record = this.records.get(workPackageId)
    const sessionIds = new Set()
    if (record) {
      if (record.sessionId) sessionIds.add(record.sessionId)
      if (record.rotatingSessionId) sessionIds.add(record.rotatingSessionId)
      for (const sessionId of record.sessionIds ?? []) sessionIds.add(sessionId)
      for (const sessionId of record.archivedSessionIds) sessionIds.add(sessionId)
    }
    for (const [sessionId, boundWorkPackageId] of this.sessionBindings) {
      if (boundWorkPackageId === workPackageId) sessionIds.add(sessionId)
    }
    for (const sessionId of sessionIds) {
      try {
        await this.sessions.dispose(sessionId)
      } catch (error) {
        // DshSessionService.dispose already swallows Host dispose errors; this
        // guard keeps cleanup alive even if a future implementation rejects.
        this.#logWarning(`dispose of session ${sessionId} failed`, error)
      }
      this.#clearSessionMemory(sessionId)
    }
    if (record) {
      record.sessionId = null
      record.rotatingSessionId = null
      record.sessionIds?.clear?.()
      record.archivedSessionIds.clear()
      record.triggerBaselineReady = false
      record.lastTriggerEventId = 0
      record.submitInFlight = false
      record.lastSubmitOutcome = null
      record.lastSubmitCompletedAt = 0
      record.gateEventsDuringSubmit?.clear?.()
      record.gateEchoBudget = 0
    }
    if (sessionIds.size > 0) {
      this.logger?.debug?.(
        `agent-hub: released ${sessionIds.size} session handle(s) for work package ${workPackageId} after ${reason}`,
      )
    }
    return [...sessionIds]
  }

  async #archiveSession(workPackageId, sessionId) {
    let newlyArchived = false
    try {
      newlyArchived = await this.#runExclusive(workPackageId, async () => {
        const record = this.#record(workPackageId)
        if (record.archivedSessionIds.has(sessionId)) {
          this.rotation.markArchived(sessionId)
          return false
        }
        this.#markSessionArchivedLocked(workPackageId, sessionId)
        return true
      })
    } catch (error) {
      this.#logWarning(`archiving session ${sessionId} failed`, error)
      return false
    }
    if (newlyArchived) this.#scheduleContinuation(workPackageId)
    return newlyArchived
  }

  #scheduleContinuation(workPackageId) {
    void this.#runExclusive(workPackageId, async () => {
      if (this.signal.aborted) return
      const pkg = await this.client.get(`/api/work-packages/${workPackageId}`, {
        signal: this.signal,
      })
      this.#upsertPackage(pkg)
      if (pkg.status !== 'IN_DEV') return
      const record = this.#record(workPackageId)
      if (record.rotatingSessionId) return
      await this.#wakeLocked(pkg, {
        reason: 'handoff_saved',
        triggerId: 0,
        onlyIfNoActive: true,
      })
    }).catch((error) => {
      this.#logWarning(`continuation after handoff for ${workPackageId} failed`, error)
    })
  }

  #onPrompting({ workPackageId, sessionId }) {
    const record = this.#record(workPackageId)
    record.rotatingSessionId = sessionId
    record.sessionId = sessionId
  }

  #onPrompted({ workPackageId, sessionId }) {
    this.logger?.debug?.(
      `agent-hub: rotation handoff prompt sent for work package ${workPackageId}, session ${sessionId}`,
    )
  }

  #onPromptFailed({ workPackageId, sessionId }) {
    const record = this.#record(workPackageId)
    if (record.rotatingSessionId === sessionId) record.rotatingSessionId = null
  }

  async #onSessionEventForUsage(session, event) {
    if (!event || (event.type !== 'turn/end' && event.type !== 'step/end')) return
    const sessionId = session?.id ?? event.sessionId
    if (!sessionId) return
    const workPackageId = this.sessionBindings.get(sessionId)
    if (workPackageId === undefined) return
    const now = Date.now()
    if (event.type === 'step/end') {
      const last = this.usageStepLastReportedAt.get(sessionId) ?? 0
      if (now - last < this.usageStepThrottleMs) return
    }
    this.usageStepLastReportedAt.set(sessionId, now)
    try {
      await this.#runExclusive(workPackageId, async () => {
        if (this.signal.aborted) return
        let pkg = this.packages.get(workPackageId)
        if (!pkg) {
          pkg = await this.client.get(`/api/work-packages/${workPackageId}`, {
            signal: this.signal,
          })
          this.#upsertPackage(pkg)
        }
        if (!pkg) return
        await this.usage.reportBoundary({
          workPackage: pkg,
          sessionId,
          session,
          agent: this.sessions.getAgent(sessionId),
          boundary: event.type,
          signal: this.signal,
        })
      })
    } catch (error) {
      this.#logWarning(`usage report at ${event.type} failed for session ${sessionId}`, error)
    }
  }

  async #onTurnCompleted({ session }) {
    const sessionId = session?.id
    if (!sessionId) return
    const workPackageId = this.sessionBindings.get(sessionId)
    if (workPackageId === undefined) return
    await this.#runExclusive(workPackageId, async () => {
      if (this.signal.aborted) return
      let pkg = this.packages.get(workPackageId)
      if (!pkg) {
        pkg = await this.client.get(`/api/work-packages/${workPackageId}`, {
          signal: this.signal,
        })
        this.#upsertPackage(pkg)
      }
      if (!pkg) return
      await this.rotation.sampleAndMaybePrompt({
        workPackage: pkg,
        sessionId,
        session,
        agent: this.sessions.getAgent(sessionId),
        signal: this.signal,
        boundary: 'turn/end',
      })
    })
  }

  /**
   * The whole hub_submit boundary (POST + usage report + rotation sample) is
   * serialized per work package. Tracking it as in flight lets a queued SSE
   * gate_failed echo know that the tool result already delivered the failure
   * to the current agent turn, so a duplicate followup must be suppressed.
   */
  async #afterSubmitLocked({ workPackageId, sessionId, agent, result, signal }) {
    try {
      if (result && Number(result.id) === workPackageId) this.#upsertPackage(result)
      const pkg = this.packages.get(workPackageId) ?? result
      if (!pkg) return
      await this.usage.reportBoundary({
        workPackage: pkg,
        sessionId,
        session: this.sessions.getSession(sessionId, agent),
        agent,
        boundary: 'hub_submit',
        signal,
      })
      await this.rotation.sampleAndMaybePrompt({
        workPackage: pkg,
        sessionId,
        agent,
        session: this.sessions.getSession(sessionId, agent),
        signal,
        boundary: 'hub_submit',
      })
    } catch (error) {
      if (!signal?.aborted) {
        this.logger?.warn?.(
          `agent-hub: post-submit rotation check failed: ${messageOf(error)}`,
        )
      }
    }
  }

  async afterSubmit({ workPackageId, sessionId, agent, result, signal }) {
    await this.#runExclusive(workPackageId, () =>
      this.#afterSubmitLocked({ workPackageId, sessionId, agent, result, signal }),
    )
  }

  async submitWorkPackage({ workPackageId, sessionId, agent, summary, signal }) {
    return this.#runExclusive(workPackageId, async () => {
      const record = this.#record(workPackageId)
      record.submitInFlight = true
      record.gateEventsDuringSubmit.clear()
      record.gateEchoBudget = 0
      try {
        const result = await this.client.post(
          `/api/work-packages/${workPackageId}/submit`,
          { summary },
          { signal },
        )
        record.lastSubmitOutcome =
          typeof result?.outcome === 'string' ? result.outcome : null
        await this.#afterSubmitLocked({
          workPackageId,
          sessionId,
          agent,
          result,
          signal,
        })
        return result
      } catch (error) {
        record.lastSubmitOutcome = 'error'
        throw error
      } finally {
        record.submitInFlight = false
        record.lastSubmitCompletedAt = Date.now()
        if (record.lastSubmitOutcome === 'failed') {
          // If the SSE frame already arrived during the POST it is queued in
          // gateEventsDuringSubmit and will be consumed there. Otherwise arm
          // one echo suppression for the frame still in transit.
          if (record.gateEventsDuringSubmit.size === 0) record.gateEchoBudget = 1
        } else {
          record.gateEchoBudget = 0
        }
      }
    })
  }

  async afterHandoffSaved({ workPackageId, sessionId }) {
    await this.#archiveSession(workPackageId, sessionId)
  }

  async #activeSessions(signal) {
    try {
      const listing = await this.client.get('/api/sessions?status=ACTIVE', { signal })
      if (Array.isArray(listing)) return listing
      if (Array.isArray(listing?.sessions)) return listing.sessions
      return undefined
    } catch (error) {
      if (signal?.aborted) throw error
      this.logger?.debug?.(
        `agent-hub: active-session lookup unavailable, falling back to work-package scan: ${messageOf(error)}`,
      )
      return undefined
    }
  }

  async resolveBinding(sessionId, { signal } = {}) {
    if (typeof sessionId !== 'string' || sessionId.trim() === '') {
      throw new Error('hub tools require exec.agent.id (a bound DSH delivery session)')
    }
    const known = this.sessionBindings.get(sessionId)
    if (known !== undefined) return { workPackageId: known, sessionId }
    const activeSessions = await this.#activeSessions(signal)
    if (activeSessions !== undefined) {
      const bound = activeSessions.find(
        (session) =>
          session?.session_id === sessionId &&
          session?.status === 'ACTIVE' &&
          String(session?.seat ?? '').toLowerCase() === 'lead' &&
          session?.harness === 'dsh' &&
          Number.isFinite(Number(session?.work_package_id)) &&
          Number(session.work_package_id) > 0,
      )
      if (bound) {
        const workPackageId = Number(bound.work_package_id)
        this.sessionBindings.set(sessionId, workPackageId)
        return { workPackageId, sessionId }
      }
      throw new Error(
        `exec.agent.id ${sessionId} is not bound to an active Agent Hub delivery session`,
      )
    }
    // Compatibility path for hubs that predate GET /api/sessions. A reachable
    // active-session listing above is authoritative even when it has no match.
    const packages = await this.client.get('/api/work-packages', { signal })
    if (Array.isArray(packages)) {
      for (const pkg of packages) {
        const listing = await this.client.get(`/api/work-packages/${pkg.id}/sessions`, {
          signal,
        })
        const sessions = Array.isArray(listing?.sessions) ? listing.sessions : []
        const bound = sessions.some(
          (session) =>
            session?.session_id === sessionId &&
            session?.status === 'ACTIVE' &&
            String(session?.seat ?? '').toLowerCase() === 'lead' &&
            session?.harness === 'dsh',
        )
        if (bound) {
          this.sessionBindings.set(sessionId, Number(pkg.id))
          return { workPackageId: Number(pkg.id), sessionId }
        }
      }
    }
    throw new Error(
      `exec.agent.id ${sessionId} is not bound to an active Agent Hub delivery session`,
    )
  }

  async getContext(workPackageId, { signal } = {}) {
    const workPackage = await this.client.get(`/api/work-packages/${workPackageId}`, { signal })
    const [initiative, handoff, timeline] = await Promise.all([
      this.client.get(`/api/initiatives/${workPackage.initiative_id}`, { signal }),
      this.client.getOptional(`/api/work-packages/${workPackageId}/handoffs/latest`, { signal }),
      this.client.get(`/api/work-packages/${workPackageId}/timeline`, { signal }),
    ])
    return {
      work_package: workPackage,
      blueprint: {
        read_only: true,
        initiative_id: initiative.id,
        initiative_code: initiative.code,
        initiative_title: initiative.title,
        version: initiative.blueprint_version,
        locked: initiative.blueprint_locked,
        markdown: initiative.blueprint_markdown,
      },
      latest_handoff: handoff,
      feedback: selectFeedback(timeline),
    }
  }

  async #handleWakeTrigger(event, eventId) {
    const workPackageId = Number(event?.work_package_id)
    if (!Number.isFinite(workPackageId)) return
    await this.#runExclusive(workPackageId, async () => {
      const record = this.#record(workPackageId)
      if (Number.isFinite(eventId) && eventId <= record.lastTriggerEventId) return
      if (event?.event_type === 'gate_failed') {
        const seenDuringSubmit =
          Number.isFinite(eventId) && record.gateEventsDuringSubmit.delete(eventId)
        const recentEcho =
          record.lastSubmitOutcome === 'failed' &&
          record.gateEchoBudget > 0 &&
          Date.now() - record.lastSubmitCompletedAt <= GATE_FAILED_ECHO_WINDOW_MS
        if (seenDuringSubmit || recentEcho) {
          // hub_submit already returned this failure evidence to the current
          // agent turn. Consume the event id so a later reconcile cannot
          // replay it as a second followup, but do not queue a duplicate wake.
          if (recentEcho && !seenDuringSubmit) {
            record.gateEchoBudget = Math.max(0, record.gateEchoBudget - 1)
          }
          if (Number.isFinite(eventId)) {
            record.lastTriggerEventId = Math.max(record.lastTriggerEventId, eventId)
          }
          this.logger?.debug?.(
            `agent-hub: suppressed gate_failed SSE echo ${eventId} for work package ${workPackageId} (hub_submit already returned its result)`,
          )
          return
        }
      }
      const pkg = await this.client.get(`/api/work-packages/${workPackageId}`, {
        signal: this.signal,
      })
      this.#upsertPackage(pkg)
      if (pkg.status !== 'IN_DEV') return
      await this.#wakeLocked(pkg, {
        reason: event.event_type,
        triggerId: Number.isFinite(eventId) ? eventId : 0,
      })
    })
  }

  async #handleRotationEvent(event) {
    const workPackageId = Number(event?.work_package_id)
    const sessionId = event?.payload?.source_session_id ?? event?.session_id
    if (!Number.isFinite(workPackageId) || typeof sessionId !== 'string' || sessionId === '') {
      return
    }
    await this.#archiveSession(workPackageId, sessionId)
  }

  async #handleDshSessionsCleanup(command) {
    const action = command?.action
    if (action !== 'archive' && action !== 'delete') return
    const requestId = typeof command?.request_id === 'string' ? command.request_id.trim() : ''
    const targetIds = new Set(
      (Array.isArray(command?.session_ids) ? command.session_ids : [])
        .filter((id) => typeof id === 'string' && id.trim() !== '')
        .map((id) => id.trim()),
    )
    const codeSet = new Set(
      (Array.isArray(command?.work_package_codes) ? command.work_package_codes : [])
        .filter((code) => typeof code === 'string' && code.trim() !== '')
        .map((code) => code.trim().toUpperCase()),
    )
    if (codeSet.size > 0) {
      // Read the services through the session service: on the real Host they
      // are bound via Cordis `ctx.inject` and are not properties of the root
      // ctx. A test double that hands `ctx.workspaceRegistry` directly still
      // resolves through the same accessor.
      const registry = this.sessions.workspaceRegistry()
      if (typeof registry?.listStoredHeaders === 'function') {
        try {
          const headers = await registry.listStoredHeaders()
          for (const header of Array.isArray(headers) ? headers : []) {
            const match = /^\[([A-Za-z0-9_-]+)\]\s/.exec(header?.title ?? '')
            if (match && codeSet.has(match[1].toUpperCase()) && typeof header.id === 'string') {
              targetIds.add(header.id)
            }
          }
        } catch (error) {
          this.#logWarning('listStoredHeaders failed during dsh_sessions_cleanup', error)
        }
      }
      const sessionsService = this.sessions.sessionsService()
      if (typeof sessionsService?.list === 'function') {
        try {
          for (const item of sessionsService.list() ?? []) {
            const header = item?.header ?? item
            const match = /^\[([A-Za-z0-9_-]+)\]\s/.exec(header?.title ?? '')
            if (match && codeSet.has(match[1].toUpperCase()) && typeof header.id === 'string') {
              targetIds.add(header.id)
            }
          }
        } catch (error) {
          this.#logWarning('sessions.list failed during dsh_sessions_cleanup', error)
        }
      }
    }
    const label = command?.initiative_code ?? command?.initiative_id ?? 'unknown'
    let summary
    try {
      summary = await this.sessions.cleanupSessions({
        action,
        sessionIds: [...targetIds],
      })
    } catch (error) {
      this.#logWarning(`dsh_sessions_cleanup (${action}) for ${label} failed`, error)
      if (requestId === '') return
      await this.#reportDshCleanupResult(command, action, {
        requested: targetIds.size,
        succeeded: 0,
        skipped: 0,
        failed: targetIds.size,
        results: [...targetIds].map((sessionId) => ({
          sessionId,
          status: 'failed',
          reason: messageOf(error),
        })),
      })
      return
    }
    this.logger?.info?.(
      `agent-hub: dsh_sessions_cleanup (${action}) for ${label}: succeeded=${summary.succeeded} skipped=${summary.skipped} failed=${summary.failed}`,
    )
    if (requestId !== '') {
      await this.#reportDshCleanupResult(command, action, summary)
    }
  }

  /**
   * Post the real cleanup outcome back to the Hub so a request waiting on
   * `wait_ms` resolves with the counts and per-session failure reasons
   * instead of a fake success.
   */
  async #reportDshCleanupResult(command, action, summary) {
    const requestId = typeof command?.request_id === 'string' ? command.request_id.trim() : ''
    if (requestId === '') return false
    const countOf = (value) => {
      const number = Number(value)
      return Number.isFinite(number) && number > 0 ? Math.trunc(number) : 0
    }
    const payload = {
      request_id: requestId,
      initiative_id: command?.initiative_id ?? null,
      action,
      requested: countOf(summary?.requested),
      succeeded: countOf(summary?.succeeded),
      skipped: countOf(summary?.skipped),
      failed: countOf(summary?.failed),
      results: Array.isArray(summary?.results) ? summary.results : [],
    }
    const timeoutSignal =
      typeof AbortSignal?.timeout === 'function' ? AbortSignal.timeout(5000) : undefined
    let signal = timeoutSignal
    if (this.signal && timeoutSignal && typeof AbortSignal.any === 'function') {
      signal = AbortSignal.any([this.signal, timeoutSignal])
    } else if (!signal) {
      signal = this.signal
    }
    try {
      await this.client.post('/api/dsh-sessions/cleanup-result', payload, { signal })
      return true
    } catch (error) {
      this.#logWarning(`POST /api/dsh-sessions/cleanup-result failed for ${requestId}`, error)
      return false
    }
  }

  async #onTimelineEvent(event, message) {
    if (message?.event === 'dsh_sessions_cleanup') {
      try {
        await this.#handleDshSessionsCleanup(event)
      } catch (error) {
        this.#logWarning('handling dsh_sessions_cleanup SSE event failed', error)
      }
      return
    }
    const eventId = Number(message?.id ?? event?.id)
    try {
      const type = event?.event_type
      // A merge or a cancellation can free a delivery slot while another
      // READY_FOR_DEV package is still waiting for concurrency. The server does
      // not re-emit work_package_state_changed for that queued package, so the
      // bridge must reconcile immediately on these slot-release events.
      const workPackageId = Number(event?.work_package_id)
      if (
        type === 'gate_failed' &&
        Number.isFinite(workPackageId) &&
        Number.isFinite(eventId)
      ) {
        const record = this.records.get(workPackageId)
        if (record?.submitInFlight) record.gateEventsDuringSubmit.add(eventId)
      }
      const releasesDeliverySlot =
        type === 'merge_succeeded' ||
        type === 'work_package_cancelled' ||
        (type === 'decision_resolved' && event?.payload?.status === 'CANCELLED')
      if (releasesDeliverySlot) {
        // Terminal transitions release the session's workspace/directory
        // handles before looking for the next package to claim. Serialize the
        // cleanup with wake work for the same package so a stale reconcile
        // cannot rebind a session that is being disposed.
        if (Number.isFinite(workPackageId) && workPackageId > 0) {
          await this.#runExclusive(workPackageId, () =>
            this.#releaseWorkPackageLocked(workPackageId, type),
          )
        }
        await this.reconcile()
      } else if (
        type === 'initiative_resumed' ||
        type === 'initiative_concurrency_updated' ||
        type === 'initiative_routing_updated' ||
        type === 'blueprint_locked' ||
        (type === 'work_package_state_changed' && event?.payload?.to === 'READY_FOR_DEV') ||
        (type === 'work_package_resumed' && event?.payload?.to === 'READY_FOR_DEV')
      ) {
        // Scheduling input changed (global/single initiative resumed, blueprint
        // locked, dependency unlocked, or paused READY work package resumed) or
        // a delivery slot was released. Re-run full status/work-package
        // reconciliation immediately instead of waiting for an SSE reconnect.
        await this.reconcile()
      } else if (WAKE_TRIGGERS.has(type)) {
        await this.#handleWakeTrigger(event, eventId)
      } else if (
        type === 'handoff_saved' ||
        type === 'session_rotated'
      ) {
        await this.#handleRotationEvent(event)
      }
    } catch (error) {
      this.#logWarning(`handling SSE event ${event?.event_type ?? 'unknown'} failed`, error)
      void this.reconcile().catch((recoveryError) => {
        this.#logWarning('recovery reconciliation failed', recoveryError)
      })
    } finally {
      if (Number.isFinite(eventId)) this.cursor = Math.max(this.cursor, eventId)
    }
  }
}

export function createBridge({ ctx, config = DEFAULT_CONFIG, runtime = {} }) {
  return new HubBridge({ ctx, config, runtime })
}
