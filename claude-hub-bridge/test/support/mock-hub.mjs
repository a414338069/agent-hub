import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

function now() {
  return Date.now()
}

function json(res, status, payload) {
  const text = JSON.stringify(payload)
  res.writeHead(status, {
    'content-type': 'application/json; charset=utf-8',
    'content-length': Buffer.byteLength(text),
  })
  res.end(text)
}

function apiError(res, status, code, message) {
  json(res, status, { error: { code, message } })
}

export function worktreePathFor(initiative, pkg) {
  return join(tmpdir(), 'agent-hub-claude-bridge-tests', initiative.code, pkg.code)
}

export function tempBranchFor(initiative, pkg) {
  return `hub-wp/${initiative.code}/${pkg.code}`
}

export function makeInitiative(overrides = {}) {
  return {
    id: 1,
    code: 'REQ-001',
    title: '桥接插件测试需求单',
    repo_path: join(tmpdir(), 'agent-hub-claude-bridge-tests', 'repo'),
    base_branch: 'main',
    integration_branch: 'hub/REQ-001',
    blueprint_markdown: '# 只读蓝图\n\n- 只允许修改 scope 内文件。\n',
    blueprint_version: 1,
    blueprint_locked: true,
    status: 'ACTIVE',
    max_concurrency: 3,
    created_at: 1_700_000_000_000,
    updated_at: 1_700_000_000_000,
    ...overrides,
  }
}

export function makeWorkPackage(overrides = {}) {
  const initiativeId = overrides.initiative_id ?? 1
  const id = overrides.id ?? 1
  const code = overrides.code ?? `WP-${String(id).padStart(3, '0')}`
  return {
    id,
    code,
    initiative_id: initiativeId,
    title: '实现测试任务',
    description: '完成工作包描述中的真实实现。',
    scope: '仅改动指定模块',
    non_goals: '不要修改无关目录',
    verify_cmd: 'node --test',
    is_high_risk: false,
    high_risk_released: false,
    status: 'READY_FOR_DEV',
    claimed_harness: null,
    paused_from: null,
    blocked_from: null,
    gate_failures: 0,
    conflict_retries: 0,
    review_round: 0,
    worktree_path: null,
    branch_name: null,
    last_heartbeat_at: null,
    created_at: 1_700_000_000_000,
    updated_at: 1_700_000_000_000,
    ...overrides,
  }
}

export function makeTimelineEvent(overrides = {}) {
  return {
    initiative_id: 1,
    work_package_id: 1,
    event_type: 'noop',
    actor: 'system',
    session_id: null,
    payload: {},
    created_at: 1_700_000_000_000,
    ...overrides,
  }
}

export function makeHandoff(overrides = {}) {
  return {
    id: 1,
    work_package_id: 1,
    source_session_id: 'previous-session',
    version: 1,
    progress_summary: '已完成一半实现',
    changed_files: ['src/a.js'],
    key_decisions: '保持零依赖',
    remaining_risks: '尚未跑全量测试',
    next_actions: '补齐测试并调用 hub_submit',
    created_at: 1_700_000_000_000,
    ...overrides,
  }
}

function sseBlock(event) {
  return `id: ${event.id}\ndata: ${JSON.stringify(event)}\n\n`
}

const ACTIVE_DELIVERY_STATUSES = new Set(['IN_DEV', 'GATE_CHECKING', 'IN_REVIEW', 'MERGING'])

function occupiesDeliverySlot(pkg) {
  if (ACTIVE_DELIVERY_STATUSES.has(pkg?.status)) return true
  if (pkg?.status === 'PAUSED') {
    if (ACTIVE_DELIVERY_STATUSES.has(pkg.paused_from)) return true
    if (pkg.paused_from === 'BLOCKED_ON_HUMAN') {
      return ACTIVE_DELIVERY_STATUSES.has(pkg.blocked_from)
    }
    return false
  }
  if (pkg?.status === 'BLOCKED_ON_HUMAN') return ACTIVE_DELIVERY_STATUSES.has(pkg.blocked_from)
  return false
}

