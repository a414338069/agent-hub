#!/usr/bin/env node
import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { DEFAULT_CONFIG, loadWorkerConfig, normalizeConfig } from './lib/config.js'
import {
  ClaudeProcess,
  buildClaudeArgs,
  modelFromInitEvent,
  resolveClaudeLaunch,
  resultUsageFromEvent,
  sessionIdFromEvent,
  writeMcpConfigFile,
} from './lib/claude-runner.js'
import { HubClient, HubHttpError } from './lib/http.js'
import { buildRotationText, buildTaskText, UNATTENDED_SYSTEM_PROMPT } from './lib/messages.js'
import { SseReconnector } from './lib/sse.js'
import { ClaudeUsageReporter, formatModel } from './lib/usage.js'

export const CLAUDE_HARNESS = 'claude_code'
export const CLAUDE_SSE_CLIENT = 'claude_bridge'
export const CLAUDE_SESSION_HARNESS = 'claude'

const WAKE_TRIGGERS = new Set([
  'review_rejected',
  'gate_failed',
  'merge_conflict',
  'decision_resolved',
])

const ACTIVE_DELIVERY_STATUSES = new Set(['IN_DEV', 'GATE_CHECKING', 'IN_REVIEW', 'MERGING'])
const ROTATION_BLOCKED_STATUSES = new Set(['BLOCKED_ON_HUMAN', 'PAUSED', 'DONE', 'CANCELLED'])
const TERMINAL_EVENT_TYPES = new Set([
  'work_package_completed',
  'work_package_cancelled',
  'merge_succeeded',
])

function messageOf(error) {
  return error?.message ?? String(error)
}

export function claimedByClaude(pkg) {
  const claimed = pkg?.claimed_harness
  if (claimed === undefined || claimed === null) return true
  const value = String(claimed).trim().toLowerCase()
  return value === '' || value === CLAUDE_HARNESS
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

export function isClaudeSessionHarness(harness) {
  if (harness === undefined || harness === null) return true
  const value = String(harness).trim().toLowerCase()
  return (
    value === '' ||
    value === 'claude' ||
    value === CLAUDE_HARNESS ||
    value === CLAUDE_SSE_CLIENT
  )
}

export function occupiesSlot(pkg) {
  if (!pkg) return false
  if (ACTIVE_DELIVERY_STATUSES.has(pkg.status)) return true
  if (pkg.status === 'PAUSED') {
    if (ACTIVE_DELIVERY_STATUSES.has(pkg.paused_from)) return true
    if (pkg.paused_from === 'BLOCKED_ON_HUMAN') return ACTIVE_DELIVERY_STATUSES.has(pkg.blocked_from)
    return false
  }
  if (pkg.status === 'BLOCKED_ON_HUMAN') return ACTIVE_DELIVERY_STATUSES.has(pkg.blocked_from)
  return false
}

/**
 * Small persistent session-metadata store mapping the Hub session id to the
 * Claude Code CLI session id (`system/init.session_id`). It lives in a user
 * temp data directory, never inside the worktree, so worktree cleanliness is
 * preserved, and a restarted managed worker can keep using `--resume`.
 */
export class ClaudeSessionStore {
  constructor(dir, logger = console) {
    this.dir = dir
    this.file = join(dir, 'sessions.json')
    this.logger = logger
    this.entries = new Map()
    this.#load()
  }

  #load() {
    let text
    try {
      text = readFileSync(this.file, 'utf8')
    } catch (error) {
      if (error?.code !== 'ENOENT') {
        this.logger?.debug?.(`claude-hub-bridge: cannot read session state: ${messageOf(error)}`)
      }
      return
    }
    try {
      const parsed = JSON.parse(text)
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return
      for (const [sessionId, entry] of Object.entries(parsed)) {
        const claudeSessionId =
          typeof entry === 'string' ? entry : typeof entry?.claudeSessionId === 'string' ? entry.claudeSessionId : ''
        const trimmed = claudeSessionId.trim()
        if (trimmed !== '') this.entries.set(sessionId, trimmed)
      }
    } catch (error) {
      this.logger?.debug?.(`claude-hub-bridge: ignoring corrupt session state: ${messageOf(error)}`)
    }
  }

  #save() {
    try {
      mkdirSync(this.dir, { recursive: true })
      const payload = {}
      for (const [sessionId, claudeSessionId] of this.entries) {
        payload[sessionId] = { claudeSessionId, updated_at: Date.now() }
      }
      const temporary = `${this.file}.${process.pid}.${Math.random().toString(16).slice(2)}.tmp`
      writeFileSync(temporary, `${JSON.stringify(payload, null, 2)}\n`, 'utf8')
      renameSync(temporary, this.file)
    } catch (error) {
      this.logger?.warn?.(`claude-hub-bridge: cannot persist session state: ${messageOf(error)}`)
    }
  }

  get(sessionId) {
    return this.entries.get(sessionId) ?? null
  }

  set(sessionId, claudeSessionId) {
    if (typeof sessionId !== 'string' || sessionId === '') return
    if (typeof claudeSessionId !== 'string' || claudeSessionId.trim() === '') return
    const trimmed = claudeSessionId.trim()
    if (this.entries.get(sessionId) === trimmed) return
    this.entries.set(sessionId, trimmed)
    this.#save()
  }

  delete(sessionId) {
    if (this.entries.delete(sessionId)) this.#save()
  }
}

export class ClaudeBridgeWorker {
  constructor({ config = DEFAULT_CONFIG, runtime = {} } = {}) {
    this.config = normalizeConfig(config)
    this.runtime = runtime
    this.logger = runtime.logger ?? console
    this.client = new HubClient({
      baseUrl: this.config.baseUrl,
      fetchImpl: runtime.fetchImpl ?? globalThis.fetch,
    })
    this.now = runtime.now ?? Date.now
    this.randomUUID = runtime.randomUUID ?? randomUUID
    this.usageReporter = new ClaudeUsageReporter({ client: this.client, logger: this.logger })
    this.sessionStore = new ClaudeSessionStore(runtime.stateDir ?? this.config.stateDir, this.logger)
    this._mcpDir = null

    this._abort = new AbortController()
    this.signal = this._abort.signal
    this.cursor = 0
    this.packages = new Map()
    this.initiatives = new Map()
    this.records = new Map()
    this.queues = new Map()
    this.promptedSessions = new Set()
    this.globallyPaused = false
    this.started = false
    this.stopped = false
    this._initialSyncComplete = false
    this._reconcilePromise = null
    this._reconcileQueued = false
    this._stopPromise = null
    this._runs = new Set()
    this._sseAbort = null
    this._sseGeneration = 0
    this.connection = {
      state: 'disconnected',
      lastError: null,
      lastConnectedAt: null,
      lastDisconnectedAt: null,
      disconnects: 0,
    }
  }

