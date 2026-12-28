import assert from 'node:assert/strict'
import test from 'node:test'

import { createBridge } from '../lib/bridge.js'
import { createFakeCordis, delay, silentLogger, waitFor } from '../test-kit/fake-cordis.js'
import {
  makeInitiative,
  makeTimelineEvent,
  makeWorkPackage,
  startMockHub,
  tempBranchFor,
  worktreePathFor,
} from '../test-kit/mock-hub.js'

function makeBridge(ctx, server, logger = silentLogger(), extraConfig = {}) {
  return createBridge({
    ctx,
    config: {
      baseUrl: server.url,
      reconnectBaseDelayMs: 5,
      reconnectMaxDelayMs: 20,
      heartbeatIntervalMs: 1000,
      ...extraConfig,
    },
    runtime: { logger },
  })
}

function inDevPackage(initiative, id, code) {
  return makeWorkPackage({
    id,
    code,
    initiative_id: initiative.id,
    status: 'IN_DEV',
    worktree_path: worktreePathFor(initiative, { id, code }),
    branch_name: tempBranchFor(initiative, { id, code }),
  })
}

function sessionRecord(overrides) {
  return {
    seq: 1,
    harness: 'dsh',
    seat: 'lead',
    status: 'ACTIVE',
    token_used: 0,
    rounds_in_session: 0,
    started_at: 1,
    ended_at: null,
    ...overrides,
  }
}

