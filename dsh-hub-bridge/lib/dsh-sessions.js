import { randomUUID as nodeRandomUUID } from 'node:crypto'

import { makeUserMessage } from './messages.js'

const LOCAL_QUESTION_TOOL_NAMES = new Set(['ask_user_question', 'request_user_input'])

export const AUTONOMOUS_LEAD_SECTION_NAME = 'agent-hub:autonomous-lead'

export const AUTONOMOUS_LEAD_DENIAL =
  '当前是 Agent Hub 无人值守交付席会话，严禁调用本地提问工具等待人工点击；蓝图与 scope 内的实现取舍请自主决策并继续执行；若遇到真正的蓝图缺口、越界或红线，请立即调用 hub_escalate 上报裁决。'

export const AUTONOMOUS_LEAD_PROMPT = [
  '本会话是 Agent Hub 托管的无人值守交付席（seat=lead）会话，优先遵守已锁定的只读蓝图与 hub-tech-lead 规则。',
  '这是无人值守的正式交付任务，不是个人日常对话：不要套用个人全局对话里“动手前先列清单确认/等待提问”的习惯，严禁调用 ask_user_question 或 request_user_input，也不要在回复里反问等待人工确认。',
  '蓝图与 scope 内的实现取舍请自主拍板并继续执行，并在 hub_submit 的 summary 中说明取舍。',
  '若遇到真正的蓝图缺口、越界、红线或外部阻塞，必须立即调用 hub_escalate 上报裁决，不得以本地提问代替。',
].join('\n')

const AUTONOMOUS_LEAD_SECTION = Object.freeze({
  name: AUTONOMOUS_LEAD_SECTION_NAME,
  order: 100,
  text: AUTONOMOUS_LEAD_PROMPT,
  interpolate: false,
})

function normalizedPath(value) {
  let path = String(value ?? '').replaceAll('\\', '/').replace(/\/+$/, '')
  if (process.platform === 'win32') path = path.toLowerCase()
  return path
}

function optionalService(ctx, name) {
  try {
    const direct = ctx[name]
    if (direct !== undefined) return direct
  } catch {
    // A Cordis context may throw when reading an undeclared service.
  }
  try {
    return typeof ctx.get === 'function' ? ctx.get(name) : undefined
  } catch {
    return undefined
  }
}

function agentSessionIds(agent) {
  const ids = []
  for (const candidate of [agent?.id, agent?.session?.id, agent?.session?.header?.id]) {
    if (typeof candidate === 'string' && candidate.trim() !== '' && !ids.includes(candidate)) {
      ids.push(candidate)
    }
  }
  return ids
}

/**
 * Build the monotonic DSH tools.guard callback. Only the two local question
 * tools are denied, and only when at least one of the calling agent's session
 * identities belongs to this bridge. Every other DSH session is untouched.
 */
export function createAutonomousLeadGuard(ownedSessionIds) {
  const owned = ownedSessionIds instanceof Set ? ownedSessionIds : new Set(ownedSessionIds ?? [])
  return (execution) => {
    const { agent, name } = execution ?? {}
    if (typeof name !== 'string' || !LOCAL_QUESTION_TOOL_NAMES.has(name)) return undefined
    if (!agentSessionIds(agent).some((id) => owned.has(id))) return undefined
    return AUTONOMOUS_LEAD_DENIAL
  }
}

/**
 * Adapter for the real DSH 0.4.0-alpha.1 agent/session services.
 * It owns no scheduling policy; HubBridge decides which work package needs a
 * session and this module performs the native Cordis calls in the required
 * order.
 */
