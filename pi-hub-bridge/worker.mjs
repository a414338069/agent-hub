#!/usr/bin/env node
import { randomUUID } from 'node:crypto'
import { existsSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { DEFAULT_CONFIG, loadWorkerConfig, normalizeConfig } from './lib/config.js'
import { HubClient, HubHttpError } from './lib/http.js'
import {
  buildRotationText,
  buildTaskText,
} from './lib/messages.js'
import { RpcClient } from './lib/rpc-client.js'
import { SseReconnector, abortableSleep } from './lib/sse.js'
import { UsageFolder, formatModel } from './lib/usage.js'

export const PI_HARNESS = 'pi_agent'
export const PI_SSE_CLIENT = 'pi_bridge'
export const PI_SESSION_HARNESS = 'pi'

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

// A gate_failed SSE frame that arrives while this session is busy (or right
// after it became idle) is the echo of the hub_submit POST that the current
// agent turn already received as a tool result; queueing it again would make
// the model repeat the same work. External failures while idle still wake it.
const GATE_FAILED_ECHO_WINDOW_MS = 15_000

const DEFAULT_EXTENSION_PATH = fileURLToPath(new URL('./index.js', import.meta.url))

function messageOf(error) {
  return error?.message ?? String(error)
}

export function claimedByPi(pkg) {
  const claimed = pkg?.claimed_harness
  if (claimed === undefined || claimed === null) return true
  const value = String(claimed).trim().toLowerCase()
  return value === '' || value === PI_HARNESS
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

export function isPiSessionHarness(harness) {
  if (harness === undefined || harness === null) return true
  const value = String(harness).trim().toLowerCase()
  return value === '' || value === 'pi' || value === PI_HARNESS || value === PI_SSE_CLIENT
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

function findOnPath(names) {
  const raw = process.env.PATH ?? process.env.Path ?? ''
  const dirs = raw.split(process.platform === 'win32' ? ';' : ':')
  for (const dir of dirs) {
    const trimmed = dir.trim().replace(/^"|"$/g, '')
    if (trimmed === '') continue
    for (const name of names) {
      const candidate = join(trimmed, name)
      if (existsSync(candidate)) return candidate
    }
  }
  return null
}

/**
 * Resolve how to launch Pi. On Windows Node 24 refuses to spawn `pi.cmd`
 * directly (EINVAL/ENOENT), so an npm-global `pi.cmd` shim is resolved to its
 * JavaScript CLI entry and run with this Node binary. AGENT_HUB_PI_CMD still
 * overrides everything, and tests inject `piCommand` + `piCommandArgs`.
 */
export function resolvePiLaunch(config, platform = process.platform) {
  if (config.piCommand) {
    return { command: config.piCommand, prefixArgs: [...config.piCommandArgs] }
  }
  if (platform === 'win32') {
    const raw = process.env.PATH ?? process.env.Path ?? ''
    for (const dir of raw.split(';')) {
      const trimmed = dir.trim().replace(/^"|"$/g, '')
      if (trimmed === '') continue
      const cmd = join(trimmed, 'pi.cmd')
      if (existsSync(cmd)) {
        const cli = join(
          trimmed,
          'node_modules',
          '@earendil-works',
          'pi-coding-agent',
          'dist',
          'bundle',
          'cli.js',
        )
        if (existsSync(cli)) {
          return { command: process.execPath, prefixArgs: [cli, ...config.piCommandArgs] }
        }
      }
      const exe = join(trimmed, 'pi.exe')
      if (existsSync(exe)) return { command: exe, prefixArgs: [...config.piCommandArgs] }
    }
    return {
      command: 'cmd.exe',
      prefixArgs: ['/d', '/s', '/c', 'pi', ...config.piCommandArgs],
    }
  }
  return { command: 'pi', prefixArgs: [...config.piCommandArgs] }
}

function buildPiArgs({ prefixArgs, extensionPath, sessionId, model, thinking }) {
  const args = [
    ...prefixArgs,
    '--mode',
    'rpc',
    '--extension',
    extensionPath,
    '--session-id',
    sessionId,
    '--approve',
  ]
  if (model?.provider) args.push('--provider', model.provider)
  if (model?.model) args.push('--model', model.model)
  if (thinking) args.push('--thinking', thinking)
  // Same-host dual-seat isolation: the delivery child must never call the
  // reviewer-seat agent-hub MCP tools; the extension keeps the 4 delivery
  // hub_* tools, and every other MCP server stays available.
  args.push('--exclude-tools', 'mcp__agent-hub__*')
  return args
}

export class PiBridgeWorker {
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
    this.rpcFactory =
      runtime.rpcFactory ??
      ((options) => new RpcClient({ ...options, spawnImpl: runtime.spawnImpl }))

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
      await Promise.allSettled(this.#stopAllChildren())
      await Promise.allSettled([...this.queues.values(), ...this._runs])
      // A queued reconciliation may have spawned a child between the first
      // pass and the abort taking effect; make sure nothing survives stop().
      await Promise.allSettled(this.#stopAllChildren())
    })()
    return this._stopPromise
  }

  #stopAllChildren() {
    const tasks = []
    for (const record of this.records.values()) {
      const child = record.child
      if (!child) continue
      record.child = null
      record.busy = false
      tasks.push(
        Promise.resolve()
          .then(() => child.stop({ graceMs: this.config.shutdownGraceMs }))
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
      client: PI_SSE_CLIENT,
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
            `pi-hub-bridge: SSE disconnected (attempt ${info?.attempt ?? '?'}): ${messageOf(error)}`,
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
          this.logger?.error?.(`pi-hub-bridge: SSE loop stopped unexpectedly: ${messageOf(error)}`)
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
          running: Boolean(record.child),
          busy: record.busy,
          totalTokens: record.baseTokens + record.usage.totalTokens(),
        })),
    }
  }

  #logWarning(message, error) {
    if (this.signal.aborted) return
    this.logger?.warn?.(`pi-hub-bridge: ${message}: ${messageOf(error)}`)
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
        child: null,
        busy: false,
        lastIdleAt: 0,
        lastExitAt: 0,
        lastTriggerEventId: 0,
        triggerBaselineReady: false,
        rotatingSessionId: null,
        usage: new UsageFolder(),
        baseTokens: 0,
        usageCounter: 0,
        sawMessageEndForTurn: false,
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
      (pkg) => pkg.status === 'READY_FOR_DEV' && claimedByPi(pkg),
    )
    const allowedToClaim =
      readyCandidates.length === 0 ? false : await this.#seatMayClaim(signal)
    for (const candidate of allowedToClaim ? readyCandidates : []) {
      if (this.signal.aborted) return
      const current = this.packages.get(Number(candidate.id))
      if (!current || current.status !== 'READY_FOR_DEV' || !claimedByPi(current)) continue
      const initiative = this.initiatives.get(Number(current.initiative_id))
      if (!initiative || initiative.status !== 'ACTIVE') continue
      if (!initiativeAllowsHarness(initiative, PI_HARNESS)) continue
      const occupied = [...this.packages.values()].filter(
        (pkg) => Number(pkg.initiative_id) === Number(initiative.id) && occupiesSlot(pkg),
      ).length
      if (occupied >= Number(initiative.max_concurrency)) continue
      try {
        const claimed = await this.client.post(
          `/api/work-packages/${current.id}/claim`,
          { harness: PI_HARNESS },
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
      .filter((item) => item.status === 'IN_DEV' && claimedByPi(item))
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
          (harness) => String(harness ?? '').trim().toLowerCase() === PI_HARNESS,
        )
      }
      const legacy = status?.seats?.tech_lead
      if (typeof legacy === 'string' && legacy.trim() !== '') {
        return legacy.trim().toLowerCase() === PI_HARNESS
      }
      // Older hubs without tech_leads keep the previous single-seat behavior.
      return true
    } catch (error) {
      if (signal?.aborted) throw error
      this.logger?.debug?.(
        `pi-hub-bridge: harness status unavailable, claiming as before: ${messageOf(error)}`,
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

  async #reconcilePackageLocked(pkg) {
    if (!pkg || this.signal.aborted) return
    const wpId = Number(pkg.id)
    if (!Number.isFinite(wpId) || wpId <= 0) return
    const fresh = this.packages.get(wpId) ?? pkg
    if (fresh.status !== 'IN_DEV') return
    if (!claimedByPi(fresh)) return
    const record = this.#record(wpId)
    record.pkg = fresh

    if (record.child) {
      const timeline = await this.client.get(`/api/work-packages/${wpId}/timeline`, {
        signal: this.signal,
      })
      const triggers = Array.isArray(timeline)
        ? timeline.filter((event) => WAKE_TRIGGERS.has(event?.event_type))
        : []
      const latestTrigger = triggers.at(-1) ?? null
      const latestId = Number(latestTrigger?.id ?? 0)
      if (!record.triggerBaselineReady) {
        if (latestTrigger && latestId > 0) {
          await this.#deliverContinuationLocked(record, fresh, {
            events: timeline,
            triggerId: latestId,
            reason: 'recover',
          })
        } else {
          const handoff = await this.client.getOptional(
            `/api/work-packages/${wpId}/handoffs/latest`,
            { signal: this.signal },
          )
          const text = buildTaskText({
            workPackage: fresh,
            initiative: this.initiatives.get(Number(fresh.initiative_id)) ?? null,
            handoff,
            events: timeline,
            mode: handoff ? 'handoff' : 'initial',
          })
          await this.#sendPrompt(record, text, { reason: 'initial-retry' })
          record.lastTriggerEventId = Math.max(record.lastTriggerEventId, latestId)
          record.triggerBaselineReady = true
        }
      } else if (latestId > record.lastTriggerEventId) {
        await this.#deliverContinuationLocked(record, fresh, {
          events: timeline,
          triggerId: latestId,
          reason: 'reconcile',
        })
      }
      return
    }

    const info = await this.#sessionsInfo(wpId)
    const active = info.activeLead
    if (active) {
      if (!isPiSessionHarness(active.harness)) {
        this.logger?.debug?.(
          `pi-hub-bridge: work package ${wpId} has an active non-Pi lead session; leaving it untouched`,
        )
        return
      }
      const sessionId = active.session_id
      record.sessionId = sessionId
      record.rotatingSessionId = null
      await this.#ensureChild(record, fresh, sessionId, {
        baseTokens: Number(active.token_used) || 0,
      })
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
        if (latestTrigger && latestId > 0 && (startedAt === 0 || triggerAt >= startedAt)) {
          await this.#deliverContinuationLocked(record, fresh, {
            events: timeline,
            triggerId: latestId,
            reason: 'recover',
          })
        } else {
          record.lastTriggerEventId = Math.max(record.lastTriggerEventId, latestId)
          record.triggerBaselineReady = true
        }
      } else if (latestId > record.lastTriggerEventId) {
        await this.#deliverContinuationLocked(record, fresh, {
          events: timeline,
          triggerId: latestId,
          reason: 'reconcile',
        })
      }
      return
    }

    // No active lead session: create a successor (with the latest handoff
    // injected) or the first Pi session for this claimed package.
    const sessionId = `pi-${wpId}-${this.randomUUID()}`
    const child = await this.#ensureChild(record, fresh, sessionId, { baseTokens: 0 })
    try {
      await this.client.post(
        `/api/work-packages/${wpId}/sessions`,
        {
          action: 'register',
          harness: PI_SESSION_HARNESS,
          seat: 'lead',
          status: 'ACTIVE',
          session_id: sessionId,
          token_used: 0,
        },
        { signal: this.signal },
      )
    } catch (error) {
      if (record.child === child) record.child = null
      record.busy = false
      await Promise.resolve(child.stop({ graceMs: this.config.shutdownGraceMs })).catch(() => {})
      throw error
    }
    record.sessionId = sessionId
    record.rotatingSessionId = null
    record.lastTriggerEventId = 0
    record.triggerBaselineReady = false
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
    await this.#sendPrompt(record, text, { reason: handoff ? 'handoff' : 'initial' })
    const triggerIds = Array.isArray(timeline)
      ? timeline
          .filter((event) => WAKE_TRIGGERS.has(event?.event_type))
          .map((event) => Number(event?.id))
          .filter(Number.isFinite)
      : []
    record.lastTriggerEventId = Math.max(0, ...triggerIds)
    record.triggerBaselineReady = true
    this.logger?.debug?.(
      `pi-hub-bridge: started session ${sessionId} for ${fresh.code ?? wpId}`,
    )
  }

  async #ensureChild(record, pkg, sessionId, { baseTokens = 0 } = {}) {
    if (this.stopped || this.signal.aborted) {
      throw new Error('pi-hub-bridge worker is stopping')
    }
    if (!pkg.worktree_path) {
      throw new Error(`work package ${pkg.code ?? pkg.id} has no worktree_path`)
    }
    const launch = resolvePiLaunch(this.config)
    const args = buildPiArgs({
      prefixArgs: launch.prefixArgs,
      extensionPath: this.config.extensionPath ?? DEFAULT_EXTENSION_PATH,
      sessionId,
      model: this.config.model,
      thinking: this.config.thinking,
    })
    const env = {
      ...process.env,
      ...(this.runtime.childEnv ?? {}),
      AGENT_HUB_WORK_PACKAGE_ID: String(pkg.id),
      AGENT_HUB_INITIATIVE_ID: String(pkg.initiative_id),
      AGENT_HUB_SESSION_ID: sessionId,
      AGENT_HUB_BASE_URL: this.config.baseUrl,
      AGENT_HUB_WORKTREE_PATH: String(pkg.worktree_path),
    }
    const rpc = this.rpcFactory({
      command: launch.command,
      args,
      cwd: pkg.worktree_path,
      env,
      logger: this.logger,
      rpcTimeoutMs: this.config.rpcTimeoutMs,
      shutdownGraceMs: this.config.shutdownGraceMs,
      spawnImpl: this.runtime.spawnImpl,
    })
    record.child = rpc
    record.sessionId = sessionId
    record.busy = false
    record.lastIdleAt = 0
    record.lastExitAt = 0
    record.usage = new UsageFolder()
    record.baseTokens = Number.isFinite(baseTokens) && baseTokens > 0 ? baseTokens : 0
    record.usageCounter = 0
    record.sawMessageEndForTurn = false
    rpc.onEvent((event) => this.#onRpcEvent(record, rpc, event))
    rpc.start()
    return rpc
  }

  #recordUsage(record, message, key) {
    const model =
      formatModel(message.provider, message.model) ??
      formatModel(record.pkg?.provider, record.pkg?.model) ??
      'unknown'
    record.usage.add({ key, turn: key, model, usage: message.usage })
  }

  #onRpcEvent(record, rpc, event) {
    if (!event || typeof event !== 'object') return
    if (record.child !== rpc) {
      // A rotating/terminal child can still flush trailing records while its
      // stdin is closing; never apply them to the successor session.
      return
    }
    if (event.type === 'agent_start') {
      record.busy = true
      record.sawMessageEndForTurn = false
      return
    }
    if (event.type === 'turn_start') {
      record.sawMessageEndForTurn = false
      return
    }
    if (event.type === 'message_end') {
      const message = event.message
      if (message?.role === 'assistant' && message.usage) {
        const timestamp = message.timestamp ?? `msg-${++record.usageCounter}`
        this.#recordUsage(record, message, `ts:${timestamp}`)
        record.sawMessageEndForTurn = true
      }
      return
    }
    if (event.type === 'turn_end') {
      const message = event.message
      if (message?.role === 'assistant' && message.usage) {
        if (message.timestamp !== undefined) {
          this.#recordUsage(record, message, `ts:${message.timestamp}`)
        } else if (!record.sawMessageEndForTurn) {
          this.#recordUsage(record, message, `turn:${++record.usageCounter}`)
        }
      }
      return
    }
    if (event.type === 'agent_settled') {
      record.busy = false
      record.lastIdleAt = this.now()
      record.sawMessageEndForTurn = false
      void this.#runExclusive(record.id, () => this.#maybeRotate(record, 'agent_settled')).catch(
        (error) => this.#logWarning(`rotation check for ${record.id} failed`, error),
      )
      return
    }
    if (event.type === 'child_exit') {
      void this.#handleChildExit(record, rpc, event)
    }
  }

  async #handleChildExit(record, rpc, info) {
    if (record.child !== rpc) return
    record.child = null
    record.busy = false
    record.lastIdleAt = this.now()
    record.lastExitAt = this.now()
    if (this.stopped || this.signal.aborted) return
    this.logger?.debug?.(
      `pi-hub-bridge: pi child for ${record.pkg?.code ?? record.id} exited (code ${info?.code ?? 'null'}, signal ${info?.signal ?? 'null'})`,
    )
    const delay = info?.code === 0 ? 0 : this.config.childRestartDelayMs
    void this.#runExclusive(record.id, async () => {
      if (this.stopped || this.signal.aborted) return
      if (delay > 0) await abortableSleep(delay, this.signal)
      if (this.stopped || this.signal.aborted) return
      let pkg
      try {
        pkg = await this.client.get(`/api/work-packages/${record.id}`, { signal: this.signal })
      } catch (error) {
        this.#logWarning(`refetch after child exit for ${record.id} failed`, error)
        return
      }
      this.#upsertPackage(pkg)
      if (pkg.status === 'IN_DEV' && claimedByPi(pkg)) {
        await this.#reconcilePackageLocked(pkg)
      }
    }).catch((error) => {
      this.#logWarning(`reconcile after child exit for ${record.id} failed`, error)
    })
  }

  async #sendPrompt(record, text, { reason = 'prompt' } = {}) {
    const child = record.child
    if (!child) throw new Error(`no pi rpc child for work package ${record.id}`)
    const options = {}
    if (record.busy) options.streamingBehavior = 'followUp'
    let response
    try {
      response = await child.prompt(text, options)
    } catch (error) {
      if (!options.streamingBehavior && /stream|busy|queue/i.test(messageOf(error))) {
        response = await child.prompt(text, { streamingBehavior: 'followUp' })
      } else {
        throw error
      }
    }
    const disposition = response?.data?.disposition
    if (disposition !== 'handled') record.busy = true
    this.logger?.debug?.(
      `pi-hub-bridge: sent ${reason} prompt for work package ${record.id} (disposition ${disposition ?? 'unknown'})`,
    )
    return response
  }

  async #deliverContinuationLocked(record, pkg, { events, triggerId, reason }) {
    const text = buildTaskText({
      workPackage: pkg,
      initiative: this.initiatives.get(Number(pkg.initiative_id)) ?? null,
      handoff: null,
      events,
      mode: 'continue',
    })
    await this.#sendPrompt(record, text, { reason })
    if (Number.isFinite(triggerId) && triggerId > 0) {
      record.lastTriggerEventId = Math.max(record.lastTriggerEventId, triggerId)
    }
    record.triggerBaselineReady = true
  }

  async #maybeRotate(record, boundary) {
    const sessionId = record.sessionId
    const child = record.child
    if (!sessionId || !child) return { skipped: 'no-session' }
    if (this.stopped || this.signal.aborted) return { skipped: 'stopped' }
    if (record.rotatingSessionId === sessionId) return { skipped: 'rotating' }
    if (this.promptedSessions.has(sessionId)) {
      return { skipped: 'already-prompted' }
    }
    let current
    try {
      current = await this.client.get(`/api/work-packages/${record.id}`, {
        signal: this.signal,
      })
    } catch (error) {
      if (error instanceof HubHttpError && error.status === 404) return { skipped: 'inactive' }
      throw error
    }
    if (!current || typeof current !== 'object') return { skipped: 'inactive' }
    this.#upsertPackage(current)
    if (ROTATION_BLOCKED_STATUSES.has(current.status)) {
      return { skipped: 'status', status: current.status }
    }
    if (record.child !== child || record.sessionId !== sessionId) {
      return { skipped: 'session-changed' }
    }

    const tokenUsed = record.baseTokens + record.usage.totalTokens()
    try {
      await this.client.post(
        `/api/work-packages/${record.id}/sessions`,
        { action: 'update_usage', session_id: sessionId, token_used: tokenUsed },
        { signal: this.signal },
      )
    } catch (error) {
      if (error instanceof HubHttpError && (error.status === 404 || error.status === 409)) {
        return { skipped: 'inactive' }
      }
      throw error
    }

    const listing = await this.client.get(`/api/work-packages/${record.id}/sessions`, {
      signal: this.signal,
    })
    const rows = Array.isArray(listing?.sessions) ? listing.sessions : []
    const sessionRow = rows.find((item) => item.session_id === sessionId)
    if (!sessionRow || sessionRow.status !== 'ACTIVE') return { skipped: 'inactive' }
    if (!listing?.should_rotate) return { prompted: false, tokenUsed }

    const rounds = Number(sessionRow.rounds_in_session) || 0
    const text = buildRotationText({
      workPackage: current,
      tokenUsed,
      rounds,
      threshold: `${this.config.handoffTokenThreshold} tokens / ${this.config.handoffRoundThreshold} rounds`,
    })
    this.promptedSessions.add(sessionId)
    try {
      if (record.child !== child) {
        this.promptedSessions.delete(sessionId)
        return { skipped: 'session-changed' }
      }
      await this.#sendPrompt(record, text, { reason: `rotation:${boundary ?? 'unknown'}` })
    } catch (error) {
      this.promptedSessions.delete(sessionId)
      throw error
    }
    return { prompted: true, tokenUsed, rounds }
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
      if (!claimedByPi(pkg)) return

      const type = event?.event_type
      if (type === 'gate_failed') {
        const recentIdle =
          record.lastIdleAt > 0 && this.now() - record.lastIdleAt <= GATE_FAILED_ECHO_WINDOW_MS
        if (record.busy || recentIdle) {
          if (Number.isFinite(eventId) && eventId > 0) {
            record.lastTriggerEventId = Math.max(record.lastTriggerEventId, eventId)
          }
          record.triggerBaselineReady = true
          this.logger?.debug?.(
            `pi-hub-bridge: suppressed gate_failed echo ${eventId} for work package ${wpId} (hub_submit already returned its result to the model)`,
          )
          await this.#maybeRotate(record, 'gate_failed')
          return
        }
        if (pkg.status === 'IN_DEV') {
          if (!record.child) {
            await this.#reconcilePackageLocked(pkg)
          } else {
            const timeline = await this.client.get(`/api/work-packages/${wpId}/timeline`, {
              signal: this.signal,
            })
            await this.#deliverContinuationLocked(record, pkg, {
              events: timeline,
              triggerId: Number.isFinite(eventId) ? eventId : 0,
              reason: 'gate_failed',
            })
          }
        }
        await this.#maybeRotate(record, 'gate_failed')
        return
      }
      // gate_passed: submission moved the package to review; still check the
      // waterline so a session that is about to be reviewed can hand off.
      await this.#maybeRotate(record, 'gate_passed')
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
      if (!claimedByPi(pkg)) return
      if (!record.child) {
        await this.#reconcilePackageLocked(pkg)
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
      record.rotatingSessionId = sessionId
      this.promptedSessions.delete(sessionId)
      const child = record.child
      if (child) {
        record.child = null
        record.busy = false
        try {
          await child.stop({ graceMs: this.config.shutdownGraceMs })
        } catch (error) {
          this.#logWarning(`stopping rotating child for ${wpId} failed`, error)
        }
      }
      await this.#reconcilePackageAfterRotation(wpId)
    })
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
    if (pkg.status === 'IN_DEV' && claimedByPi(pkg)) {
      await this.#reconcilePackageLocked(pkg)
    }
  }

  async #handleTerminal(wpId, reason) {
    if (!Number.isFinite(wpId) || wpId <= 0) return
    await this.#runExclusive(wpId, async () => {
      const record = this.records.get(wpId)
      if (!record) return
      const sessionId = record.sessionId
      record.rotatingSessionId = sessionId
      if (sessionId) this.promptedSessions.delete(sessionId)
      const child = record.child
      if (child) {
        record.child = null
        record.busy = false
        try {
          await child.stop({ graceMs: this.config.shutdownGraceMs })
        } catch (error) {
          this.#logWarning(`closing child for ${wpId} after ${reason} failed`, error)
        }
      }
      record.sessionId = null
      record.usage = new UsageFolder()
      record.baseTokens = 0
      record.lastTriggerEventId = 0
      record.triggerBaselineReady = false
      record.rotatingSessionId = null
      this.records.delete(wpId)
      this.logger?.debug?.(
        `pi-hub-bridge: closed pi session for work package ${wpId} after ${reason}`,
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
  return new PiBridgeWorker({ config, runtime })
}