/**
 * A real loopback HTTP/SSE service that mirrors the JSON field names and
 * stateful transitions used by the Rust agent-hub server. It intentionally
 * uses real Node http + sockets so the plugin exercises real fetch and
 * ReadableStream chunk delivery.
 */
export class MockHub {
  constructor({
    initiatives = [],
    packages = [],
    events = [],
    sessions = [],
    handoffs = [],
    globallyPaused = false,
    config = {},
    configUnsupported = false,
    harnessStatus = null,
    trace,
  } = {}) {
    this.initiatives = initiatives.map((item) => ({ ...item }))
    this.packages = packages.map((item) => ({ ...item }))
    this.timeline = []
    this.sessions = new Map()
    this.handoffs = new Map()
    this.globallyPaused = globallyPaused
    this.forceRotate = new Set()
    this.config = {
      handoff_token_threshold: 400_000,
      handoff_round_threshold: 3,
      ...config,
    }
    this.configUnsupported = configUnsupported
    this.harnessStatus = harnessStatus
    this.usageRows = new Map()
    this.usageSeq = 0
    this.gateFailure = null
    this.requests = []
    this.sseConnections = []
    this.sseClients = []
    this.sseHook = null
    this.trace = trace
    this.handoffSeq = 0
    this.decisionSeq = 0
    this.nextEventId = 1
    this.server = null
    this.url = null

    for (const event of events) this.emit(event)
    for (const session of sessions) {
      const list = this.sessions.get(session.work_package_id) ?? []
      list.push({ ...session })
      this.sessions.set(session.work_package_id, list)
    }
    for (const handoff of handoffs) {
      const list = this.handoffs.get(handoff.work_package_id) ?? []
      list.push({ ...handoff })
      this.handoffs.set(handoff.work_package_id, list)
      this.handoffSeq = Math.max(this.handoffSeq, handoff.id ?? 0)
    }
  }

