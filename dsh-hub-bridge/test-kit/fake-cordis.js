function normalizedPath(value) {
  let path = String(value ?? '').replaceAll('\\', '/').replace(/\/+$/, '')
  if (process.platform === 'win32') path = path.toLowerCase()
  return path
}

export function silentLogger() {
  const entries = []
  const push = (level) => (message) => entries.push({ level, message: String(message) })
  return {
    entries,
    debug: push('debug'),
    info: push('info'),
    warn: push('warn'),
    error: push('error'),
  }
}

export function createFakeCordis({ trace = [] } = {}) {
  const listeners = new Map()
  const effects = []
  const workspaces = new Map()
  const liveAgents = new Map()
  const tokenOverrides = new Map()
  const pendingInputs = new Map()
  const calls = []
  const followups = []
  const tools = new Map()
  const disposedAgents = []
  const disposeAttempts = []
  const disposeFailures = new Map()
  const resumeCalls = []

  const ctx = {
    calls,
    followups,
    tools,
    workspaces,
    disposedAgents,
    disposeAttempts,
    disposeFailures,
    resumeCalls,
    trace,
    attachWorkspaceFails: false,
    workspaceResolveThrows: false,
    tokenOverrides,
    pendingInputs,
    agentCtxFor: new Map(),
    on(eventName, listener) {
      const list = listeners.get(eventName) ?? []
      list.push(listener)
      listeners.set(eventName, list)
      return () => {
        const current = listeners.get(eventName) ?? []
        listeners.set(
          eventName,
          current.filter((item) => item !== listener),
        )
      }
    },
    async emit(eventName, ...args) {
      const results = []
      for (const listener of [...(listeners.get(eventName) ?? [])]) {
        results.push(await listener(...args))
      }
      return Promise.all(results)
    },
    listenerCount(eventName) {
      return (listeners.get(eventName) ?? []).length
    },
    effect(callback) {
      const dispose = callback()
      if (typeof dispose === 'function') effects.push(dispose)
      return dispose
    },
    async dispose() {
      for (const dispose of effects.splice(0).reverse()) await dispose()
      for (const name of [...listeners.keys()]) listeners.delete(name)
    },
    registerWorkspace(path, options = {}) {
      const workspace = {
        id: options.id ?? `ws-${workspaces.size + 1}`,
        path,
        attachedSessions: [],
        async attachSession(sessionId) {
          calls.push({ service: 'workspace', method: 'attachSession', path, sessionId })
          trace.push({ kind: 'dsh', service: 'workspace', method: 'attachSession', path, sessionId })
          if (options.failAttach || ctx.attachWorkspaceFails) {
            throw new Error('simulated workspace attach failure')
          }
          workspace.attachedSessions.push(sessionId)
        },
      }
      workspaces.set(normalizedPath(path), workspace)
      return workspace
    },
  }

  ctx.agentPresets = {
    async mount(agentCtx, id) {
      const call = {
        service: 'agentPresets',
        method: 'mount',
        agentCtx,
        preset: id,
      }
      calls.push(call)
      trace.push({ kind: 'dsh', ...call })
      ctx.agentCtxFor.set(agentCtx.__sessionId, agentCtx)
      agentCtx.mounted = [...(agentCtx.mounted ?? []), id]
      return undefined
    },
  }

  ctx.sessionTitle = {
    async rename(session, title) {
      const call = { service: 'sessionTitle', method: 'rename', sessionId: session.id, title }
      calls.push(call)
      trace.push({ kind: 'dsh', ...call })
      session.title = title
      return { title }
    },
  }

  ctx.workspaceRegistry = {
    async resolveByPath(path) {
      calls.push({ service: 'workspaceRegistry', method: 'resolveByPath', path })
      if (ctx.workspaceResolveThrows) throw new Error('simulated resolveByPath failure')
      return workspaces.get(normalizedPath(path))
    },
    list() {
      return [...workspaces.values()]
    },
  }

  ctx.tokenMeter = {
    measure(session) {
      const totalTokens = tokenOverrides.get(session.id) ?? 0
      calls.push({ service: 'tokenMeter', method: 'measure', sessionId: session.id, totalTokens })
      return { totalTokens }
    },
  }

  ctx.sessionController = {
    async state({ sessionId }) {
      calls.push({ service: 'sessionController', method: 'state', sessionId })
      return { running: true, pendingInput: pendingInputs.get(sessionId) ?? [] }
    },
  }

  function makeAgent(sessionId, session) {
    return {
      id: sessionId,
      session,
      followups: [],
      followup(message) {
        this.followups.push(message)
        followups.push({ sessionId, message })
        const call = { service: 'agent', method: 'followup', sessionId, message }
        calls.push(call)
        trace.push({ kind: 'dsh', ...call })
      },
    }
  }

  function makeHandle(sessionId, agent) {
    return {
      agent,
      async dispose() {
        disposeAttempts.push(sessionId)
        calls.push({ service: 'agents', method: 'dispose', sessionId })
        const failure = disposeFailures.get(sessionId)
        if (failure) throw failure
        disposedAgents.push(sessionId)
        if (liveAgents.get(sessionId) === agent) liveAgents.delete(sessionId)
      },
    }
  }

  ctx.failDispose = (sessionId, message = 'simulated dispose failure') => {
    disposeFailures.set(sessionId, message instanceof Error ? message : new Error(String(message)))
  }

  ctx.agents = {
    async create(options) {
      const call = { service: 'agents', method: 'create', options }
      calls.push(call)
      trace.push({ kind: 'dsh', ...call })
      const session = {
        id: options.sessionId,
        title: null,
        meta: options.meta,
        header: { meta: options.meta },
      }
      const agent = makeAgent(options.sessionId, session)
      const agentCtx = { __sessionId: options.sessionId, mounted: [] }
      if (typeof options.setup === 'function') {
        await options.setup(agentCtx, agent)
      }
      liveAgents.set(options.sessionId, agent)
      return makeHandle(options.sessionId, agent)
    },
    get(sessionId) {
      return liveAgents.get(sessionId)
    },
    async resume(options) {
      const resumeSessionId = options.resumeSessionId
      resumeCalls.push(resumeSessionId)
      const call = {
        service: 'agents',
        method: 'resume',
        sessionId: resumeSessionId,
        ...(options.agentOptions ? { agentOptions: options.agentOptions } : {}),
      }
      calls.push(call)
      trace.push({ kind: 'dsh', ...call })
      const existing = liveAgents.get(resumeSessionId)
      if (existing) return makeHandle(resumeSessionId, existing)
      const session = {
        id: resumeSessionId,
        title: null,
        meta: { cwd: null, agentPreset: 'standard' },
        header: { meta: { cwd: null, agentPreset: 'standard' } },
      }
      const agent = makeAgent(resumeSessionId, session)
      liveAgents.set(resumeSessionId, agent)
      return makeHandle(resumeSessionId, agent)
    },
    takeOffline(sessionId) {
      liveAgents.delete(sessionId)
    },
    markLive(sessionId) {
      const existing = liveAgents.get(sessionId)
      if (existing) return existing
      const session = { id: sessionId, title: null, header: { meta: {} } }
      const agent = makeAgent(sessionId, session)
      liveAgents.set(sessionId, agent)
      return agent
    },
  }

  const toolDefs = []
  ctx.tools.register = (tool) => {
    tools.set(tool.name, tool)
    toolDefs.push(tool)
    const call = { service: 'tools', method: 'register', tool: tool.name }
    calls.push(call)
    trace.push({ kind: 'dsh', ...call })
    return () => tools.delete(tool.name)
  }
  ctx.toolDefs = toolDefs

  ctx.setTokens = (sessionId, totalTokens) => tokenOverrides.set(sessionId, totalTokens)
  ctx.setPendingInput = (sessionId, pendingInput) => pendingInputs.set(sessionId, pendingInput)
  ctx.liveAgent = (sessionId) => liveAgents.get(sessionId)
  return ctx
}

export async function waitFor(predicate, { timeoutMs = 3000, intervalMs = 10, message } = {}) {
  const deadline = Date.now() + timeoutMs
  let lastError
  while (Date.now() < deadline) {
    try {
      const result = await predicate()
      if (result) return result
    } catch (error) {
      lastError = error
    }
    await new Promise((resolve) => setTimeout(resolve, intervalMs))
  }
  const suffix = lastError ? ` (last error: ${lastError.message})` : ''
  throw new Error(`${message ?? 'condition not met before timeout'}${suffix}`)
}

export function delay(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

export const TEST_DEFINE_TOOL = (definition) => Object.freeze({ ...definition })