  start() {
    if (this.started) return
    this.started = true
    if (this.stopped) return
    this.#startSse()
  }

  async stop() {
    if (this._stopPromise) return this._stopPromise
    this.stopped = true
    this._abort.abort()
    this._sseAbort?.abort()
    this.connection.state = 'disconnected'
    this._stopPromise = (async () => {
      await Promise.allSettled(this.#stopAllRuns())
      await Promise.allSettled([...this.queues.values(), ...this._runs])
      // A queued reconciliation may have spawned a run between the first pass
      // and the abort taking effect; make sure nothing survives stop().
      await Promise.allSettled(this.#stopAllRuns())
      for (const record of [...this.records.values()]) {
        if (record.rotationTimer) clearTimeout(record.rotationTimer)
        this.#cleanupMcpConfig(record)
        // Keep persisted Claude session metadata for ACTIVE sessions: a
        // restarted managed worker can resume the same Claude CLI session and
        // Hub session.
      }
      this.#removeMcpDir()
    })()
    return this._stopPromise
  }

  #stopAllRuns() {
    const tasks = []
    for (const record of this.records.values()) {
      if (record.rotationTimer) {
        clearTimeout(record.rotationTimer)
        record.rotationTimer = null
      }
      const run = record.run
      if (!run) continue
      record.run = null
      record.busy = false
      tasks.push(
        Promise.resolve()
          .then(() => run.stop({ graceMs: this.config.shutdownGraceMs }))
          .catch(() => {}),
      )
    }
    return tasks
  }

  #startSse() {
    const generation = ++this._sseGeneration
    const controller = new AbortController()
    this._sseAbort = controller
    const signal = AbortSignal.any([this.signal, controller.signal])
    const sse = new SseReconnector({
      baseUrl: this.config.baseUrl,
      client: CLAUDE_SSE_CLIENT,
      fetchImpl: async (url, init) => {
        const response = await this.client.fetchImpl(url, init)
        if (response?.ok && generation === this._sseGeneration) {
          this.connection.state = 'connected'
          this.connection.lastConnectedAt = this.now()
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
        this.connection.lastDisconnectedAt = this.now()
        this.connection.disconnects += 1
        if (!this.signal.aborted) {
          this.logger?.debug?.(
            `claude-hub-bridge: SSE disconnected (attempt ${info?.attempt ?? '?'}): ${messageOf(error)}`,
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
          this.logger?.error?.(
            `claude-hub-bridge: SSE loop stopped unexpectedly: ${messageOf(error)}`,
          )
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
      sessions: [...this.records.values()]
        .filter((record) => record.sessionId)
        .map((record) => ({
          workPackageId: record.id,
          sessionId: record.sessionId,
          claudeSessionId: record.claudeSessionId,
          running: Boolean(record.run),
          busy: record.busy,
          totalTokens:
            record.baseTokens +
            (record.sessionId ? this.usageReporter.totalTokens(record.sessionId) : 0),
        })),
    }
  }

  #logWarning(message, error) {
    if (this.signal.aborted) return
    this.logger?.warn?.(`claude-hub-bridge: ${message}: ${messageOf(error)}`)
  }

  #upsertPackage(pkg) {
    if (!pkg || !Number.isFinite(Number(pkg.id))) return
    const normalized = { ...pkg, id: Number(pkg.id) }
    this.packages.set(normalized.id, normalized)
    const record = this.records.get(normalized.id)
    if (record) record.pkg = normalized
  }

  #record(wpId) {
    let record = this.records.get(wpId)
    if (!record) {
      record = {
        id: wpId,
        pkg: this.packages.get(wpId),
        sessionId: null,
        claudeSessionId: null,
        initModel: null,
        mcpConfigPath: null,
        run: null,
        busy: false,
        lastIdleAt: 0,
        lastExitAt: 0,
        lastTriggerEventId: 0,
        triggerBaselineReady: false,
        pendingTriggerId: 0,
        rotatingSessionId: null,
        rotationTimer: null,
        baseTokens: 0,
        usageCounter: 0,
        runCounter: 0,
        reportChain: Promise.resolve(),
      }
      this.records.set(wpId, record)
    }
    return record
  }

  #runExclusive(wpId, operation) {
    const previous = this.queues.get(wpId) ?? Promise.resolve()
    const run = previous.catch(() => {}).then(operation)
    const tail = run.catch((error) => {
      this.#logWarning(`work package ${wpId} background task failed`, error)
    })
    this.queues.set(wpId, tail)
    void tail.finally(() => {
      if (this.queues.get(wpId) === tail) this.queues.delete(wpId)
    })
    return run
  }

  #modelFor(record) {
    if (record.initModel) return record.initModel
    if (this.config.model) return this.config.model
    const pkg = record.pkg ?? this.packages.get(record.id)
    return formatModel(pkg?.provider, pkg?.model) ?? 'unknown'
  }