  async listen() {
    this.server = createServer((req, res) => {
      this.#handle(req, res).catch((error) => {
        if (!res.headersSent) apiError(res, 500, 'MOCK_ERROR', error.message)
        else res.destroy()
      })
    })
    await new Promise((resolve) => this.server.listen(0, '127.0.0.1', resolve))
    const address = this.server.address()
    this.url = `http://127.0.0.1:${address.port}`
    return this.url
  }

  async close() {
    for (const res of this.sseClients.splice(0)) {
      try {
        res.end()
      } catch {
        // Already closed.
      }
    }
    if (!this.server) return
    const server = this.server
    await new Promise((resolve) => {
      server.close(resolve)
      server.closeAllConnections?.()
    })
    this.server = null
  }

  findPackage(id) {
    return this.packages.find((item) => Number(item.id) === Number(id))
  }

  findInitiative(id) {
    return this.initiatives.find((item) => Number(item.id) === Number(id))
  }

  sessionList(workPackageId) {
    return this.sessions.get(Number(workPackageId)) ?? []
  }

  emit(event) {
    const record = makeTimelineEvent(event)
    if (!Number.isFinite(Number(record.id))) {
      record.id = this.nextEventId
    }
    this.nextEventId = Math.max(this.nextEventId, Number(record.id) + 1)
    this.timeline.push(record)
    for (const client of [...this.sseClients]) {
      if (Number(record.id) > client.cursor) {
        client.cursor = Number(record.id)
        try {
          client.res.write(sseBlock(record))
        } catch {
          // The close handler removes dead clients.
        }
      }
    }
    return record
  }

  pauseAll() {
    this.globallyPaused = true
    const changed = []
    for (const initiative of this.initiatives) {
      if (initiative.status !== 'ACTIVE') continue
      initiative.status = 'PAUSED'
      changed.push(initiative)
      this.emit({
        initiative_id: initiative.id,
        work_package_id: null,
        event_type: 'initiative_paused',
        actor: 'owner',
        payload: { from: 'ACTIVE', to: 'PAUSED' },
      })
    }
    return changed
  }

  resumeAll() {
    this.globallyPaused = false
    const changed = []
    for (const initiative of this.initiatives) {
      if (initiative.status !== 'PAUSED') continue
      initiative.status = 'ACTIVE'
      changed.push(initiative)
      this.emit({
        initiative_id: initiative.id,
        work_package_id: null,
        event_type: 'initiative_resumed',
        actor: 'owner',
        payload: { from: 'PAUSED', to: 'ACTIVE' },
      })
    }
    return changed
  }

  shouldRotate(workPackageId) {
    if (this.forceRotate.has(Number(workPackageId))) return true
    const active = this.sessionList(workPackageId).find(
      (session) => session.seat === 'lead' && session.status === 'ACTIVE',
    )
    if (!active) return false
    return (
      Number(active.token_used ?? 0) >= Number(this.config.handoff_token_threshold) ||
      Number(active.rounds_in_session ?? 0) >= Number(this.config.handoff_round_threshold)
    )
  }

  async #readBody(req) {
    const chunks = []
    for await (const chunk of req) chunks.push(chunk)
    const raw = Buffer.concat(chunks).toString('utf8')
    if (raw.trim() === '') return { raw, body: {} }
    try {
      return { raw, body: JSON.parse(raw) }
    } catch {
      return { raw, body: undefined }
    }
  }

  async #handle(req, res) {
    const url = new URL(req.url, 'http://127.0.0.1')
    const method = req.method.toUpperCase()
    const path = url.pathname
    const { raw, body } = await this.#readBody(req)
    const entry = {
      method,
      path,
      headers: { ...req.headers },
      body,
      rawBody: raw,
      at: performance.now(),
    }
    this.requests.push(entry)
    this.trace?.push({ kind: 'http', method, path, body, at: entry.at })

    if (path === '/api/events' && method === 'GET') {
      this.#handleSse(req, res)
      return
    }
    if (method === 'GET' && path === '/api/status') {
      const counts = {}
      for (const pkg of this.packages) counts[pkg.status] = (counts[pkg.status] ?? 0) + 1
      json(res, 200, {
        globally_paused: this.globallyPaused,
        initiatives: {
          total: this.initiatives.length,
          active: this.initiatives.filter((item) => item.status === 'ACTIVE').length,
          paused: 0,
          completed: 0,
          cancelled: 0,
        },
        work_packages: { total: this.packages.length, by_status: counts },
        decisions: { open: 0, resolved: 0 },
        latest_event_id: this.timeline.at(-1)?.id ?? null,
        storage: { journal_mode: 'wal', foreign_keys: true, schema_version: 3 },
      })
      return
    }
    if (method === 'GET' && path === '/api/harness/status') {
      json(res, 200, this.harnessStatus ?? { harnesses: [] })
      return
    }
    if (this.configUnsupported && path === '/api/config') {
      return apiError(res, 404, 'NOT_FOUND', `route not mocked: ${method} ${path}`)
    }
    if (method === 'GET' && path === '/api/config') {
      json(res, 200, { ...this.config })
      return
    }
    if (method === 'PATCH' && path === '/api/config') {
      if (!body || typeof body !== 'object' || Array.isArray(body)) {
        return apiError(res, 400, 'VALIDATION', 'config patch must be a JSON object')
      }
      const allowed = new Set(['handoff_token_threshold', 'handoff_round_threshold'])
      const unknown = Object.keys(body).filter((key) => !allowed.has(key))
      if (unknown.length > 0) {
        return apiError(res, 400, 'VALIDATION', `unknown config field: ${unknown.join(', ')}`)
      }
      for (const key of Object.keys(body)) {
        const value = body[key]
        if (!Number.isSafeInteger(value) || value <= 0) {
          return apiError(res, 400, 'VALIDATION', `${key} must be greater than zero`)
        }
      }
      Object.assign(this.config, body)
      json(res, 200, { ...this.config })
      return
    }
    if (method === 'POST' && path === '/api/usage/report') {
      if (!body || typeof body !== 'object' || Array.isArray(body)) {
        return apiError(res, 400, 'VALIDATION', 'usage report must be a JSON object')
      }
      const initiativeId = Number(body.initiative_id)
      if (!Number.isSafeInteger(initiativeId) || !this.findInitiative(initiativeId)) {
        return apiError(res, 404, 'NOT_FOUND', 'initiative not found')
      }
      const workPackageId =
        body.work_package_id === undefined || body.work_package_id === null
          ? null
          : Number(body.work_package_id)
      if (workPackageId !== null && !this.findPackage(workPackageId)) {
        return apiError(res, 404, 'NOT_FOUND', 'work package not found')
      }
      if (!['architect', 'lead'].includes(body.seat)) {
        return apiError(res, 400, 'VALIDATION', 'seat must be architect or lead')
      }
      for (const field of ['session_id', 'harness', 'model']) {
        if (typeof body[field] !== 'string' || body[field].trim() === '') {
          return apiError(res, 400, 'VALIDATION', `${field} is required`)
        }
      }
      const key = `${initiativeId}|${workPackageId ?? 0}|${body.seat}|${body.session_id}|${body.model.trim()}`
      const existing = this.usageRows.get(key)
      const entry = {
        id: existing?.id ?? ++this.usageSeq,
        initiative_id: initiativeId,
        work_package_id: workPackageId,
        seat: body.seat,
        session_id: body.session_id,
        harness: body.harness,
        model: body.model.trim(),
        input_tokens: Number(body.input_tokens ?? 0),
        output_tokens: Number(body.output_tokens ?? 0),
        cache_read_tokens: Number(body.cache_read_tokens ?? 0),
        cache_write_tokens: Number(body.cache_write_tokens ?? 0),
        context_peak_tokens: Number(body.context_peak_tokens ?? 0),
        turns_count: Number(body.turns_count ?? 0),
        source: body.source ?? 'exact_events',
        updated_at: now(),
      }
      this.usageRows.set(key, entry)
      json(res, 200, entry)
      return
    }
    if (method === 'GET' && path === '/api/initiatives') {
      json(res, 200, this.initiatives)
      return
    }
    if (method === 'GET' && path === '/api/work-packages') {
      json(res, 200, [...this.packages].sort((a, b) => Number(a.id) - Number(b.id)))
      return
    }
    let match = /^\/api\/initiatives\/(\d+)$/.exec(path)
    if (method === 'GET' && match) {
      const initiative = this.findInitiative(match[1])
      if (!initiative) return apiError(res, 404, 'NOT_FOUND', 'initiative not found')
      json(res, 200, initiative)
      return
    }
    match = /^\/api\/work-packages\/(\d+)$/.exec(path)
    if (method === 'GET' && match) {
      const pkg = this.findPackage(match[1])
      if (!pkg) return apiError(res, 404, 'NOT_FOUND', 'work package not found')
      json(res, 200, pkg)
      return
    }
    match = /^\/api\/work-packages\/(\d+)\/claim$/.exec(path)
    if (method === 'POST' && match) {
      const pkg = this.findPackage(match[1])
      if (!pkg) return apiError(res, 404, 'NOT_FOUND', 'work package not found')
      const initiative = this.findInitiative(pkg.initiative_id)
      if (!initiative) return apiError(res, 404, 'NOT_FOUND', 'initiative not found')
      if (this.globallyPaused) return apiError(res, 423, 'GLOBALLY_PAUSED', 'globally paused')
      if (initiative.status !== 'ACTIVE') return apiError(res, 409, 'INITIATIVE_NOT_ACTIVE', 'not active')
      if (pkg.status !== 'READY_FOR_DEV') {
        return apiError(res, 409, 'INVALID_TRANSITION', `cannot claim from ${pkg.status}`)
      }
      const occupied = this.packages.filter(
        (item) =>
          item.initiative_id === initiative.id &&
          occupiesDeliverySlot(item),
      ).length
      if (occupied >= initiative.max_concurrency) {
        return apiError(res, 409, 'CONCURRENCY_LIMIT_REACHED', 'concurrency limit reached')
      }
      pkg.status = 'IN_DEV'
      pkg.claimed_harness =
        typeof body?.harness === 'string' && body.harness.trim() !== ''
          ? body.harness.trim()
          : null
      pkg.worktree_path = worktreePathFor(initiative, pkg)
      pkg.branch_name = tempBranchFor(initiative, pkg)
      pkg.updated_at = now()
      this.emit({
        initiative_id: pkg.initiative_id,
        work_package_id: pkg.id,
        event_type: 'work_package_claimed',
        actor: 'lead',
        payload: { code: pkg.code },
      })
      json(res, 200, pkg)
      return
    }
    match = /^\/api\/work-packages\/(\d+)\/sessions$/.exec(path)
    if (match && method === 'GET') {
      const pkg = this.findPackage(match[1])
      if (!pkg) return apiError(res, 404, 'NOT_FOUND', 'work package not found')
      json(res, 200, {
        sessions: this.sessionList(pkg.id),
        should_rotate: this.shouldRotate(pkg.id),
      })
      return
    }
    if (match && method === 'POST') {
      const pkg = this.findPackage(match[1])
      if (!pkg) return apiError(res, 404, 'NOT_FOUND', 'work package not found')
      if (!body || typeof body !== 'object') {
        return apiError(res, 400, 'BAD_REQUEST', 'invalid JSON body')
      }
      const list = this.sessionList(pkg.id)
      const action = body.action
      if (action === 'register') {
        if (!body.harness || !body.seat || !body.session_id) {
          return apiError(res, 400, 'VALIDATION', 'harness, seat, and session_id are required')
        }
        if (list.some((item) => item.session_id === body.session_id)) {
          return apiError(res, 409, 'VALIDATION', 'session already registered')
        }
        if (
          list.some(
            (item) =>
              item.status === 'ACTIVE' && String(item.seat).toLowerCase() === 'lead',
          )
        ) {
          return apiError(res, 409, 'ACTIVE_SESSION_EXISTS', 'active session already exists')
        }
        const record = {
          work_package_id: pkg.id,
          seq: list.length + 1,
          harness: body.harness,
          session_id: body.session_id,
          seat: body.seat,
          status: 'ACTIVE',
          token_used: Number(body.token_used ?? 0),
          rounds_in_session: 0,
          started_at: now(),
          ended_at: null,
        }
        list.push(record)
        this.sessions.set(Number(pkg.id), list)
        this.emit({
          initiative_id: pkg.initiative_id,
          work_package_id: pkg.id,
          event_type: 'session_registered',
          actor: body.seat,
          session_id: body.session_id,
          payload: { seq: record.seq, harness: body.harness, seat: body.seat, token_used: record.token_used },
        })
        json(res, 200, record)
        return
      }
      const target = list.find((item) => item.session_id === body.session_id)
      if (!target) return apiError(res, 404, 'NOT_FOUND', 'session not found')
      if (action === 'update_usage' || action === 'update') {
        if (target.status !== 'ACTIVE') {
          return apiError(res, 409, 'SESSION_NOT_ACTIVE', 'session is not ACTIVE')
        }
        target.token_used = Number(body.token_used ?? target.token_used)
        json(res, 200, target)
        return
      }
      if (action === 'rotate' || action === 'archive' || body.status === 'ROTATED') {
        if (target.status !== 'ACTIVE') {
          return apiError(res, 409, 'SESSION_NOT_ACTIVE', 'session is not ACTIVE')
        }
        target.status = 'ROTATED'
        target.ended_at = now()
        this.emit({
          initiative_id: pkg.initiative_id,
          work_package_id: pkg.id,
          event_type: 'session_rotated',
          actor: target.seat,
          session_id: target.session_id,
          payload: { seq: target.seq, reason: 'explicit_rotation' },
        })
        json(res, 200, target)
        return
      }
      return apiError(res, 400, 'VALIDATION', 'unknown session action')
    }
    match = /^\/api\/work-packages\/(\d+)\/submit$/.exec(path)
    if (match && method === 'POST') {
      const pkg = this.findPackage(match[1])
      if (!pkg) return apiError(res, 404, 'NOT_FOUND', 'work package not found')
      if (pkg.status !== 'IN_DEV') {
        return apiError(res, 409, 'INVALID_TRANSITION', `cannot submit from ${pkg.status}`)
      }
      const active = this.sessionList(pkg.id).find(
        (item) => item.status === 'ACTIVE' && item.seat === 'lead',
      )
      if (active) active.rounds_in_session = Number(active.rounds_in_session ?? 0) + 1
      if (this.gateFailure) {
        const summary = String(this.gateFailure)
        this.gateFailure = null
        pkg.gate_failures = Number(pkg.gate_failures ?? 0) + 1
        pkg.status = 'IN_DEV'
        pkg.updated_at = now()
        const event = this.emit({
          initiative_id: pkg.initiative_id,
          work_package_id: pkg.id,
          event_type: 'gate_failed',
          actor: 'system',
          session_id: active?.session_id ?? null,
          payload: { summary, failures: pkg.gate_failures, to: 'IN_DEV' },
        })
        json(res, 200, {
          ...pkg,
          outcome: 'failed',
          evidence: {
            passed: false,
            clean: true,
            commit_count: 1,
            diff_stat: '1 file changed, 1 insertion(+)',
            diff_preview: '+evidence',
            diff_truncated: false,
            verify_cmd: null,
            verify_exit_code: 1,
            verify_output: summary,
            failure_reasons: [summary],
          },
          decision: null,
          _event_id: event.id,
        })
        return
      }
      pkg.status = 'IN_REVIEW'
      pkg.review_round = Math.max(1, Number(pkg.review_round ?? 0))
      pkg.gate_failures = 0
      pkg.updated_at = now()
      const event = this.emit({
        initiative_id: pkg.initiative_id,
        work_package_id: pkg.id,
        event_type: 'gate_passed',
        actor: 'system',
        session_id: active?.session_id ?? null,
        payload: { summary: body.summary ?? '', review_round: pkg.review_round, to: 'IN_REVIEW' },
      })
      json(res, 200, {
        ...pkg,
        outcome: 'passed',
        evidence: {
          passed: true,
          clean: true,
          commit_count: 1,
          diff_stat: '1 file changed, 1 insertion(+)',
          diff_preview: '+evidence',
          diff_truncated: false,
          verify_cmd: null,
          verify_exit_code: null,
          verify_output: '',
          failure_reasons: [],
        },
        decision: null,
        _event_id: event.id,
      })
      return
    }
    match = /^\/api\/work-packages\/(\d+)\/escalate$/.exec(path)
    if (match && method === 'POST') {
      const pkg = this.findPackage(match[1])
      if (!pkg) return apiError(res, 404, 'NOT_FOUND', 'work package not found')
      const kind =
        {
          blueprint_boundary: 'BLUEPRINT_BOUNDARY',
          execution_anomaly: 'EXECUTION_ANOMALY',
          high_risk: 'HIGH_RISK',
        }[body?.kind] ?? 'BLUEPRINT_BOUNDARY'
      const decision = {
        id: ++this.decisionSeq,
        code: `DEC-${String(this.decisionSeq).padStart(3, '0')}`,
        work_package_id: pkg.id,
        kind,
        background: body?.background ?? body?.detail ?? body?.reason ?? '',
        options: body?.options ?? [],
        architect_advice: body?.architect_advice ?? '',
        status: 'OPEN',
        resolution_action: null,
        resolution_comment: null,
        created_at: now(),
        resolved_at: null,
      }
      json(res, 200, decision)
      return
    }
    match = /^\/api\/work-packages\/(\d+)\/heartbeat$/.exec(path)
    if (match && method === 'POST') {
      const pkg = this.findPackage(match[1])
      if (!pkg) return apiError(res, 404, 'NOT_FOUND', 'work package not found')
      pkg.last_heartbeat_at = now()
      json(res, 200, pkg)
      return
    }
    match = /^\/api\/work-packages\/(\d+)\/timeline$/.exec(path)
    if (match && method === 'GET') {
      const pkg = this.findPackage(match[1])
      if (!pkg) return apiError(res, 404, 'NOT_FOUND', 'work package not found')
      const events = this.timeline.filter(
        (event) => Number(event.work_package_id) === Number(pkg.id),
      )
      json(res, 200, events)
      return
    }
    match = /^\/api\/work-packages\/(\d+)\/handoffs\/latest$/.exec(path)
    if (match && method === 'GET') {
      const pkg = this.findPackage(match[1])
      if (!pkg) return apiError(res, 404, 'NOT_FOUND', 'work package not found')
      const list = this.handoffs.get(Number(pkg.id)) ?? []
      const latest = [...list].sort((a, b) => Number(b.version) - Number(a.version))[0]
      if (!latest) return apiError(res, 404, 'NOT_FOUND', 'no handoff')
      json(res, 200, latest)
      return
    }
    match = /^\/api\/work-packages\/(\d+)\/handoffs$/.exec(path)
    if (match && method === 'POST') {
      const pkg = this.findPackage(match[1])
      if (!pkg) return apiError(res, 404, 'NOT_FOUND', 'work package not found')
      if (!body?.progress_summary || !body?.next_actions || !body?.source_session_id) {
        return apiError(res, 400, 'VALIDATION', 'handoff fields are required')
      }
      const list = this.sessionList(pkg.id)
      const source = list.find((item) => item.session_id === body.source_session_id)
      if (!source) return apiError(res, 404, 'NOT_FOUND', 'source session not found')
      if (source.status !== 'ACTIVE') {
        return apiError(res, 409, 'SESSION_NOT_ACTIVE', 'source session is not ACTIVE')
      }
      const handoffList = this.handoffs.get(Number(pkg.id)) ?? []
      const handoff = {
        id: ++this.handoffSeq,
        work_package_id: Number(pkg.id),
        source_session_id: body.source_session_id,
        version: handoffList.length + 1,
        progress_summary: body.progress_summary,
        changed_files: Array.isArray(body.changed_files) ? body.changed_files : [],
        key_decisions: body.key_decisions ?? '',
        remaining_risks: body.remaining_risks ?? '',
        next_actions: body.next_actions,
        created_at: now(),
      }
      handoffList.push(handoff)
      this.handoffs.set(Number(pkg.id), handoffList)
      source.status = 'ROTATED'
      source.ended_at = now()
      this.emit({
        initiative_id: pkg.initiative_id,
        work_package_id: pkg.id,
        event_type: 'handoff_saved',
        actor: source.seat,
        session_id: source.session_id,
        payload: {
          handoff_id: handoff.id,
          version: handoff.version,
          source_session_id: handoff.source_session_id,
        },
      })
      this.emit({
        initiative_id: pkg.initiative_id,
        work_package_id: pkg.id,
        event_type: 'session_rotated',
        actor: source.seat,
        session_id: source.session_id,
        payload: {
          seq: source.seq,
          reason: 'handoff_saved',
          handoff_version: handoff.version,
        },
      })
      json(res, 200, handoff)
      return
    }
    apiError(res, 404, 'NOT_FOUND', `route not mocked: ${method} ${path}`)
  }

  #handleSse(req, res) {
    res.writeHead(200, {
      'content-type': 'text/event-stream; charset=utf-8',
      'cache-control': 'no-cache, no-transform',
      connection: 'keep-alive',
    })
    res.flushHeaders?.()
    const rawCursor = req.headers['last-event-id']
    const parsed = rawCursor === undefined ? 0 : Number(rawCursor)
    const cursor = Number.isFinite(parsed) && parsed >= 0 ? parsed : 0
    const connection = {
      index: this.sseConnections.length + 1,
      url: req.url,
      headers: { ...req.headers },
      lastEventId: rawCursor,
      cursor,
      at: performance.now(),
    }
    this.sseConnections.push(connection)
    Promise.resolve(this.sseHook?.({ server: this, req, res, connection, cursor }))
      .then((handled) => {
        if (handled) return
        for (const event of this.timeline) {
          if (Number(event.id) > cursor) res.write(sseBlock(event))
        }
        const client = {
          res,
          cursor: Math.max(cursor, ...this.timeline.map((event) => Number(event.id)), 0),
        }
        this.sseClients.push(client)
        res.on('close', () => {
          this.sseClients = this.sseClients.filter((item) => item !== client)
        })
      })
      .catch((error) => {
        if (!res.headersSent) apiError(res, 500, 'SSE_HOOK_ERROR', error.message)
        else res.destroy(error)
      })
  }
}

export async function startMockHub(options = {}) {
  const server = new MockHub(options)
  await server.listen()
  return server
}