const USAGE = `Usage: node worker.mjs [options]

Connects to Agent Hub (GET /api/events?client=pi_bridge), claims READY_FOR_DEV
work packages when seats.tech_leads includes pi_agent, and drives one
\`pi --mode rpc\` child per package in its worktree.

Options:
  --base-url <url>       Agent Hub base URL (env AGENT_HUB_BASE_URL / AGENT_HUB_URL)
  --model <model>        Pi model pattern, optionally provider/model (env AGENT_HUB_PI_MODEL)
  --thinking <level>     off|minimal|low|medium|high|xhigh|max (env AGENT_HUB_PI_THINKING)
  --pi-command <cmd>     Override pi executable (env AGENT_HUB_PI_CMD)
  -h, --help             Show this help

Other env: AGENT_HUB_PI_CMD_ARGS (JSON string array), AGENT_HUB_PI_EXTENSION,
AGENT_HUB_HANDOFF_TOKEN_THRESHOLD, AGENT_HUB_HANDOFF_ROUND_THRESHOLD,
AGENT_HUB_RECONNECT_BASE_MS, AGENT_HUB_RECONNECT_MAX_MS,
AGENT_HUB_SHUTDOWN_GRACE_MS, AGENT_HUB_CHILD_RESTART_MS, AGENT_HUB_RPC_TIMEOUT_MS.`

async function main() {
  let config
  try {
    config = loadWorkerConfig(process.env, process.argv.slice(2))
  } catch (error) {
    console.error(`pi-hub-bridge: ${messageOf(error)}`)
    process.exitCode = 2
    return
  }
  if (config.help) {
    console.error(USAGE)
    return
  }
  const worker = new PiBridgeWorker({ config })
  let shuttingDown = false
  const shutdown = (signal) => {
    if (shuttingDown) return
    shuttingDown = true
    console.error(`pi-hub-bridge: received ${signal}, shutting down`)
    const force = setTimeout(() => process.exit(1), config.shutdownGraceMs + 3000)
    force.unref?.()
    worker
      .stop()
      .catch((error) => console.error(`pi-hub-bridge: stop failed: ${messageOf(error)}`))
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
  console.error(`pi-hub-bridge: worker started for ${config.baseUrl}`)
}

const isMain =
  typeof process.argv[1] === 'string' &&
  import.meta.url === pathToFileURL(process.argv[1]).href

if (isMain) {
  main().catch((error) => {
    console.error(`pi-hub-bridge: fatal: ${messageOf(error)}`)
    process.exitCode = 1
  })
}

export { DEFAULT_CONFIG, buildPiArgs }
