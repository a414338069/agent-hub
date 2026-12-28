function errorText(error) {
  if (typeof error === 'string') return error
  if (error && typeof error === 'object') {
    if (typeof error.message === 'string') return error.message
    try {
      return JSON.stringify(error)
    } catch {
      return String(error)
    }
  }
  return String(error ?? 'unknown error')
}

function pendingInputOf(state) {
  if (Array.isArray(state?.pendingInput)) return state.pendingInput
  if (Array.isArray(state?.state?.pendingInput)) return state.state.pendingInput
  return []
}

/**
 * Lifecycle watchdogs built only on documented DSH 0.4.0-alpha.1 signals:
 * - normal turn completion: session/event turn/end with reason.kind === completed
 * - execution errors: agent/error or turn/end reason.kind === error
 * - blocked-on-human: agent/paused followed by an explicit pendingInput probe
 * - running heartbeats: agent/status running/idle
 */
export class WatchdogManager {
  constructor({
    ctx,
    client,
    config,
    logger = console,
    getBinding,
    getSignal,
    onTurnCompleted,
  }) {
    this.ctx = ctx
    this.client = client
    this.config = config
    this.logger = logger
    this.getBinding = getBinding
    this.getSignal = getSignal
    this.onTurnCompleted = onTurnCompleted
    this.disposers = []
    this.heartbeats = new Map()
    this.errorReported = new Set()
    this.errorInFlight = new Map()
    this.blockedReported = new Set()
    this.blockedInFlight = new Map()
    this.pauseKeysBySession = new Map()
    this.started = false
    this.stopped = false
  }

  start() {
    if (this.started) return
    this.started = true
    this.on('agent/error', (payload) => this.#onAgentError(payload))
    this.on('agent/status', (payload) => this.#onAgentStatus(payload))
    this.on('agent/paused', (payload) => this.#onAgentPaused(payload))
    this.on('agent/resumed', (payload) => this.#onAgentResumed(payload))
    this.on('agent/disposed', (payload) => this.#onAgentDisposed(payload))
    this.on('session/event', (session, event) => this.#onSessionEvent(session, event))
  }

  on(eventName, handler) {
    if (typeof this.ctx?.on !== 'function') return
    const wrapped = (...args) => {
      if (this.stopped) return
      return Promise.resolve(handler(...args)).catch((error) => {
        if (!this.stopped && !this.getSignal?.()?.aborted) {
          this.logger?.warn?.(`agent-hub: ${eventName} handler failed: ${errorText(error)}`)
        }
      })
    }
    const disposer = this.ctx.on(eventName, wrapped)
    if (typeof disposer === 'function') this.disposers.push(disposer)
  }

  #sessionIdOfAgent(agent) {
    return agent?.id ?? agent?.session?.id
  }

  #requireBinding(sessionId) {
    if (!sessionId) return undefined
    return this.getBinding(sessionId)
  }

  async #onAgentError(payload) {
    const sessionId = this.#sessionIdOfAgent(payload?.agent)
    await this.#reportError(sessionId, payload?.turn, payload?.error)
  }

  async #reportError(sessionId, turn, error) {
    const workPackageId = this.#requireBinding(sessionId)
    if (workPackageId === undefined) return
    const key = `error:${sessionId}:${turn ?? 'unknown'}`
    if (this.errorReported.has(key)) return
    if (this.errorInFlight.has(key)) return this.errorInFlight.get(key)
    const detail = `DSH 会话 ${sessionId} 在 turn ${turn ?? '?'} 异常终止：${errorText(error)}`
    const promise = this.client
      .post(
        `/api/work-packages/${workPackageId}/escalate`,
        { kind: 'execution_anomaly', anomaly: 'error', detail },
        { signal: this.getSignal?.() },
      )
      .then(() => {
        this.errorReported.add(key)
      })
      .finally(() => {
        this.errorInFlight.delete(key)
      })
    this.errorInFlight.set(key, promise)
    return promise
  }

  async #onAgentPaused(payload) {
    const sessionId = this.#sessionIdOfAgent(payload?.agent)
    const workPackageId = this.#requireBinding(sessionId)
    if (workPackageId === undefined) return
    let state
    try {
      state = await this.ctx.sessionController.state({ sessionId })
    } catch (error) {
      this.logger?.warn?.(
        `agent-hub: sessionController.state(${sessionId}) failed after agent/paused: ${errorText(error)}`,
      )
      return
    }
    const blocking = [
      ...new Set(
        pendingInputOf(state).filter((item) => item === 'approval' || item === 'question'),
      ),
    ]
    if (blocking.length === 0) return
    const key = `pause:${sessionId}:${String(payload?.id ?? 'unknown')}`
    if (this.blockedReported.has(key)) return
    if (this.blockedInFlight.has(key)) return this.blockedInFlight.get(key)
    let keys = this.pauseKeysBySession.get(sessionId)
    if (!keys) {
      keys = new Set()
      this.pauseKeysBySession.set(sessionId, keys)
    }
    keys.add(key)
    const detail = `DSH 会话 ${sessionId} 等待人工输入（pendingInput: ${blocking.join(', ')}；pause=${String(payload?.id ?? 'unknown')}）`
    const promise = this.client
      .post(
        `/api/work-packages/${workPackageId}/escalate`,
        { kind: 'execution_anomaly', anomaly: 'blocked', detail },
        { signal: this.getSignal?.() },
      )
      .then(() => {
        this.blockedReported.add(key)
      })
      .finally(() => {
        this.blockedInFlight.delete(key)
      })
    this.blockedInFlight.set(key, promise)
    return promise
  }

  #onAgentResumed(payload) {
    const sessionId = this.#sessionIdOfAgent(payload?.agent)
    if (!sessionId) return
    for (const key of this.pauseKeysBySession.get(sessionId) ?? []) {
      this.blockedReported.delete(key)
    }
    this.pauseKeysBySession.delete(sessionId)
  }