export class DshSessionService {
  constructor({ ctx, config = null, randomUUID = () => nodeRandomUUID(), logger = console }) {
    this.ctx = ctx
    // Shared frozen bridge config; HubBridge replaces this reference on hot
    // updates so subsequent agent creations pick up the new model override.
    this.config = config
    this.randomUUID = randomUUID
    this.logger = logger
    this.liveAgents = new Map()
    // Disposing a DSH agent handle releases the workspace/session resources
    // (directory handles on Windows). Keep the handle returned by create or
    // resume so lifecycle events can release it explicitly later.
    this.liveHandles = new Map()
    // Only Hub-created/resumed sessions are guarded. Agent ids can be observed
    // through agent.id, session.id, or session.header.id, so all are tracked.
    this.ownedSessionIds = new Set()
    this.toolGuard = createAutonomousLeadGuard(this.ownedSessionIds)
    this.sessionHooks = new Map()
    this.sessionAliases = new Map()
  }

  #required(name) {
    const service = optionalService(this.ctx, name)
    if (service === undefined) throw new Error(`DSH service ctx.${name} is unavailable`)
    return service
  }

  #optional(name) {
    return optionalService(this.ctx, name)
  }

  #ownSession(sessionId, agent) {
    const aliases = new Set(agentSessionIds(agent))
    if (typeof sessionId === 'string' && sessionId.trim() !== '') aliases.add(sessionId)
    for (const id of this.sessionAliases.get(sessionId) ?? []) aliases.add(id)
    for (const id of aliases) this.ownedSessionIds.add(id)
    this.sessionAliases.set(sessionId, aliases)
  }

  #forgetSessionOwnership(sessionId) {
    const aliases = this.sessionAliases.get(sessionId)
    if (aliases) {
      for (const id of aliases) this.ownedSessionIds.delete(id)
    } else {
      this.ownedSessionIds.delete(sessionId)
    }
    this.sessionAliases.delete(sessionId)
  }

  #agentService(agent, name) {
    try {
      return typeof agent?.ctx?.get === 'function' ? agent.ctx.get(name) : undefined
    } catch {
      return undefined
    }
  }

  #installSessionHooks(sessionId, agent) {
    this.#releaseSessionHooks(sessionId)
    const disposers = []
    const tools = this.#agentService(agent, 'tools')
    if (typeof tools?.guard === 'function') {
      try {
        const dispose = tools.guard(this.toolGuard)
        if (typeof dispose === 'function') disposers.push(dispose)
      } catch (error) {
        this.logger?.warn?.(
          `agent-hub: scoped tools.guard for session ${sessionId} failed (continuing without it): ${error?.message ?? error}`,
        )
      }
    }
    const systemPrompt = this.#agentService(agent, 'systemPrompt')
    if (typeof systemPrompt?.section === 'function') {
      try {
        const dispose = systemPrompt.section({ ...AUTONOMOUS_LEAD_SECTION })
        if (typeof dispose === 'function') disposers.push(dispose)
      } catch (error) {
        this.logger?.warn?.(
          `agent-hub: scoped systemPrompt.section for session ${sessionId} failed (continuing without it): ${error?.message ?? error}`,
        )
      }
    }
    if (disposers.length > 0) this.sessionHooks.set(sessionId, disposers)
  }

  #releaseSessionHooks(sessionId) {
    const disposers = this.sessionHooks.get(sessionId)
    if (!disposers) return false
    this.sessionHooks.delete(sessionId)
    for (const dispose of disposers.reverse()) {
      try {
        dispose()
      } catch (error) {
        this.logger?.warn?.(
          `agent-hub: releasing session hooks for ${sessionId} failed: ${error?.message ?? error}`,
        )
      }
    }
    return true
  }

  /** Release every per-agent guard/prompt registration when the plugin stops. */
  releaseAllSessionHooks() {
    for (const sessionId of [...this.sessionHooks.keys()]) {
      this.#releaseSessionHooks(sessionId)
    }
  }

  /**
   * Explicit `config.model` wins over the profile default: DSH 0.4.0-alpha.1
   * does not apply `agentDefaultModel` to agents created through
   * `ctx.agents.create()` / `resume()`, so the chosen selection is passed
   * explicitly as `agentOptions`. A new Agent without a model selection fails
   * its first step with "has no provider/model".
   */
  #agentOptions() {
    if (this.config?.model) return { ...this.config.model }
    const defaults = this.#optional('agentDefaultModel')
    if (!defaults || typeof defaults.currentSelection !== 'function') return undefined
    try {
      const selection = defaults.currentSelection()
      if (
        selection &&
        typeof selection.provider === 'string' &&
        selection.provider !== '' &&
        typeof selection.model === 'string' &&
        selection.model !== ''
      ) {
        const override = this.config?.reasoningEffort
        const reasoningEffort =
          typeof override === 'string' && override.trim() !== ''
            ? override.trim()
            : selection.reasoningEffort
        return {
          provider: selection.provider,
          model: selection.model,
          ...(reasoningEffort === undefined ? {} : { reasoningEffort }),
        }
      }
    } catch (error) {
      this.logger?.warn?.(
        `agent-hub: agentDefaultModel.currentSelection failed: ${error?.message ?? error}`,
      )
    }
    return undefined
  }

  async #attachWorkspace(sessionId, cwd) {
    try {
      const registry = this.#optional('workspaceRegistry')
      if (!registry) return undefined
      let workspace
      try {
        if (typeof registry.resolveByPath === 'function') {
          workspace = await registry.resolveByPath(cwd)
        }
      } catch {
        workspace = undefined
      }
      if (!workspace && typeof registry.list === 'function') {
        workspace = registry
          .list()
          .find(
            (item) =>
              normalizedPath(item?.path) === normalizedPath(cwd) &&
              typeof item?.attachSession === 'function',
          )
      }
      if (!workspace || typeof workspace.attachSession !== 'function') return undefined
      await workspace.attachSession(sessionId)
      return workspace.id
    } catch (error) {
      this.logger?.warn?.(
        `agent-hub: workspace attach for session ${sessionId} failed (session remains usable): ${error?.message ?? error}`,
      )
      return undefined
    }
  }

  /**
   * Create a real top-level DSH session. `setup` explicitly mounts the
   * `standard` agent preset; meta.agentPreset alone is only header metadata.
   */
  async createSession(workPackage) {
    const cwd = workPackage?.worktree_path
    if (typeof cwd !== 'string' || cwd.trim() === '') {
      throw new Error(`work package ${workPackage?.id} has no worktree_path; refusing to create a session`)
    }
    const agents = this.#required('agents')
    const presets = this.#required('agentPresets')
    const sessionId = `hub-wp-${workPackage.id}-${this.randomUUID()}`
    const agentOptions = this.#agentOptions()
    const handle = await agents.create({
      sessionId,
      meta: { cwd, agentPreset: 'standard' },
      ...(agentOptions ? { agentOptions } : {}),
      setup: async (agentCtx) => {
        await presets.mount(agentCtx, 'standard')
      },
    })
    const agent = handle?.agent
    const session = agent?.session
    if (!agent || !session) {
      throw new Error('ctx.agents.create returned no agent/session handle')
    }
    const actualId = agent.id ?? session.id ?? session.header?.id ?? sessionId
    this.liveAgents.set(actualId, agent)
    this.liveHandles.set(actualId, handle)
    try {
      this.#ownSession(actualId, agent)
      this.#installSessionHooks(actualId, agent)
      const title = `[${workPackage.code}] ${workPackage.title}`
      await this.#required('sessionTitle').rename(session, title)
      await this.#attachWorkspace(actualId, cwd)
      return { handle, agent, session, sessionId: actualId, title }
    } catch (error) {
      this.#releaseSessionHooks(actualId)
      this.#forgetSessionOwnership(actualId)
      this.liveAgents.delete(actualId)
      this.liveHandles.delete(actualId)
      try {
        await handle?.dispose?.()
      } catch {
        // Preserve the original setup error.
      }
      throw error
    }
  }

  getAgent(sessionId) {
    try {
      const agents = this.#optional('agents')
      if (agents && typeof agents.get === 'function') {
        const live = agents.get(sessionId)
        if (live) this.liveAgents.set(sessionId, live)
        // ctx.agents.get is the authoritative liveness check: an archived or
        // disposed session must fall through to ctx.agents.resume.
        return live ?? undefined
      }
    } catch {
      // Fall through to the handle cache only when the Host getter is broken.
    }
    return this.liveAgents.get(sessionId)
  }

  async resume(sessionId) {
    const agents = this.#required('agents')
    const agentOptions = this.#agentOptions()
    const handle = await agents.resume({
      resumeSessionId: sessionId,
      ...(agentOptions ? { agentOptions } : {}),
    })
    const agent = handle?.agent
    if (!agent) throw new Error(`ctx.agents.resume returned no agent for ${sessionId}`)
    this.liveAgents.set(sessionId, agent)
    this.liveHandles.set(sessionId, handle)
    this.#ownSession(sessionId, agent)
    this.#installSessionHooks(sessionId, agent)
    return { handle, agent }
  }

  async ensureAgent(sessionId) {
    const live = this.getAgent(sessionId)
    if (live) return live
    return (await this.resume(sessionId)).agent
  }

  getSession(sessionId, agent) {
    return agent?.session ?? this.getAgent(sessionId)?.session ?? undefined
  }

  measureTokens(agentOrSession) {
    const session = agentOrSession?.session ?? agentOrSession
    if (!session) return null
    try {
      const meter = this.#required('tokenMeter')
      const measurement = meter.measure(session)
      const total = Number(measurement?.totalTokens)
      return Number.isFinite(total) && total >= 0 ? Math.trunc(total) : null
    } catch (error) {
      this.logger?.warn?.(
        `agent-hub: tokenMeter.measure failed for session ${session.id ?? 'unknown'}: ${error?.message ?? error}`,
      )
      return null
    }
  }

  async followup(agent, text) {
    if (!agent || typeof agent.followup !== 'function') {
      throw new Error('cannot send followup: target agent is unavailable')
    }
    const message = makeUserMessage(text)
    agent.followup(message)
    return message
  }

  /**
   * Best-effort disposal for a session that reached a terminal package
   * transition (merge/cancel). A failing handle.dispose is logged as a
   * warning and never allowed to abort the caller's cleanup: the in-memory
   * agent/handle entries are dropped even when the Host dispose throws.
   */
  async dispose(sessionId) {
    const handle = this.liveHandles.get(sessionId)
    this.#releaseSessionHooks(sessionId)
    this.#forgetSessionOwnership(sessionId)
    this.liveHandles.delete(sessionId)
    this.liveAgents.delete(sessionId)
    if (!handle || typeof handle.dispose !== 'function') return false
    try {
      await handle.dispose()
      return true
    } catch (error) {
      this.logger?.warn?.(
        `agent-hub: dispose session ${sessionId} failed (cached state cleared): ${error?.message ?? error}`,
      )
      return false
    }
  }

  forget(sessionId) {
    this.liveAgents.delete(sessionId)
    // liveHandles deliberately stays tracked until dispose(sessionId): a
    // rotated session's handle can still be released on merge/cancel.
  }

  /**
   * Enumerate DSH sessions managed by Agent Hub and group them by initiative.
   * Uses Hub session_chain rows as the primary mapping and falls back to the
   * `[<WP-CODE>] ` title prefix so legacy/orphan sessions from earlier runs
   * remain manageable.
   */
  async listManagedSessions({ initiatives = [], packages = [], hubSessions = [] } = {}) {
    const workspaceRegistry = this.#optional('workspaceRegistry')
    const archivedSet = new Set(
      Array.isArray(workspaceRegistry?.archivedSessionIds)
        ? workspaceRegistry.archivedSessionIds
        : [],
    )
    const existingHeaders = new Map()
    const recordHeader = (header, activeInDsh = false) => {
      if (!header || typeof header !== 'object') return
      const id = header.id ?? header.sessionId
      if (typeof id !== 'string' || id.trim() === '') return
      const prev = existingHeaders.get(id)
      const title =
        typeof header.title === 'string' && header.title.trim() !== ''
          ? header.title
          : prev?.title ?? ''
      const updatedAt = header.updatedAt ?? header.updated_at ?? header.createdAt ?? prev?.updatedAt ?? 0
      existingHeaders.set(id, {
        id,
        title,
        updatedAt: Number(updatedAt) || 0,
        activeInDsh: Boolean(activeInDsh || prev?.activeInDsh),
      })
    }

    if (typeof workspaceRegistry?.listStoredHeaders === 'function') {
      try {
        const stored = await workspaceRegistry.listStoredHeaders()
        if (Array.isArray(stored)) {
          for (const header of stored) recordHeader(header, false)
        }
      } catch (error) {
        this.logger?.warn?.(
          `agent-hub: workspaceRegistry.listStoredHeaders failed: ${error?.message ?? error}`,
        )
      }
    }

    const sessionsService = this.#optional('sessions')
    if (sessionsService && typeof sessionsService.list === 'function') {
      try {
        const live = sessionsService.list()
        if (Array.isArray(live)) {
          for (const item of live) recordHeader(item?.header ?? item, true)
        }
      } catch (error) {
        this.logger?.warn?.(
          `agent-hub: sessions.list failed: ${error?.message ?? error}`,
        )
      }
    }

    const isDshHubSession = (row) => {
      if (!row || typeof row.session_id !== 'string' || row.session_id.trim() === '') return false
      const harness = typeof row.harness === 'string' ? row.harness.trim().toLowerCase() : ''
      return harness === 'dsh' || row.session_id.startsWith('hub-wp-')
    }

    for (const row of Array.isArray(hubSessions) ? hubSessions : []) {
      if (!isDshHubSession(row)) continue
      const sid = row.session_id
      if (!existingHeaders.has(sid) && typeof workspaceRegistry?.sessionKnown === 'function') {
        try {
          if (await workspaceRegistry.sessionKnown(sid)) {
            recordHeader({ id: sid, title: '' }, false)
          }
        } catch {
          // Ignore individual probe errors.
        }
      }
    }

    const initiativeById = new Map()
    for (const init of Array.isArray(initiatives) ? initiatives : []) {
      if (init && init.id !== undefined) initiativeById.set(Number(init.id), init)
    }
    const packageById = new Map()
    const packageByCode = new Map()
    for (const pkg of Array.isArray(packages) ? packages : []) {
      if (!pkg) continue
      if (pkg.id !== undefined) packageById.set(Number(pkg.id), pkg)
      if (typeof pkg.code === 'string' && pkg.code.trim() !== '') {
        packageByCode.set(pkg.code.trim().toUpperCase(), pkg)
      }
    }

    const groupsMap = new Map()
    const seenSessionIds = new Set()
    const ensureGroup = (initiative) => {
      if (initiative) {
        const key = `init:${initiative.id}`
        let group = groupsMap.get(key)
        if (!group) {
          const status = String(initiative.status ?? 'ACTIVE').toUpperCase()
          group = {
            key,
            initiativeId: Number(initiative.id),
            code: String(initiative.code ?? `#${initiative.id}`),
            title: String(initiative.title ?? ''),
            status,
            isTerminal: status === 'COMPLETED' || status === 'CANCELLED',
            updatedAt: Number(initiative.updated_at ?? initiative.created_at ?? 0) || 0,
            totalCount: 0,
            visibleCount: 0,
            archivedCount: 0,
            sessions: [],
          }
          groupsMap.set(key, group)
        }
        return group
      }
      const key = 'ORPHAN'
      let group = groupsMap.get(key)
      if (!group) {
        group = {
          key,
          initiativeId: null,
          code: 'LEGACY',
          title: '历史遗留工作包会话（未在当前中台库匹配）',
          status: 'ORPHAN',
          isTerminal: true,
          updatedAt: 0,
          totalCount: 0,
          visibleCount: 0,
          archivedCount: 0,
          sessions: [],
        }
        groupsMap.set(key, group)
      }
      return group
    }

    const pushSession = (group, item) => {
      group.sessions.push(item)
      group.totalCount += 1
      if (item.archived) group.archivedCount += 1
      else group.visibleCount += 1
      seenSessionIds.add(item.sessionId)
    }

    // Primary attribution via Hub session_chain rows.
    for (const row of Array.isArray(hubSessions) ? hubSessions : []) {
      if (!isDshHubSession(row)) continue
      const sid = row.session_id
      if (seenSessionIds.has(sid)) continue
      const header = existingHeaders.get(sid)
      if (!header) continue
      const pkg = packageById.get(Number(row.work_package_id))
      const initiative = pkg ? initiativeById.get(Number(pkg.initiative_id)) : null
      if (!initiative) continue
      const title =
        header.title && header.title.trim() !== ''
          ? header.title
          : pkg
            ? `[${pkg.code}] ${pkg.title ?? ''}`.trim()
            : sid
      pushSession(ensureGroup(initiative), {
        sessionId: sid,
        title,
        workPackageId: pkg ? Number(pkg.id) : null,
        workPackageCode: pkg?.code ?? null,
        workPackageStatus: pkg?.status ?? null,
        sessionStatus: row.status ?? null,
        archived: archivedSet.has(sid),
        activeInDsh: Boolean(header.activeInDsh || this.getAgent(sid)),
      })
    }

    // Fallback attribution by `[<WP-CODE>] ` title prefix for legacy/orphan sessions.
    for (const [sid, header] of existingHeaders.entries()) {
      if (seenSessionIds.has(sid)) continue
      const match = /^\[([A-Za-z0-9_-]+)\]\s/.exec(header.title ?? '')
      if (!match) continue
      const code = match[1]
      const pkg = packageByCode.get(code.toUpperCase())
      if (pkg) {
        const initiative = initiativeById.get(Number(pkg.initiative_id))
        if (initiative) {
          pushSession(ensureGroup(initiative), {
            sessionId: sid,
            title: header.title,
            workPackageId: Number(pkg.id),
            workPackageCode: pkg.code,
            workPackageStatus: pkg.status ?? null,
            sessionStatus: null,
            archived: archivedSet.has(sid),
            activeInDsh: Boolean(header.activeInDsh || this.getAgent(sid)),
          })
          continue
        }
      }
      if (/^WP-/i.test(code)) {
        const group = ensureGroup(null)
        group.updatedAt = Math.max(group.updatedAt, header.updatedAt || 0)
        pushSession(group, {
          sessionId: sid,
          title: header.title,
          workPackageId: null,
          workPackageCode: code,
          workPackageStatus: null,
          sessionStatus: null,
          archived: archivedSet.has(sid),
          activeInDsh: Boolean(header.activeInDsh || this.getAgent(sid)),
        })
      }
    }

    const groups = [...groupsMap.values()].sort((a, b) => {
      const rank = (g) => {
        if (g.isTerminal && g.visibleCount > 0) return 0
        if (g.isTerminal) return 1
        return 2
      }
      const diff = rank(a) - rank(b)
      if (diff !== 0) return diff
      return (b.updatedAt || 0) - (a.updatedAt || 0)
    })

    let sessions = 0
    let visible = 0
    let archived = 0
    for (const group of groups) {
      sessions += group.totalCount
      visible += group.visibleCount
      archived += group.archivedCount
    }

    return {
      capabilities: {
        archive: typeof workspaceRegistry?.archiveSession === 'function',
        delete: typeof workspaceRegistry?.deleteSession === 'function',
      },
      groups,
      totals: {
        groups: groups.length,
        sessions,
        visible,
        archived,
      },
    }
  }

  /**
   * Batch archive or delete DSH sessions. Protected session ids are skipped
   * before touching handles or registry state.
   */
  async cleanupSessions({ action, sessionIds = [], protectedSessionIds = new Set() } = {}) {
    if (action !== 'archive' && action !== 'delete') {
      throw new Error(`unsupported cleanup action: ${String(action)}`)
    }
    const workspaceRegistry = this.#optional('workspaceRegistry')
    const protectedSet =
      protectedSessionIds instanceof Set ? protectedSessionIds : new Set(protectedSessionIds ?? [])
    const uniqueIds = []
    const seen = new Set()
    for (const raw of Array.isArray(sessionIds) ? sessionIds : []) {
      if (typeof raw !== 'string') continue
      const id = raw.trim()
      if (id === '' || seen.has(id)) continue
      seen.add(id)
      uniqueIds.push(id)
    }

    const results = []
    let succeeded = 0
    let skipped = 0
    let failed = 0
    const isUnknownError = (error) =>
      error?.name === 'WorkspaceUnknownSessionError' ||
      /not found|unknown session/i.test(error?.message ?? '')
    const isActiveError = (error) =>
      error?.name === 'WorkspaceActiveSessionError' ||
      /active/i.test(error?.message ?? '')

    for (const sessionId of uniqueIds) {
      if (protectedSet.has(sessionId)) {
        skipped += 1
        results.push({
          sessionId,
          status: 'skipped',
          reason: '所属需求单仍在推进中，已保护跳过',
        })
        continue
      }
      await this.dispose(sessionId)
      if (action === 'archive') {
        if (typeof workspaceRegistry?.archiveSession !== 'function') {
          failed += 1
          results.push({ sessionId, status: 'failed', reason: '当前 DSH 未提供归档接口' })
          continue
        }
        if (
          Array.isArray(workspaceRegistry.archivedSessionIds) &&
          workspaceRegistry.archivedSessionIds.includes(sessionId)
        ) {
          skipped += 1
          results.push({ sessionId, status: 'skipped', reason: '已归档' })
          continue
        }
        try {
          await workspaceRegistry.archiveSession(sessionId, { stopActivity: false })
          succeeded += 1
          results.push({ sessionId, status: 'succeeded' })
        } catch (error) {
          if (isUnknownError(error)) {
            skipped += 1
            results.push({ sessionId, status: 'skipped', reason: '会话不存在或已删除' })
          } else if (isActiveError(error)) {
            failed += 1
            results.push({ sessionId, status: 'failed', reason: '会话仍在运行中，已跳过' })
          } else {
            failed += 1
            results.push({
              sessionId,
              status: 'failed',
              reason: error?.message ?? String(error),
            })
          }
        }
      } else {
        if (typeof workspaceRegistry?.deleteSession !== 'function') {
          failed += 1
          results.push({ sessionId, status: 'failed', reason: '当前 DSH 未提供删除接口' })
          continue
        }
        try {
          await workspaceRegistry.deleteSession(sessionId)
          succeeded += 1
          results.push({ sessionId, status: 'succeeded' })
        } catch (error) {
          if (isUnknownError(error)) {
            skipped += 1
            results.push({ sessionId, status: 'skipped', reason: '会话不存在或已删除' })
          } else {
            failed += 1
            results.push({
              sessionId,
              status: 'failed',
              reason: error?.message ?? String(error),
            })
          }
        }
      }
    }

    return {
      ok: true,
      action,
      requested: uniqueIds.length,
      succeeded,
      skipped,
      failed,
      results,
    }
  }
}