test('reconcile creates a new lead session after a FAILED predecessor even without a handoff and injects anomaly/ruling feedback', async () => {
  const initiative = makeInitiative({ id: 1 })
  const pkg = inDevPackage(initiative, 7, 'WP-FAILED-RECONCILE')
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [pkg],
    sessions: [
      sessionRecord({
        work_package_id: 7,
        session_id: 'failed-predecessor',
        status: 'FAILED',
        token_used: 12,
        rounds_in_session: 1,
        ended_at: 2,
      }),
    ],
    events: [
      makeTimelineEvent({
        id: 11,
        work_package_id: 7,
        event_type: 'work_package_state_changed',
        payload: {
          from: 'IN_DEV',
          to: 'BLOCKED_ON_HUMAN',
          reason: 'execution_anomaly',
          anomaly: 'error',
          detail: 'DSH 会话 failed-predecessor 异常终止：连接重置',
        },
      }),
      makeTimelineEvent({
        id: 12,
        work_package_id: 7,
        event_type: 'decision_created',
        payload: {
          code: 'DEC-ERRS-7',
          kind: 'EXECUTION_ANOMALY',
          background: '执行异常：连接重置',
        },
      }),
      makeTimelineEvent({
        id: 13,
        work_package_id: 7,
        event_type: 'decision_resolved',
        payload: {
          decision_id: 1,
          code: 'DEC-ERRS-7',
          action: 'RESET_RETRIES_AND_CONTINUE',
          comment: '按裁决继续：排查连接重置后恢复交付',
          status: 'IN_DEV',
        },
      }),
    ],
  })
  const ctx = createFakeCordis()
  const bridge = makeBridge(ctx, server)
  try {
    await bridge.reconcile({ initial: true })

    assert.equal(
      ctx.calls.filter((call) => call.service === 'agents' && call.method === 'create').length,
      1,
      'a FAILED lead must not be treated as an active session',
    )
    assert.equal(ctx.resumeCalls.length, 0, 'a FAILED session must not be resumed')
    assert.equal(ctx.followups.length, 1)
    const sessionId = ctx.followups[0].sessionId
    assert.notEqual(sessionId, 'failed-predecessor')
    assert.match(sessionId, /^hub-wp-7-/)

    const text = ctx.followups[0].message.content[0].text
    for (const expected of [
      '[decision_created]',
      '[decision_resolved]',
      '执行异常：连接重置',
      '按裁决继续：排查连接重置后恢复交付',
      'DEC-ERRS-7',
    ]) {
      assert.ok(text.includes(expected), `first prompt missing ${expected}: ${text}`)
    }
    assert.ok(
      !text.includes('最新接力单 v'),
      'without a handoff the successor must use the initial prompt shape and carry feedback',
    )

    const records = server.sessionList(7)
    assert.deepEqual(records.map((item) => item.status), ['FAILED', 'ACTIVE'])
    assert.equal(records[1].session_id, sessionId)
    assert.equal(records[1].harness, 'dsh')
    assert.equal(records[1].seat, 'lead')
    assert.equal(bridge.sessionBindings.get(sessionId), 7)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('decision_resolved back to IN_DEV creates a successor when the previous lead was marked FAILED', async () => {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({ id: 8, code: 'WP-FAILED-LIVE', initiative_id: 1 })
  const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
  const ctx = createFakeCordis()
  const bridge = makeBridge(ctx, server)
  try {
    bridge.start()
    await waitFor(() => ctx.followups.length === 1)
    await waitFor(() => server.sseClients.length === 1)
    const firstId = ctx.followups[0].sessionId

    const failed = server.sessionList(8)[0]
    assert.equal(failed.status, 'ACTIVE')
    failed.status = 'FAILED'
    failed.ended_at = Date.now()
    server.findPackage(8).status = 'BLOCKED_ON_HUMAN'
    server.emit({
      initiative_id: 1,
      work_package_id: 8,
      event_type: 'work_package_state_changed',
      actor: 'system',
      payload: {
        from: 'IN_DEV',
        to: 'BLOCKED_ON_HUMAN',
        reason: 'execution_anomaly',
        anomaly: 'error',
        detail: 'DSH 会话异常终止：模型断线',
      },
    })
    server.emit({
      initiative_id: 1,
      work_package_id: 8,
      event_type: 'decision_created',
      actor: 'system',
      payload: {
        code: 'DEC-ERR-8',
        kind: 'EXECUTION_ANOMALY',
        background: '执行异常：模型断线',
      },
    })
    await delay(20)
    assert.equal(ctx.followups.length, 1, 'a blocked package must not get a new session yet')

    server.findPackage(8).status = 'IN_DEV'
    server.emit({
      initiative_id: 1,
      work_package_id: 8,
      event_type: 'decision_resolved',
      actor: 'owner',
      payload: {
        decision_id: 1,
        code: 'DEC-ERR-8',
        action: 'RESET_RETRIES_AND_CONTINUE',
        comment: '恢复交付：排查模型断线后继续',
        status: 'IN_DEV',
      },
    })

    await waitFor(() => ctx.followups.length === 2, {
      message: 'decision_resolved IN_DEV must create a successor after a FAILED lead',
    })
    const secondId = ctx.followups[1].sessionId
    assert.notEqual(secondId, firstId)
    assert.match(secondId, /^hub-wp-8-/)
    assert.equal(ctx.resumeCalls.length, 0, 'the FAILED predecessor must not be resumed')
    const text = ctx.followups[1].message.content[0].text
    for (const expected of [
      '[decision_created]',
      '[decision_resolved]',
      '模型断线',
      '恢复交付：排查模型断线后继续',
    ]) {
      assert.ok(text.includes(expected), `successor prompt missing ${expected}: ${text}`)
    }
    assert.ok(!text.includes('最新接力单 v'), 'no handoff exists for this package')
    assert.deepEqual(
      server.sessionList(8).map((item) => item.status),
      ['FAILED', 'ACTIVE'],
    )
    assert.equal(server.sessionList(8)[1].session_id, secondId)
    assert.equal(bridge.sessionBindings.get(secondId), 8)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('merge_succeeded disposes the session handle, clears bindings/heartbeats, and claims the queued package', async () => {
  const initiative = makeInitiative({ id: 1, max_concurrency: 1 })
  const first = makeWorkPackage({ id: 31, code: 'WP-MERGE-HANDLE', initiative_id: 1 })
  const second = makeWorkPackage({ id: 32, code: 'WP-MERGE-NEXT', initiative_id: 1 })
  const server = await startMockHub({ initiatives: [initiative], packages: [first, second] })
  const ctx = createFakeCordis()
  const bridge = makeBridge(ctx, server)
  try {
    bridge.start()
    await waitFor(() => ctx.followups.length === 1)
    await waitFor(() => server.sseClients.length === 1)
    const firstId = ctx.followups[0].sessionId
    const connection = new URL(server.sseConnections[0].url, 'http://placeholder')
    assert.equal(connection.pathname, '/api/events')
    assert.equal(connection.searchParams.get('client'), 'dsh_bridge')

    await ctx.emit('agent/status', { agent: ctx.liveAgent(firstId), status: 'running' })
    await waitFor(() => bridge.watchdog.heartbeats.has(firstId))
    const heartbeatCount = () =>
      server.requests.filter(
        (request) =>
          request.method === 'POST' && request.path === '/api/work-packages/31/heartbeat',
      ).length
    await waitFor(() => heartbeatCount() >= 1)
    const beatsBefore = heartbeatCount()

    server.findPackage(31).status = 'DONE'
    server.emit({
      initiative_id: 1,
      work_package_id: 31,
      event_type: 'merge_succeeded',
      actor: 'system',
      payload: { from: 'MERGING', to: 'DONE' },
    })

    await waitFor(() => ctx.disposedAgents.includes(firstId), {
      message: 'merge_succeeded must dispose the session handle',
    })
    await waitFor(() => ctx.followups.length === 2, {
      message: 'the queued package should be claimed after merge',
    })
    assert.equal(ctx.disposeAttempts.filter((id) => id === firstId).length, 1)
    assert.equal(bridge.sessionBindings.has(firstId), false)
    assert.equal(bridge.sessions.liveAgents.has(firstId), false)
    assert.equal(bridge.sessions.liveHandles.has(firstId), false)
    assert.equal(bridge.watchdog.heartbeats.has(firstId), false)
    const record = bridge.records.get(31)
    assert.equal(record.sessionId, null)
    assert.equal(record.sessionIds.size, 0)
    assert.equal(record.archivedSessionIds.size, 0)
    assert.equal(ctx.liveAgent(firstId), undefined)

    await delay(30)
    assert.equal(heartbeatCount(), beatsBefore, 'heartbeat timer must stop after merge cleanup')
    assert.equal(server.findPackage(32).status, 'IN_DEV')
    const nextSessionId = ctx.followups[1].sessionId
    assert.equal(server.sessionList(32)[0].session_id, nextSessionId)
    assert.equal(bridge.sessionBindings.get(nextSessionId), 32)
    assert.equal(server.sseConnections.length, 1, 'the cleanup must not require a reconnect')
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('dispose failure is swallowed with a warning, memory is still cleared, and a resumed handle is released', async () => {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({ id: 41, code: 'WP-DISPOSE-FAIL', initiative_id: 1 })
  const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
  const ctx = createFakeCordis()
  const logger = silentLogger()
  const bridge = makeBridge(ctx, server, logger)
  try {
    bridge.start()
    await waitFor(() => ctx.followups.length === 1)
    await waitFor(() => server.sseClients.length === 1)
    const sessionId = ctx.followups[0].sessionId

    ctx.agents.takeOffline(sessionId)
    server.emit({
      initiative_id: 1,
      work_package_id: 41,
      event_type: 'review_rejected',
      payload: { comment: '离线会话恢复后继续' },
    })
    await waitFor(() => ctx.followups.length === 2)
    assert.deepEqual(ctx.resumeCalls, [sessionId])
    assert.equal(
      bridge.sessions.liveHandles.has(sessionId),
      true,
      'the handle returned by resume must be tracked for later disposal',
    )

    await ctx.emit('agent/status', { agent: ctx.liveAgent(sessionId), status: 'running' })
    await waitFor(() => bridge.watchdog.heartbeats.has(sessionId))
    ctx.failDispose(sessionId, 'EBUSY: resource busy or locked, os error 32')

    server.findPackage(41).status = 'DONE'
    server.emit({
      initiative_id: 1,
      work_package_id: 41,
      event_type: 'merge_succeeded',
      payload: { from: 'MERGING', to: 'DONE' },
    })

    await waitFor(() => ctx.disposeAttempts.includes(sessionId))
    await waitFor(
      () =>
        !bridge.sessionBindings.has(sessionId) && !bridge.sessions.liveAgents.has(sessionId),
    )
    assert.equal(bridge.sessions.liveHandles.has(sessionId), false)
    assert.equal(bridge.watchdog.heartbeats.has(sessionId), false)
    assert.equal(bridge.records.get(41).sessionIds.size, 0)
    assert.equal(
      ctx.disposedAgents.includes(sessionId),
      false,
      'the injected failure must actually have made handle.dispose throw',
    )
    assert.ok(
      logger.entries.some(
        (entry) =>
          entry.level === 'warn' &&
          entry.message.includes('dispose') &&
          entry.message.includes(sessionId) &&
          entry.message.includes('os error 32'),
      ),
      `expected a dispose warning, got: ${JSON.stringify(logger.entries)}`,
    )
    await delay(20)
    assert.equal(server.findPackage(41).status, 'DONE')
    assert.equal(ctx.followups.length, 2, 'no new session may be created for the merged package')
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('decision_resolved CANCELLED disposes only the cancelled package session and still claims the queued package', async () => {
  const initiative = makeInitiative({ id: 1, max_concurrency: 3 })
  const packages = [51, 52, 53, 54].map((id) =>
    makeWorkPackage({ id, code: `WP-CANCEL-${id}`, initiative_id: 1 }),
  )
  const server = await startMockHub({ initiatives: [initiative], packages })
  const ctx = createFakeCordis()
  const bridge = makeBridge(ctx, server)
  try {
    bridge.start()
    await waitFor(() => ctx.followups.length === 3)
    await waitFor(() => server.sseClients.length === 1)
    const sessionByPackage = new Map()
    for (const id of [51, 52, 53]) {
      const followup = ctx.followups.find((item) => item.sessionId.startsWith(`hub-wp-${id}-`))
      assert.ok(followup, `missing session for package ${id}`)
      sessionByPackage.set(id, followup.sessionId)
    }
    const cancelledId = sessionByPackage.get(52)
    await ctx.emit('agent/status', { agent: ctx.liveAgent(cancelledId), status: 'running' })
    await waitFor(() => bridge.watchdog.heartbeats.has(cancelledId))

    server.findPackage(52).status = 'CANCELLED'
    server.emit({
      initiative_id: 1,
      work_package_id: 52,
      event_type: 'decision_resolved',
      actor: 'owner',
      payload: {
        decision_id: 7,
        code: 'DEC-CANCEL-52',
        action: 'CANCEL_WORK_PACKAGE',
        comment: '取消阻塞工作包，释放并发槽位',
        status: 'CANCELLED',
      },
    })

    await waitFor(() => ctx.disposedAgents.includes(cancelledId), {
      message: 'decision_resolved CANCELLED must dispose the cancelled session handle',
    })
    await waitFor(() => ctx.followups.length === 4)
    assert.equal(ctx.disposeAttempts.filter((id) => id === cancelledId).length, 1)
    assert.equal(bridge.sessionBindings.has(cancelledId), false)
    assert.equal(bridge.sessions.liveAgents.has(cancelledId), false)
    assert.equal(bridge.sessions.liveHandles.has(cancelledId), false)
    assert.equal(bridge.watchdog.heartbeats.has(cancelledId), false)
    assert.equal(bridge.records.get(52).sessionIds.size, 0)
    for (const id of [51, 53]) {
      const sessionId = sessionByPackage.get(id)
      assert.equal(ctx.disposedAgents.includes(sessionId), false)
      assert.equal(bridge.sessionBindings.get(sessionId), id)
      assert.equal(bridge.sessions.liveAgents.has(sessionId), true)
    }
    assert.equal(server.findPackage(54).status, 'IN_DEV')
    const nextSessionId = ctx.followups[3].sessionId
    assert.match(nextSessionId, /^hub-wp-54-/)
    assert.equal(bridge.sessionBindings.get(nextSessionId), 54)
    assert.equal(server.sseConnections.length, 1)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('work_package_cancelled releases the session handle and claims the queued package', async () => {
  const initiative = makeInitiative({ id: 1, max_concurrency: 1 })
  const first = makeWorkPackage({ id: 61, code: 'WP-EVENT-CANCELLED', initiative_id: 1 })
  const second = makeWorkPackage({ id: 62, code: 'WP-EVENT-NEXT', initiative_id: 1 })
  const server = await startMockHub({ initiatives: [initiative], packages: [first, second] })
  const ctx = createFakeCordis()
  const bridge = makeBridge(ctx, server)
  try {
    bridge.start()
    await waitFor(() => ctx.followups.length === 1)
    await waitFor(() => server.sseClients.length === 1)
    const firstId = ctx.followups[0].sessionId

    server.findPackage(61).status = 'CANCELLED'
    server.emit({
      initiative_id: 1,
      work_package_id: 61,
      event_type: 'work_package_cancelled',
      actor: 'system',
      payload: { from: 'IN_DEV', to: 'CANCELLED' },
    })

    await waitFor(() => ctx.disposedAgents.includes(firstId), {
      message: 'work_package_cancelled must dispose the session handle',
    })
    await waitFor(() => ctx.followups.length === 2)
    assert.equal(bridge.sessionBindings.has(firstId), false)
    assert.equal(bridge.sessions.liveAgents.has(firstId), false)
    assert.equal(bridge.sessions.liveHandles.has(firstId), false)
    assert.equal(bridge.watchdog.heartbeats.has(firstId), false)
    assert.equal(bridge.records.get(61).sessionIds.size, 0)
    assert.equal(server.findPackage(62).status, 'IN_DEV')
    assert.match(ctx.followups[1].sessionId, /^hub-wp-62-/)
    assert.equal(bridge.sessionBindings.get(ctx.followups[1].sessionId), 62)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})