  #prepareMcpConfig(record, pkg) {
    if (!this._mcpDir) {
      mkdirSync(this.config.tempDir, { recursive: true })
      this._mcpDir = mkdtempSync(join(this.config.tempDir, 'agent-hub-claude-bridge-'))
    }
    const safeSession = String(record.sessionId).replace(/[^A-Za-z0-9._-]/g, '_')
    const file = join(this._mcpDir, `mcp-wp${pkg.id}-${safeSession}.json`)
    writeMcpConfigFile(file, {
      agentHubCommand: this.config.agentHubCommand,
      workPackageId: pkg.id,
      sessionId: record.sessionId,
      hubUrl: this.config.baseUrl,
    })
    record.mcpConfigPath = file
    return file
  }

  #cleanupMcpConfig(record) {
    const file = record.mcpConfigPath
    record.mcpConfigPath = null
    if (!file) return
    try {
      rmSync(file, { force: true })
    } catch (error) {
      this.logger?.debug?.(
        `claude-hub-bridge: cannot remove temporary MCP config ${file}: ${messageOf(error)}`,
      )
    }
  }

  #removeMcpDir() {
    if (!this._mcpDir) return
    const dir = this._mcpDir
    this._mcpDir = null
    try {
      rmSync(dir, { recursive: true, force: true })
    } catch (error) {
      this.logger?.debug?.(
        `claude-hub-bridge: cannot remove temporary MCP directory ${dir}: ${messageOf(error)}`,
      )
    }
  }

  #queueUsageFlush(record) {
    if (!record.sessionId) return
    record.reportChain = record.reportChain
      .catch(() => {})
      .then(() => this.#flushUsage(record))
      .catch((error) => {
        this.#logWarning(`usage report for work package ${record.id} failed`, error)
      })
  }

  async #flushUsage(record) {
    const sessionId = record.sessionId
    if (!sessionId) return
    const pkg = record.pkg ?? this.packages.get(record.id)
    const initiativeId = Number(pkg?.initiative_id ?? 0)
    try {
      await this.usageReporter.report({
        workPackageId: record.id,
        initiativeId,
        sessionId,
        signal: this.signal,
      })
    } catch (error) {
      if (!this.signal.aborted) {
        this.#logWarning(`usage report for work package ${record.id} failed`, error)
      }
    }
    const tokenUsed = record.baseTokens + this.usageReporter.totalTokens(sessionId)
    await this.usageReporter.syncSessionToken({
      workPackageId: record.id,
      sessionId,
      tokenUsed,
      signal: this.signal,
    })
  }

  async #beforeConnect() {
    const initial = !this._initialSyncComplete
    await this.reconcile({ initial })
    this._initialSyncComplete = true
  }

  async reconcile({ initial = false } = {}) {
    if (this._reconcilePromise) {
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
    if (Array.isArray(initiatives)) {
      this.initiatives.clear()
      for (const initiative of initiatives) {
        if (initiative && Number.isFinite(Number(initiative.id))) {
          this.initiatives.set(Number(initiative.id), initiative)
        }
      }
    }
    this.globallyPaused = Boolean(status?.globally_paused)
    if (this.globallyPaused) return

    const readyCandidates = list.filter(
      (pkg) => pkg.status === 'READY_FOR_DEV' && claimedByClaude(pkg),
    )
    const allowedToClaim =
      readyCandidates.length === 0 ? false : await this.#seatMayClaim(signal)
    for (const candidate of allowedToClaim ? readyCandidates : []) {
      if (this.signal.aborted) return
      const current = this.packages.get(Number(candidate.id))
      if (!current || current.status !== 'READY_FOR_DEV' || !claimedByClaude(current)) continue
      const initiative = this.initiatives.get(Number(current.initiative_id))
      if (!initiative || initiative.status !== 'ACTIVE') continue
      if (!initiativeAllowsHarness(initiative, CLAUDE_HARNESS)) continue
      const occupied = [...this.packages.values()].filter(
        (pkg) => Number(pkg.initiative_id) === Number(initiative.id) && occupiesSlot(pkg),
      ).length
      if (occupied >= Number(initiative.max_concurrency)) continue
      try {
        const claimed = await this.client.post(
          `/api/work-packages/${current.id}/claim`,
          { harness: CLAUDE_HARNESS },
          { signal },
        )
        this.#upsertPackage(claimed)
        await this.#runExclusive(Number(current.id), () =>
          this.#reconcilePackageLocked(this.packages.get(Number(current.id)) ?? claimed),
        )
      } catch (error) {
        if (this.signal.aborted) return
        this.#logWarning(`claim ${current.code ?? current.id} was not accepted`, error)
      }
    }

    for (const pkg of [...this.packages.values()]
      .filter((item) => item.status === 'IN_DEV' && claimedByClaude(item))
      .sort((a, b) => Number(a.id) - Number(b.id))) {
      if (this.signal.aborted) return
      try {
        await this.#runExclusive(Number(pkg.id), () => this.#reconcilePackageLocked(pkg))
      } catch (error) {
        this.#logWarning(`IN_DEV reconciliation for ${pkg.code ?? pkg.id} failed`, error)
      }
    }
  }

  async #seatMayClaim(signal) {
    try {
      const status = await this.client.get('/api/harness/status', { signal })
      const techLeads = status?.seats?.tech_leads
      if (Array.isArray(techLeads)) {
        return techLeads.some(
          (harness) => String(harness ?? '').trim().toLowerCase() === CLAUDE_HARNESS,
        )
      }
      const legacy = status?.seats?.tech_lead
      if (typeof legacy === 'string' && legacy.trim() !== '') {
        return legacy.trim().toLowerCase() === CLAUDE_HARNESS
      }
      // Older hubs without tech_leads keep the previous single-seat behavior.
      return true
    } catch (error) {
      if (signal?.aborted) throw error
      this.logger?.debug?.(
        `claude-hub-bridge: harness status unavailable, claiming as before: ${messageOf(error)}`,
      )
      return true
    }
  }

  async #sessionsInfo(wpId) {
    const response = await this.client.get(`/api/work-packages/${wpId}/sessions`, {
      signal: this.signal,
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

  #resetSessionState(record, sessionId) {
    if (record.rotationTimer) {
      clearTimeout(record.rotationTimer)
      record.rotationTimer = null
    }
    this.#cleanupMcpConfig(record)
    if (sessionId) {
      this.sessionStore.delete(sessionId)
      this.usageReporter.forget(sessionId)
      this.promptedSessions.delete(sessionId)
    }
    record.sessionId = null
    record.claudeSessionId = null
    record.initModel = null
    record.baseTokens = 0
    record.usageCounter = 0
    record.lastTriggerEventId = 0
    record.triggerBaselineReady = false
    record.pendingTriggerId = 0
    record.rotatingSessionId = null
  }

  async #reconcilePackageLocked(pkg) {
    if (!pkg || this.signal.aborted) return
    const wpId = Number(pkg.id)
    if (!Number.isFinite(wpId) || wpId <= 0) return
    const fresh = this.packages.get(wpId) ?? pkg
    if (fresh.status !== 'IN_DEV') return
    if (!claimedByClaude(fresh)) return
    const record = this.#record(wpId)
    record.pkg = fresh

    if (record.run) return
    if (record.rotatingSessionId) return

    const info = await this.#sessionsInfo(wpId)
    const active = info.activeLead
    if (active) {
      if (!isClaudeSessionHarness(active.harness)) {
        this.logger?.debug?.(
          `claude-hub-bridge: work package ${wpId} has an active non-Claude lead session; leaving it untouched`,
        )
        return
      }
      const sessionId = active.session_id
      if (record.sessionId !== sessionId) {
        this.#resetSessionState(record, record.sessionId)
        record.sessionId = sessionId
        record.claudeSessionId = this.sessionStore.get(sessionId)
        record.baseTokens = Number(active.token_used) || 0
      }
      record.rotatingSessionId = null
      const timeline = await this.client.get(`/api/work-packages/${wpId}/timeline`, {
        signal: this.signal,
      })
      const triggers = Array.isArray(timeline)
        ? timeline.filter((event) => WAKE_TRIGGERS.has(event?.event_type))
        : []
      const latestTrigger = triggers.at(-1) ?? null
      const latestId = Number(latestTrigger?.id ?? 0)
      if (!record.triggerBaselineReady) {
        const startedAt = Number(active.started_at ?? 0)
        const triggerAt = Number(latestTrigger?.created_at ?? 0)
        const pendingId = Number(record.pendingTriggerId ?? 0)
        if (latestTrigger && latestId > 0 && (startedAt === 0 || triggerAt >= startedAt)) {
          await this.#deliverContinuationLocked(record, fresh, {
            events: timeline,
            triggerId: latestId,
            reason: 'recover',
          })
        } else if (pendingId > record.lastTriggerEventId) {
          await this.#deliverContinuationLocked(record, fresh, {
            events: timeline,
            triggerId: pendingId,
            reason: 'recover-pending',
          })
        } else {
          record.lastTriggerEventId = Math.max(record.lastTriggerEventId, latestId)
          record.triggerBaselineReady = true
        }
      } else {
        const triggerId = Math.max(latestId, Number(record.pendingTriggerId ?? 0))
        if (triggerId > record.lastTriggerEventId) {
          await this.#deliverContinuationLocked(record, fresh, {
            events: timeline,
            triggerId,
            reason: 'reconcile',
          })
        }
      }
      return
    }

    // No active lead session: create the successor (with latest handoff
    // injected) or the first Claude session for this claimed package.
    this.#resetSessionState(record, record.sessionId)
    const sessionId = `claude-${wpId}-${this.randomUUID()}`
    await this.client.post(
      `/api/work-packages/${wpId}/sessions`,
      {
        action: 'register',
        harness: CLAUDE_SESSION_HARNESS,
        seat: 'lead',
        status: 'ACTIVE',
        session_id: sessionId,
        token_used: 0,
      },
      { signal: this.signal },
    )
    record.sessionId = sessionId
    record.claudeSessionId = null
    record.initModel = null
    record.baseTokens = 0
    record.lastTriggerEventId = 0
    record.triggerBaselineReady = false
    record.pendingTriggerId = 0
    const [timeline, handoff] = await Promise.all([
      this.client.get(`/api/work-packages/${wpId}/timeline`, { signal: this.signal }),
      this.client.getOptional(`/api/work-packages/${wpId}/handoffs/latest`, {
        signal: this.signal,
      }),
    ])
    const text = buildTaskText({
      workPackage: fresh,
      initiative: this.initiatives.get(Number(fresh.initiative_id)) ?? null,
      handoff,
      events: timeline,
      mode: handoff ? 'handoff' : 'initial',
    })
    await this.#launchRun(record, fresh, {
      mode: 'exec',
      prompt: text,
      reason: handoff ? 'handoff' : 'initial',
    })
    const triggerIds = Array.isArray(timeline)
      ? timeline
          .filter((event) => WAKE_TRIGGERS.has(event?.event_type))
          .map((event) => Number(event?.id))
          .filter(Number.isFinite)
      : []
    record.lastTriggerEventId = Math.max(0, ...triggerIds)
    record.triggerBaselineReady = true
    this.logger?.debug?.(`claude-hub-bridge: started claude session ${sessionId} for ${fresh.code ?? wpId}`)
  }

  async #deliverContinuationLocked(record, pkg, { events, triggerId, reason }) {
    if (!record.sessionId) {
      await this.#reconcilePackageLocked(pkg)
      return
    }
    const text = buildTaskText({
      workPackage: pkg,
      initiative: this.initiatives.get(Number(pkg.initiative_id)) ?? null,
      handoff: null,
      events,
      mode: 'continue',
    })
    const mode = record.claudeSessionId ? 'resume' : 'exec'
    await this.#launchRun(record, pkg, { mode, prompt: text, reason })
    if (Number.isFinite(triggerId) && triggerId > 0) {
      record.lastTriggerEventId = Math.max(record.lastTriggerEventId, triggerId)
    }
    record.pendingTriggerId = 0
    record.triggerBaselineReady = true
  }

  async #launchRun(record, pkg, { mode, prompt, reason }) {
    if (this.stopped || this.signal.aborted) {
      throw new Error('claude-hub-bridge worker is stopping')
    }
    if (!pkg.worktree_path) {
      throw new Error(`work package ${pkg.code ?? pkg.id} has no worktree_path`)
    }
    if (!record.sessionId) {
      throw new Error(`work package ${record.id} has no registered session`)
    }
    if (record.run) {
      throw new Error(`work package ${record.id} already has an active claude run`)
    }
    const useResume =
      mode === 'resume' && typeof record.claudeSessionId === 'string' && record.claudeSessionId !== ''
    const mcpConfigPath = this.#prepareMcpConfig(record, pkg)
    let claudeArgs
    let launch
    try {
      claudeArgs = buildClaudeArgs({
        mcpConfigPath,
        permissionMode: this.config.permissionMode,
        systemPrompt: UNATTENDED_SYSTEM_PROMPT,
        model: this.config.model,
        effort: this.config.effort,
        resumeSessionId: useResume ? record.claudeSessionId : null,
      })
      launch = resolveClaudeLaunch(this.config, {
        platform: this.runtime.platform ?? process.platform,
        env: this.runtime.env ?? process.env,
        exists: this.runtime.exists ?? existsSync,
        execPath: this.runtime.execPath ?? process.execPath,
        args: claudeArgs,
      })
    } catch (error) {
      this.#cleanupMcpConfig(record)
      throw error
    }
    const env = {
      ...process.env,
      ...(this.runtime.childEnv ?? {}),
      AGENT_HUB_WORK_PACKAGE_ID: String(pkg.id),
      AGENT_HUB_INITIATIVE_ID: String(pkg.initiative_id),
      AGENT_HUB_SESSION_ID: record.sessionId,
      AGENT_HUB_BASE_URL: this.config.baseUrl,
      AGENT_HUB_WORKTREE_PATH: String(pkg.worktree_path),
    }
    record.runCounter += 1
    const runId = record.runCounter
    const spawnImpl = this.runtime.spawnImpl ?? spawn
    let run
    run = new ClaudeProcess({
      command: launch.command,
      args: [...launch.prefixArgs],
      cwd: pkg.worktree_path,
      env,
      spawnImpl,
      logger: this.logger,
      windowsVerbatimArguments: Boolean(launch.windowsVerbatimArguments),
      graceMs: this.config.shutdownGraceMs,
      onEvent: (event) => this.#onClaudeEvent(record, run, runId, event),
      onStderr: (line) => this.logger?.debug?.(`claude-hub-bridge: claude stderr: ${line}`),
      onMalformed: (error, line) =>
        this.logger?.debug?.(
          `claude-hub-bridge: malformed claude JSONL ignored: ${messageOf(error)} (${String(line).slice(0, 120)})`,
        ),
      onExit: (info) => this.#onRunExit(record, run, info),
    })
    record.run = run
    record.busy = true
    record.lastIdleAt = 0
    run.start(prompt)
    this.logger?.debug?.(
      `claude-hub-bridge: launched claude ${useResume ? `--resume ${record.claudeSessionId}` : 'fresh session'} for work package ${record.id} (${reason})`,
    )
  }

  #onClaudeEvent(record, run, runId, event) {
    if (record.run !== run) return
    const type = event?.type
    if (type === 'system') {
      const claudeSessionId = sessionIdFromEvent(event)
      if (claudeSessionId) {
        record.claudeSessionId = claudeSessionId
        if (record.sessionId) this.sessionStore.set(record.sessionId, claudeSessionId)
        const initModel = modelFromInitEvent(event)
        if (initModel) record.initModel = initModel
        this.logger?.debug?.(
          `claude-hub-bridge: Claude session ${claudeSessionId} initialized for work package ${record.id}`,
        )
      }
      return
    }
    if (type === 'assistant') {
      // assistant.message.usage can be all zeros behind proxies; usage is only
      // sourced from the final `result` event.
      return
    }
    if (type === 'result') {
      const sessionId = record.sessionId
      if (
        sessionId &&
        typeof event?.session_id === 'string' &&
        event.session_id.trim() !== '' &&
        !record.claudeSessionId
      ) {
        record.claudeSessionId = event.session_id.trim()
        this.sessionStore.set(sessionId, record.claudeSessionId)
      }
      const usage = resultUsageFromEvent(event)
      if (usage && sessionId) {
        const folder = this.usageReporter.folder(sessionId)
        if (usage.modelUsage) {
          if (folder.addExact(usage.modelUsage)) this.#queueUsageFlush(record)
        } else if (usage.usage) {
          record.usageCounter += 1
          const key = `${sessionId}:run-${runId}:result-${record.usageCounter}`
          if (folder.addFallback({ key, model: this.#modelFor(record), usage: usage.usage })) {
            this.#queueUsageFlush(record)
          }
        }
      }
      if (event?.is_error === true || (event?.subtype && event.subtype !== 'success')) {
        const detail =
          event?.error?.message ??
          (typeof event?.result === 'string' ? event.result : '') ??
          JSON.stringify(event ?? {}).slice(0, 300)
        this.logger?.warn?.(
          `claude-hub-bridge: claude result ${event?.subtype ?? 'error'} for work package ${record.id}: ${detail}`,
        )
      }
      return
    }
    if (type === 'error') {
      const detail = event?.error?.message ?? event?.message ?? JSON.stringify(event ?? {}).slice(0, 300)
      this.logger?.warn?.(`claude-hub-bridge: claude ${type} for work package ${record.id}: ${detail}`)
    }
  }

  #onRunExit(record, run, info) {
    if (record.run !== run) return
    record.run = null
    record.busy = false
    this.#cleanupMcpConfig(record)
    record.lastIdleAt = this.now()
    record.lastExitAt = this.now()
    if (info?.error) {
      this.logger?.warn?.(
        `claude-hub-bridge: claude process error for work package ${record.id}: ${messageOf(info.error)}`,
      )
    } else if (info?.code !== 0) {
      this.logger?.debug?.(
        `claude-hub-bridge: claude exited for work package ${record.id} (code ${info?.code ?? 'null'}, signal ${info?.signal ?? 'null'})`,
      )
    }
    void this.#runExclusive(record.id, () => this.#handleRunExitLocked(record)).catch((error) => {
      this.#logWarning(`converge after claude exit for ${record.id} failed`, error)
    })
  }

  async #handleRunExitLocked(record) {
    if (this.stopped || this.signal.aborted) return
    await record.reportChain.catch(() => {})
    if (this.stopped || this.signal.aborted) return
    if (record.rotatingSessionId) {
      if (record.sessionId === record.rotatingSessionId) {
        await this.#finalizeRotationLocked(record, record.rotatingSessionId)
      }
      return
    }
    let pkg
    try {
      pkg = await this.client.get(`/api/work-packages/${record.id}`, { signal: this.signal })
    } catch (error) {
      if (error instanceof HubHttpError && error.status === 404) {
        this.#dropRecord(record.id)
        return
      }
      this.#logWarning(`refetch after claude exit for ${record.id} failed`, error)
      return
    }
    this.#upsertPackage(pkg)
    record.pkg = pkg
    if (pkg.status === 'DONE' || pkg.status === 'CANCELLED') {
      this.#dropRecord(record.id)
      return
    }
    await this.#maybeRotateLocked(record, pkg, 'run_exit')
    if (record.run || record.rotatingSessionId || this.stopped || this.signal.aborted) return
    if (pkg.status !== 'IN_DEV' || !claimedByClaude(pkg)) return
    const timeline = await this.client.get(`/api/work-packages/${record.id}/timeline`, {
      signal: this.signal,
    })
    const triggers = Array.isArray(timeline)
      ? timeline.filter((event) => WAKE_TRIGGERS.has(event?.event_type))
      : []
    const latestTrigger = triggers.at(-1) ?? null
    const triggerId = Math.max(
      Number(latestTrigger?.id ?? 0),
      Number(record.pendingTriggerId ?? 0),
    )
    if (triggerId > record.lastTriggerEventId) {
      await this.#deliverContinuationLocked(record, pkg, {
        events: timeline,
        triggerId,
        reason: latestTrigger?.event_type ?? 'pending',
      })
    } else {
      record.triggerBaselineReady = true
    }
  }

  async #maybeRotateLocked(record, pkg, boundary) {
    const sessionId = record.sessionId
    if (!sessionId) return { skipped: 'no-session' }
    if (this.stopped || this.signal.aborted) return { skipped: 'stopped' }
    if (record.run) return { skipped: 'running' }
    if (record.rotatingSessionId) return { skipped: 'rotating' }
    if (this.promptedSessions.has(sessionId)) return { skipped: 'already-prompted' }
    if (ROTATION_BLOCKED_STATUSES.has(pkg.status)) {
      return { skipped: 'status', status: pkg.status }
    }
    await record.reportChain.catch(() => {})
    if (record.sessionId !== sessionId) return { skipped: 'session-changed' }
    const tokenUsed = record.baseTokens + this.usageReporter.totalTokens(sessionId)
    if (!this.stopped && !this.signal.aborted) {
      await this.usageReporter.syncSessionToken({
        workPackageId: record.id,
        sessionId,
        tokenUsed,
        signal: this.signal,
      })
    }
    let listing
    try {
      listing = await this.client.get(`/api/work-packages/${record.id}/sessions`, {
        signal: this.signal,
      })
    } catch (error) {
      if (error instanceof HubHttpError && error.status === 404) return { skipped: 'inactive' }
      throw error
    }
    const rows = Array.isArray(listing?.sessions) ? listing.sessions : []
    const sessionRow = rows.find((item) => item.session_id === sessionId)
    if (!sessionRow || sessionRow.status !== 'ACTIVE') return { skipped: 'inactive' }
    if (!listing?.should_rotate) return { prompted: false, tokenUsed }
    if (record.run || record.sessionId !== sessionId || record.rotatingSessionId) {
      return { skipped: 'session-changed' }
    }
    const rounds = Number(sessionRow.rounds_in_session) || 0
    const text = buildRotationText({
      workPackage: pkg,
      tokenUsed,
      rounds,
      threshold: `${this.config.handoffTokenThreshold} tokens / ${this.config.handoffRoundThreshold} rounds`,
    })
    this.promptedSessions.add(sessionId)
    try {
      const mode = record.claudeSessionId ? 'resume' : 'exec'
      await this.#launchRun(record, pkg, {
        mode,
        prompt: text,
        reason: `rotation:${boundary ?? 'unknown'}`,
      })
    } catch (error) {
      this.promptedSessions.delete(sessionId)
      throw error
    }
    return { prompted: true, tokenUsed, rounds }
  }

  #scheduleRotationFallback(record, sessionId) {
    if (record.rotationTimer) clearTimeout(record.rotationTimer)
    const timer = setTimeout(() => {
      record.rotationTimer = null
      void this.#runExclusive(record.id, async () => {
        if (this.stopped || this.signal.aborted) return
        if (record.rotatingSessionId !== sessionId) return
        if (record.sessionId !== sessionId) return
        const run = record.run
        if (run) {
          record.run = null
          record.busy = false
          try {
            await run.stop({ graceMs: this.config.shutdownGraceMs })
          } catch (error) {
            this.#logWarning(`stopping rotating claude run for ${record.id} failed`, error)
          }
        }
        await this.#finalizeRotationLocked(record, sessionId)
      }).catch((error) => {
        this.#logWarning(`rotation fallback for ${record.id} failed`, error)
      })
    }, this.config.rotationGraceMs)
    timer.unref?.()
    record.rotationTimer = timer
  }

  async #finalizeRotationLocked(record, sessionId) {
    if (record.sessionId !== sessionId) return
    if (record.rotationTimer) {
      clearTimeout(record.rotationTimer)
      record.rotationTimer = null
    }
    await record.reportChain.catch(() => {})
    if (record.sessionId !== sessionId) return
    const run = record.run
    if (run) {
      record.run = null
      record.busy = false
      try {
        await run.stop({ graceMs: this.config.shutdownGraceMs })
      } catch (error) {
        this.#logWarning(`stopping rotating claude run for ${record.id} failed`, error)
      }
    }
    this.#cleanupMcpConfig(record)
    this.sessionStore.delete(sessionId)
    this.usageReporter.forget(sessionId)
    this.promptedSessions.delete(sessionId)
    record.rotatingSessionId = null
    record.sessionId = null
    record.claudeSessionId = null
    record.initModel = null
    record.baseTokens = 0
    record.usageCounter = 0
    record.lastTriggerEventId = 0
    record.triggerBaselineReady = false
    record.pendingTriggerId = 0
    record.run = null
    record.busy = false
    this.records.delete(record.id)
    this.logger?.debug?.(
      `claude-hub-bridge: rotated claude session ${sessionId} for work package ${record.id}`,
    )
    await this.#reconcilePackageAfterRotation(record.id)
  }

  async #reconcilePackageAfterRotation(wpId) {
    let pkg
    try {
      pkg = await this.client.get(`/api/work-packages/${wpId}`, { signal: this.signal })
    } catch (error) {
      if (error instanceof HubHttpError && error.status === 404) return
      throw error
    }
    this.#upsertPackage(pkg)
    if (pkg.status === 'IN_DEV' && claimedByClaude(pkg)) {
      await this.#reconcilePackageLocked(pkg)
    }
  }

  #dropRecord(wpId) {
    const record = this.records.get(wpId)
    if (!record) return
    if (record.rotationTimer) {
      clearTimeout(record.rotationTimer)
      record.rotationTimer = null
    }
    this.#cleanupMcpConfig(record)
    const sessionId = record.sessionId
    if (sessionId) {
      this.sessionStore.delete(sessionId)
      this.usageReporter.forget(sessionId)
      this.promptedSessions.delete(sessionId)
    }
    record.run = null
    record.busy = false
    this.records.delete(wpId)
  }

  async #handleGateEvent(event, eventId) {
    const wpId = Number(event?.work_package_id)
    if (!Number.isFinite(wpId)) return
    await this.#runExclusive(wpId, async () => {
      if (this.stopped || this.signal.aborted) return
      const record = this.#record(wpId)
      let pkg
      try {
        pkg = await this.client.get(`/api/work-packages/${wpId}`, { signal: this.signal })
      } catch (error) {
        if (error instanceof HubHttpError && error.status === 404) return
        throw error
      }
      this.#upsertPackage(pkg)
      record.pkg = pkg
      if (!claimedByClaude(pkg)) return

      const type = event?.event_type
      if (type === 'gate_failed') {
        const recentIdle =
          record.lastIdleAt > 0 &&
          this.config.gateEchoWindowMs > 0 &&
          this.now() - record.lastIdleAt < this.config.gateEchoWindowMs
        if (record.busy || recentIdle) {
          if (Number.isFinite(eventId) && eventId > 0) {
            record.lastTriggerEventId = Math.max(record.lastTriggerEventId, eventId)
          }
          record.triggerBaselineReady = true
          this.logger?.debug?.(
            `claude-hub-bridge: suppressed gate_failed echo ${eventId} for work package ${wpId} (claude run already received the hub_submit result)`,
          )
          if (!record.run) {
            await this.#maybeRotateLocked(record, pkg, 'gate_failed').catch((error) =>
              this.#logWarning(`rotation check for ${wpId} failed`, error),
            )
          }
          return
        }
        if (pkg.status === 'IN_DEV') {
          if (!record.sessionId) {
            await this.#reconcilePackageLocked(pkg)
          } else if (!record.run) {
            const timeline = await this.client.get(`/api/work-packages/${wpId}/timeline`, {
              signal: this.signal,
            })
            await this.#deliverContinuationLocked(record, pkg, {
              events: timeline,
              triggerId: Number.isFinite(eventId) ? eventId : 0,
              reason: 'gate_failed',
            })
          }
        } else if (!record.run) {
          await this.#maybeRotateLocked(record, pkg, 'gate_failed')
        }
        return
      }
      // gate_passed: submission moved the package to review; still check the
      // waterline so a session that is about to be reviewed can hand off.
      if (!record.run) await this.#maybeRotateLocked(record, pkg, 'gate_passed')
    })
  }

  async #handleWakeTrigger(event, eventId) {
    const wpId = Number(event?.work_package_id)
    if (!Number.isFinite(wpId) || wpId <= 0) return
    await this.#runExclusive(wpId, async () => {
      if (this.stopped || this.signal.aborted) return
      const record = this.#record(wpId)
      const id = Number.isFinite(eventId) ? eventId : 0
      if (id > 0 && id <= record.lastTriggerEventId) return
      let pkg
      try {
        pkg = await this.client.get(`/api/work-packages/${wpId}`, { signal: this.signal })
      } catch (error) {
        if (error instanceof HubHttpError && error.status === 404) return
        throw error
      }
      this.#upsertPackage(pkg)
      record.pkg = pkg
      if (pkg.status !== 'IN_DEV') return
      if (!claimedByClaude(pkg)) return
      if (!record.sessionId) {
        await this.#reconcilePackageLocked(pkg)
        return
      }
      if (record.run || record.busy || record.rotatingSessionId) {
        if (id > 0) record.pendingTriggerId = Math.max(record.pendingTriggerId, id)
        return
      }
      const timeline = await this.client.get(`/api/work-packages/${wpId}/timeline`, {
        signal: this.signal,
      })
      await this.#deliverContinuationLocked(record, pkg, {
        events: timeline,
        triggerId: id,
        reason: event?.event_type ?? 'wake',
      })
    })
  }

  async #handleRotationEvent(event) {
    const wpId = Number(event?.work_package_id)
    const sessionId = event?.session_id ?? event?.payload?.source_session_id
    if (!Number.isFinite(wpId) || typeof sessionId !== 'string' || sessionId === '') {
      await this.reconcile()
      return
    }
    await this.#runExclusive(wpId, async () => {
      if (this.stopped || this.signal.aborted) return
      const record = this.records.get(wpId)
      if (!record) {
        await this.#reconcilePackageAfterRotation(wpId)
        return
      }
      if (record.sessionId && record.sessionId !== sessionId) return
      if (record.rotatingSessionId && record.rotatingSessionId !== sessionId) return
      record.rotatingSessionId = sessionId
      this.promptedSessions.delete(sessionId)
      if (record.run) {
        this.#scheduleRotationFallback(record, sessionId)
        return
      }
      await this.#finalizeRotationLocked(record, sessionId)
    })
  }

  async #handleTerminal(wpId, reason) {
    if (!Number.isFinite(wpId) || wpId <= 0) return
    await this.#runExclusive(wpId, async () => {
      const record = this.records.get(wpId)
      if (!record) return
      if (record.rotationTimer) {
        clearTimeout(record.rotationTimer)
        record.rotationTimer = null
      }
      const sessionId = record.sessionId
      record.rotatingSessionId = sessionId ?? record.rotatingSessionId
      const run = record.run
      record.run = null
      record.busy = false
      this.#cleanupMcpConfig(record)
      if (sessionId) this.promptedSessions.delete(sessionId)
      if (run) {
        try {
          await run.stop({ graceMs: this.config.shutdownGraceMs })
        } catch (error) {
          this.#logWarning(`closing claude run for ${wpId} after ${reason} failed`, error)
        }
      }
      await record.reportChain.catch(() => {})
      if (sessionId) {
        this.sessionStore.delete(sessionId)
        this.usageReporter.forget(sessionId)
      }
      this.records.delete(wpId)
      this.logger?.debug?.(
        `claude-hub-bridge: closed claude session for work package ${wpId} after ${reason}`,
      )
    })
  }

  async #closeForTerminal(wpId) {
    await this.#handleTerminal(wpId, 'terminal')
  }

  async #onTimelineEvent(event, message) {
    const eventId = Number(message?.id ?? event?.id)
    try {
      if (this.stopped || this.signal.aborted) return
      const type = event?.event_type
      const wpId = Number(event?.work_package_id)
      if (type === 'gate_passed' || type === 'gate_failed') {
        await this.#handleGateEvent(event, eventId)
      } else if (WAKE_TRIGGERS.has(type)) {
        if (
          type === 'decision_resolved' &&
          ['DONE', 'CANCELLED'].includes(String(event?.payload?.status ?? '').toUpperCase())
        ) {
          await this.#closeForTerminal(wpId)
          await this.reconcile()
        } else {
          await this.#handleWakeTrigger(event, eventId)
        }
      } else if (type === 'handoff_saved' || type === 'session_rotated') {
        await this.#handleRotationEvent(event)
      } else if (type === 'work_package_state_changed') {
        const to = String(event?.payload?.to ?? '').toUpperCase()
        if (to === 'READY_FOR_DEV') {
          await this.reconcile()
        } else if (to === 'DONE' || to === 'CANCELLED') {
          await this.#closeForTerminal(wpId)
          await this.reconcile()
        }
      } else if (TERMINAL_EVENT_TYPES.has(type)) {
        await this.#closeForTerminal(wpId)
        await this.reconcile()
      } else if (
        type === 'initiative_resumed' ||
        type === 'initiative_concurrency_updated' ||
        type === 'initiative_routing_updated' ||
        type === 'blueprint_locked' ||
        type === 'work_package_resumed'
      ) {
        await this.reconcile()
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

export function createWorker({ config = DEFAULT_CONFIG, runtime = {} } = {}) {
  return new ClaudeBridgeWorker({ config, runtime })
}

const USAGE = `Usage: node worker.mjs [options]

Connects to Agent Hub (GET /api/events?client=claude_bridge), claims READY_FOR_DEV
work packages when seats.tech_leads includes claude_code, and drives one
\`claude -p --output-format stream-json --strict-mcp-config\` run per turn in the
package worktree (resuming the stored Claude session id for continuations).

Options:
  --base-url <url>       Agent Hub base URL (env AGENT_HUB_BASE_URL / AGENT_HUB_URL)
  --model <model>        Optional Claude model override (env AGENT_HUB_CLAUDE_MODEL / AGENT_HUB_MODEL)
  --effort <level>       Optional Claude effort override (env AGENT_HUB_CLAUDE_EFFORT / AGENT_HUB_THINKING_EFFORT)
  --permission-mode <m>  bypassPermissions|acceptEdits|auto|dontAsk (default bypassPermissions)
  --claude-command <cmd> Override claude executable (env AGENT_HUB_CLAUDE_CMD)
  --agent-hub <cmd>      agent-hub executable for MCP (env AGENT_HUB_CLI_PATH)
  --state-dir <dir>      Claude session metadata directory (env AGENT_HUB_CLAUDE_STATE_DIR)
  --temp-dir <dir>       Base temporary directory for per-run MCP configs (env AGENT_HUB_CLAUDE_TEMP_DIR)
  -h, --help             Show this help

Other env: AGENT_HUB_CLAUDE_CMD_ARGS (JSON string array),
AGENT_HUB_HANDOFF_TOKEN_THRESHOLD, AGENT_HUB_HANDOFF_ROUND_THRESHOLD,
AGENT_HUB_RECONNECT_BASE_MS, AGENT_HUB_RECONNECT_MAX_MS,
AGENT_HUB_SHUTDOWN_GRACE_MS, AGENT_HUB_ROTATION_GRACE_MS, AGENT_HUB_GATE_ECHO_MS.`

async function main() {
  let config
  try {
    config = loadWorkerConfig(process.env, process.argv.slice(2))
  } catch (error) {
    console.error(`claude-hub-bridge: ${messageOf(error)}`)
    process.exitCode = 2
    return
  }
  if (config.help) {
    console.error(USAGE)
    return
  }
  const worker = new ClaudeBridgeWorker({ config })
  let shuttingDown = false
  const shutdown = (signal) => {
    if (shuttingDown) return
    shuttingDown = true
    console.error(`claude-hub-bridge: received ${signal}, shutting down`)
    const force = setTimeout(() => process.exit(1), config.shutdownGraceMs + 3000)
    force.unref?.()
    worker
      .stop()
      .catch((error) => console.error(`claude-hub-bridge: stop failed: ${messageOf(error)}`))
      .finally(() => process.exit(0))
  }
  process.on('SIGINT', () => shutdown('SIGINT'))
  process.on('SIGTERM', () => shutdown('SIGTERM'))
  if (process.env.AGENT_HUB_MANAGED_BY_HUB === '1') {
    // Hub-managed mode: the Hub keeps the write end of our stdin pipe open as
    // a parent lifeline. When the Hub dies the kernel closes that end, so EOF
    // must trigger an orderly shutdown. Manual runs keep their old behavior.
    const onStdinEof = () => shutdown('stdin EOF')
    process.stdin.on('end', onStdinEof)
    process.stdin.on('close', onStdinEof)
    process.stdin.resume()
  }
  worker.start()
  console.error(`claude-hub-bridge: worker started for ${config.baseUrl}`)
}

const isMain =
  typeof process.argv[1] === 'string' &&
  import.meta.url === pathToFileURL(process.argv[1]).href

if (isMain) {
  main().catch((error) => {
    console.error(`claude-hub-bridge: fatal: ${messageOf(error)}`)
    process.exitCode = 1
  })
}

export { DEFAULT_CONFIG } from './lib/config.js'
export {
  buildClaudeArgs,
  buildMcpConfig,
  claudeMcpArgs,
  resolveClaudeLaunch,
} from './lib/claude-runner.js'