  #onAgentDisposed(payload) {
    const sessionId = this.#sessionIdOfAgent(payload?.agent)
    if (sessionId) this.clearSession(sessionId)
  }

  async #onSessionEvent(session, event) {
    if (!event || event.type !== 'turn/end') return
    const sessionId = session?.id ?? event.sessionId
    if (!sessionId) return
    const kind = event.reason?.kind
    if (kind === 'error') {
      await this.#reportError(sessionId, event.turn, event.reason?.error)
      return
    }
    if (kind === 'completed') {
      await this.onTurnCompleted?.({ session, event })
    }
  }

  #onAgentStatus(payload) {
    const sessionId = this.#sessionIdOfAgent(payload?.agent)
    if (!sessionId) return
    if (payload?.status === 'running') this.#startHeartbeat(sessionId)
    else if (payload?.status === 'idle') this.stopHeartbeat(sessionId)
  }

  #startHeartbeat(sessionId) {
    if (this.#requireBinding(sessionId) === undefined) return
    if (this.heartbeats.has(sessionId)) return
    const tick = () => {
      const workPackageId = this.#requireBinding(sessionId)
      if (workPackageId === undefined || this.stopped) return
      this.client
        .post(`/api/work-packages/${workPackageId}/heartbeat`, undefined, {
          signal: this.getSignal?.(),
        })
        .catch((error) => {
          if (!this.stopped && !this.getSignal?.()?.aborted) {
            this.logger?.debug?.(
              `agent-hub: heartbeat for ${sessionId} failed: ${errorText(error)}`,
            )
          }
        })
    }
    tick()
    const timer = setInterval(tick, this.config.heartbeatIntervalMs)
    timer.unref?.()
    this.heartbeats.set(sessionId, timer)
  }

  stopHeartbeat(sessionId) {
    const timer = this.heartbeats.get(sessionId)
    if (timer !== undefined) {
      clearInterval(timer)
      this.heartbeats.delete(sessionId)
    }
  }

  clearSession(sessionId) {
    this.stopHeartbeat(sessionId)
    for (const key of this.pauseKeysBySession.get(sessionId) ?? []) {
      this.blockedReported.delete(key)
    }
    this.pauseKeysBySession.delete(sessionId)
  }

  stop() {
    this.stopped = true
    for (const timer of this.heartbeats.values()) clearInterval(timer)
    this.heartbeats.clear()
    for (const disposer of this.disposers.splice(0)) {
      try {
        disposer()
      } catch {
        // Plugin teardown is best effort.
      }
    }
  }
}
