import { HubHttpError } from './http.js'
import { buildRotationText } from './messages.js'

// A package in any of these states must never receive a waterline handoff
// prompt: the delivery seat is not expected to work (or may no longer work),
// and a late prompt would race the resolved decision / terminal cleanup.
export const ROTATION_BLOCKED_STATUSES = Object.freeze([
  'BLOCKED_ON_HUMAN',
  'PAUSED',
  'DONE',
  'CANCELLED',
])
const ROTATION_BLOCKED = new Set(ROTATION_BLOCKED_STATUSES)

/**
 * Waterline policy for one delivery-seat session at a submission/completion
 * boundary. `promptedSessions` is the durable in-process guard that ensures the
 * final hub_save_handoff prompt is sent at most once per DSH session.
 */
export class RotationManager {
  constructor({
    client,
    sessions,
    config,
    logger = console,
    onPrompting,
    onPrompted,
    onPromptFailed,
  }) {
    this.client = client
    this.sessions = sessions
    this.config = config
    this.logger = logger
    this.onPrompting = onPrompting
    this.onPrompted = onPrompted
    this.onPromptFailed = onPromptFailed
    this.promptedSessions = new Set()
    this.archivedSessions = new Set()
  }

  isPrompted(sessionId) {
    return this.promptedSessions.has(sessionId)
  }

  markArchived(sessionId) {
    this.archivedSessions.add(sessionId)
  }

  /**
   * Measure tokens, report the new waterline, then decide using ONLY the
   * server's `should_rotate`. The hub's persisted /api/config thresholds are
   * the single source of truth; local config is a display mirror and must not
   * trigger rotation on its own (no min/max split brain). Note that a hub
   * predating should_rotate simply never rotates rather than guessing locally.
   * Called after every hub_submit response and completed turn boundary.
   */
  async sampleAndMaybePrompt({
    workPackage,
    sessionId,
    agent,
    session,
    signal,
    boundary,
  }) {
    if (!workPackage || !sessionId) return { skipped: 'missing-identity' }
    if (this.archivedSessions.has(sessionId)) return { skipped: 'archived' }
    let current = workPackage
    try {
      const fresh = await this.client.get(`/api/work-packages/${workPackage.id}`, { signal })
      if (fresh && typeof fresh === 'object') current = fresh
    } catch (error) {
      if (error instanceof HubHttpError && error.status === 404) {
        return { skipped: 'inactive' }
      }
      throw error
    }
    if (ROTATION_BLOCKED.has(current.status)) {
      return { skipped: 'status', status: current.status }
    }

    const sessionObject = session ?? this.sessions.getSession(sessionId, agent)
    const tokenUsed = this.sessions.measureTokens(sessionObject)
    if (tokenUsed !== null) {
      try {
        await this.client.post(
          `/api/work-packages/${workPackage.id}/sessions`,
          { action: 'update_usage', session_id: sessionId, token_used: tokenUsed },
          { signal },
        )
      } catch (error) {
        if (error instanceof HubHttpError && (error.status === 404 || error.status === 409)) {
          return { skipped: 'inactive' }
        }
        throw error
      }
    }

    const listing = await this.client.get(
      `/api/work-packages/${workPackage.id}/sessions`,
      { signal },
    )
    const records = Array.isArray(listing?.sessions) ? listing.sessions : []
    const record = records.find((item) => item.session_id === sessionId)
    if (!record || record.status !== 'ACTIVE') return { skipped: 'inactive' }

    const recordedTokens = Number(record.token_used)
    const tokens =
      tokenUsed ?? (Number.isFinite(recordedTokens) && recordedTokens >= 0 ? recordedTokens : 0)
    const rounds = Number(record.rounds_in_session) || 0
    const byServer = Boolean(listing?.should_rotate)
    if (!byServer) {
      return { prompted: false, tokenUsed: tokens, rounds }
    }
    if (this.promptedSessions.has(sessionId)) {
      return { prompted: false, alreadyPrompted: true, tokenUsed: tokens, rounds }
    }

    const reason = {
      boundary,
      serverShouldRotate: byServer,
      tokensAtOrAboveThreshold: tokens >= this.config.handoffTokenThreshold,
      roundsAtOrAboveThreshold: rounds >= this.config.handoffRoundThreshold,
    }
    this.promptedSessions.add(sessionId)
    this.onPrompting?.({ workPackageId: workPackage.id, sessionId, tokenUsed: tokens, rounds, reason })
    try {
      const target = agent ?? (await this.sessions.ensureAgent(sessionId))
      await this.sessions.followup(
        target,
        buildRotationText({
          workPackage,
          tokenUsed: tokens,
          rounds,
          threshold: `${this.config.handoffTokenThreshold} tokens / ${this.config.handoffRoundThreshold} rounds`,
        }),
      )
    } catch (error) {
      this.promptedSessions.delete(sessionId)
      this.onPromptFailed?.({ workPackageId: workPackage.id, sessionId, error })
      throw error
    }
    this.onPrompted?.({ workPackageId: workPackage.id, sessionId, tokenUsed: tokens, rounds, reason })
    return { prompted: true, tokenUsed: tokens, rounds, reason }
  }
}
