import assert from 'node:assert/strict'
import test from 'node:test'

import { createBridge } from '../lib/bridge.js'
import { createFakeCordis, delay, silentLogger, waitFor } from '../test-kit/fake-cordis.js'
import {
  makeHandoff,
  makeInitiative,
  makeTimelineEvent,
  makeWorkPackage,
  startMockHub,
  tempBranchFor,
  worktreePathFor,
} from '../test-kit/mock-hub.js'

function makeBridge(ctx, server) {
  return createBridge({
    ctx,
    config: {
      baseUrl: server.url,
      reconnectBaseDelayMs: 5,
      reconnectMaxDelayMs: 20,
      heartbeatIntervalMs: 1000,
    },
    runtime: { logger: silentLogger() },
  })
}

test('rework triggers push followups to the live ACTIVE lead session for review, gate, conflict, and decision recovery', async () => {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({ id: 1, code: 'WP-REWORK', initiative_id: 1 })
  const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
  const ctx = createFakeCordis()
  const bridge = makeBridge(ctx, server)
  try {
    bridge.start()
    await waitFor(() => ctx.followups.length === 1)
    await waitFor(() => server.sseConnections.length === 1)
    const sessionId = ctx.followups[0].sessionId
    const triggers = [
      {
        event_type: 'review_rejected',
        payload: { comment: '审阅打回：补充边界单测' },
        expected: '审阅打回：补充边界单测',
      },
      {
        event_type: 'gate_failed',
        payload: { summary: 'worktree contains uncommitted changes' },
        expected: 'worktree contains uncommitted changes',
      },
      {
        event_type: 'merge_conflict',
        payload: { detail: 'conflict in shared.txt for self-resolution' },
        expected: 'conflict in shared.txt for self-resolution',
      },
      {
        event_type: 'decision_resolved',
        payload: {
          action: 'RESET_RETRIES_AND_CONTINUE',
          comment: '主人要求按意见继续',
          status: 'IN_DEV',
        },
        expected: '主人要求按意见继续',
      },
    ]
    let expectedFollowups = 1
    for (const trigger of triggers) {
      server.emit(
        makeTimelineEvent({
          work_package_id: pkg.id,
          initiative_id: initiative.id,
          event_type: trigger.event_type,
          payload: trigger.payload,
        }),
      )
      expectedFollowups += 1
      await waitFor(() => ctx.followups.length === expectedFollowups, {
        message: `expected followup for ${trigger.event_type}`,
      })
      const last = ctx.followups.at(-1)
      assert.equal(last.sessionId, sessionId)
      const text = last.message.content[0].text
      assert.ok(text.includes(trigger.expected), `prompt missing ${trigger.expected}: ${text}`)
      assert.equal(last.message.role, 'user')
    }
    assert.equal(ctx.calls.filter((call) => call.service === 'agents' && call.method === 'create').length, 1)
    assert.equal(ctx.resumeCalls.length, 0)
    assert.equal(server.sessionList(1).length, 1)
    assert.equal(server.sessionList(1)[0].status, 'ACTIVE')
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('rework on an offline ACTIVE session resumes it first and then sends followup', async () => {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({ id: 2, code: 'WP-OFFLINE', initiative_id: 1 })
  const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
  const ctx = createFakeCordis()
  const bridge = makeBridge(ctx, server)
  try {
    bridge.start()
    await waitFor(() => ctx.followups.length === 1)
    await waitFor(() => server.sseConnections.length === 1)
    const sessionId = ctx.followups[0].sessionId
    ctx.agents.takeOffline(sessionId)
    assert.equal(ctx.agents.get(sessionId), undefined)

    server.emit(
      makeTimelineEvent({
        initiative_id: initiative.id,
        work_package_id: pkg.id,
        event_type: 'review_rejected',
        payload: { comment: '离线会话恢复后继续修复' },
      }),
    )
    await waitFor(() => ctx.followups.length === 2)
    assert.deepEqual(ctx.resumeCalls, [sessionId])
    assert.equal(ctx.followups[1].sessionId, sessionId)
    assert.ok(ctx.followups[1].message.content[0].text.includes('离线会话恢复后继续修复'))
    assert.equal(server.sessionList(2).length, 1)
    assert.equal(server.sessionList(2)[0].status, 'ACTIVE')
    assert.equal(ctx.calls.filter((call) => call.service === 'agents' && call.method === 'create').length, 1)
    const resumeIndex = ctx.calls.findIndex((call) => call.method === 'resume')
    const followupIndex = ctx.calls.findLastIndex((call) => call.method === 'followup')
    assert.ok(resumeIndex < followupIndex)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('an IN_DEV package with a ROTATED predecessor and no active session gets a new session seeded with the latest handoff and feedback', async () => {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({
    id: 3,
    code: 'WP-HANDOFF',
    initiative_id: 1,
    status: 'IN_DEV',
    worktree_path: worktreePathFor(initiative, { id: 3, code: 'WP-HANDOFF' }),
    branch_name: tempBranchFor(initiative, { id: 3, code: 'WP-HANDOFF' }),
  })
  const handoff = makeHandoff({
    id: 9,
    work_package_id: 3,
    source_session_id: 'rotated-predecessor',
    version: 2,
    progress_summary: '已实现核心路径，剩余边界处理',
    changed_files: ['src/core.js', 'test/core.test.js'],
    key_decisions: '保持零外部运行时依赖',
    remaining_risks: '异常分支尚无覆盖',
    next_actions: '补齐异常分支测试后调用 hub_submit',
  })
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [pkg],
    sessions: [
      {
        work_package_id: 3,
        seq: 1,
        harness: 'dsh',
        session_id: 'rotated-predecessor',
        seat: 'lead',
        status: 'ROTATED',
        token_used: 420_000,
        rounds_in_session: 3,
        started_at: 1,
        ended_at: 2,
      },
    ],
    handoffs: [handoff],
    events: [
      makeTimelineEvent({
        id: 10,
        initiative_id: 1,
        work_package_id: 3,
        event_type: 'review_rejected',
        payload: { comment: '上轮审阅：补齐异常分支' },
      }),
      makeTimelineEvent({
        id: 11,
        initiative_id: 1,
        work_package_id: 3,
        event_type: 'merge_conflict',
        payload: { detail: '冲突涉及 src/core.js' },
      }),
    ],
  })
  const ctx = createFakeCordis()
  const bridge = makeBridge(ctx, server)
  try {
    bridge.start()
    await waitFor(() => ctx.followups.length === 1, { message: 'expected successor followup' })
    const created = ctx.calls.find((call) => call.service === 'agents' && call.method === 'create')
    assert.ok(created, 'expected a brand-new successor session')
    const sessionId = created.options.sessionId
    assert.notEqual(sessionId, 'rotated-predecessor')
    assert.match(sessionId, /^hub-wp-3-/)
    assert.equal(created.options.meta.cwd, pkg.worktree_path)
    assert.equal(created.options.meta.agentPreset, 'standard')
    assert.equal(ctx.resumeCalls.length, 0)

    const text = ctx.followups[0].message.content[0].text
    for (const expected of [
      '最新接力单 v2',
      '已实现核心路径，剩余边界处理',
      'src/core.js',
      '保持零外部运行时依赖',
      '异常分支尚无覆盖',
      '补齐异常分支测试后调用 hub_submit',
      '上轮审阅：补齐异常分支',
      '冲突涉及 src/core.js',
      '[WP-HANDOFF]',
    ]) {
      assert.ok(text.includes(expected), `handoff prompt missing ${expected}: ${text}`)
    }
    const records = server.sessionList(3)
    assert.equal(records.length, 2)
    assert.equal(records[0].status, 'ROTATED')
    assert.equal(records[1].status, 'ACTIVE')
    assert.equal(records[1].session_id, sessionId)
    assert.equal(records[1].harness, 'dsh')
    assert.equal(records[1].seat, 'lead')
    assert.equal(records[1].seq, 2)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('startup baselines historical triggers for an existing ACTIVE session, then delivers a new trigger and a trigger missed during a same-process disconnect exactly once', async () => {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({
    id: 4,
    code: 'WP-BASELINE',
    initiative_id: 1,
    status: 'IN_DEV',
    worktree_path: worktreePathFor(initiative, { id: 4, code: 'WP-BASELINE' }),
    branch_name: tempBranchFor(initiative, { id: 4, code: 'WP-BASELINE' }),
  })
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [pkg],
    sessions: [
      {
        work_package_id: 4,
        seq: 1,
        harness: 'dsh',
        session_id: 'existing-active',
        seat: 'lead',
        status: 'ACTIVE',
        token_used: 0,
        rounds_in_session: 0,
        started_at: 1,
        ended_at: null,
      },
    ],
    events: [
      makeTimelineEvent({
        id: 10,
        initiative_id: 1,
        work_package_id: 4,
        event_type: 'review_rejected',
        payload: { comment: '历史反馈不应被重放' },
      }),
    ],
  })
  const ctx = createFakeCordis()
  ctx.agents.markLive('existing-active')
  const bridge = createBridge({
    ctx,
    config: {
      baseUrl: server.url,
      reconnectBaseDelayMs: 60,
      reconnectMaxDelayMs: 120,
      heartbeatIntervalMs: 1000,
    },
    runtime: { logger: silentLogger() },
  })
  try {
    bridge.start()
    await waitFor(() => server.sseConnections.length === 1)
    await delay(60)
    assert.equal(ctx.followups.length, 0, 'historical trigger must not be replayed into an existing ACTIVE session')
    assert.equal(ctx.calls.filter((call) => call.method === 'create').length, 0)
    assert.equal(ctx.resumeCalls.length, 0)

    server.emit(
      makeTimelineEvent({
        initiative_id: 1,
        work_package_id: 4,
        event_type: 'review_rejected',
        payload: { comment: '启动后的新反馈' },
      }),
    )
    await waitFor(() => ctx.followups.length === 1)
    assert.equal(ctx.followups[0].sessionId, 'existing-active')
    assert.ok(ctx.followups[0].message.content[0].text.includes('启动后的新反馈'))

    // Drop the live stream, emit a trigger while offline, and let the
    // reconnector replay/reconcile it. It must be delivered once and only once.
    server.sseClients[0].res.end()
    await waitFor(() => server.sseClients.length === 0)
    server.emit(
      makeTimelineEvent({
        initiative_id: 1,
        work_package_id: 4,
        event_type: 'gate_failed',
        payload: { summary: '断线期间的门禁失败' },
      }),
    )
    await waitFor(() => server.sseConnections.length >= 2, {
      timeoutMs: 2500,
      message: 'expected reconnect after dropped stream',
    })
    await waitFor(() => ctx.followups.length === 2, {
      message: 'expected missed trigger to be delivered after reconnect',
    })
    await delay(50)
    assert.equal(ctx.followups.length, 2, 'reconnect replay + reconcile must not double-deliver the missed trigger')
    assert.equal(ctx.followups[1].sessionId, 'existing-active')
    assert.ok(ctx.followups[1].message.content[0].text.includes('断线期间的门禁失败'))
    assert.equal(ctx.calls.filter((call) => call.method === 'create').length, 0)
    assert.equal(ctx.resumeCalls.length, 0)
    assert.equal(server.sessionList(4).length, 1)
    assert.equal(server.sessionList(4)[0].session_id, 'existing-active')
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})
