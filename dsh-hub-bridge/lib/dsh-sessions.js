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
}
