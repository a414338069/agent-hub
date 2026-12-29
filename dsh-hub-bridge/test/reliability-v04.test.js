import assert from 'node:assert/strict'
import test from 'node:test'

import { createBridge } from '../lib/bridge.js'
import { buildTaskText } from '../lib/messages.js'
import { registerHubTools } from '../lib/tools.js'
import {
  createFakeCordis,
  delay,
  silentLogger,
  TEST_DEFINE_TOOL,
  waitFor,
} from '../test-kit/fake-cordis.js'
import {
  makeInitiative,
  makeTimelineEvent,
  makeWorkPackage,
  startMockHub,
} from '../test-kit/mock-hub.js'

async function createClaimedFixture(config = {}) {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({ id: 1, code: 'WP-REL', initiative_id: 1 })
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [pkg],
    config,
  })
  const ctx = createFakeCordis()
  const bridge = createBridge({
    ctx,
    config: {
      baseUrl: server.url,
      reconnectBaseDelayMs: 5,
      reconnectMaxDelayMs: 20,
      heartbeatIntervalMs: 1000,
    },
    runtime: { logger: silentLogger() },
  })
  registerHubTools({ ctx, bridge, defineTool: TEST_DEFINE_TOOL })
  bridge.start()
  await waitFor(() => ctx.followups.length === 1, { message: 'expected claimed session followup' })
  await waitFor(() => server.sseConnections.length === 1)
  const sessionId = ctx.followups[0].sessionId
  const agent = ctx.liveAgent(sessionId)
  return { server, ctx, bridge, sessionId, agent }
}

test('buildTaskText puts the latest non-empty decision_resolved comment first and never truncates it into the JSON digest', () => {
  const comment = `先修复超时轮转死锁，再补齐回归测试。${'甲'.repeat(1800)}——裁决完成`
  const workPackage = makeWorkPackage({
    id: 1,
    code: 'WP-DIRECTIVE',
    title: '裁决置顶',
    initiative_id: 1,
    status: 'IN_DEV',
    worktree_path: 'C:\\tmp\\wp-directive',
    branch_name: 'hub-wp/REQ-1/WP-DIRECTIVE',
  })
  const events = [
    makeTimelineEvent({
      id: 1,
      event_type: 'review_rejected',
      payload: { comment: '旧审阅意见' },
    }),
    makeTimelineEvent({
      id: 2,
      event_type: 'decision_resolved',
      payload: {
        decision_id: 7,
        code: 'DEC-007',
        action: 'DIRECTIVE',
        comment,
        status: 'IN_DEV',
        resolved_by: 'architect',
      },
    }),
  ]
  const text = buildTaskText({ workPackage, initiative: null, handoff: null, events, mode: 'continue' })
  assert.ok(text.startsWith('【最新裁决指令（必须优先执行）】\n裁决意见：'), text.slice(0, 120))
  assert.ok(text.includes(comment), 'the full ruling comment must be present')
  assert.ok(text.includes('DEC-007'))
  assert.ok(text.includes('动作 DIRECTIVE'))
  assert.ok(text.indexOf(comment) < text.indexOf('你是 Agent Hub 的交付席'))
  assert.ok(text.indexOf('【最新裁决指令（必须优先执行）】') > -1)

  const empty = buildTaskText({
    workPackage,
    initiative: null,
    handoff: null,
    events: [
      makeTimelineEvent({
        id: 3,
        event_type: 'decision_resolved',
        payload: { comment: '   ', status: 'IN_DEV' },
      }),
    ],
  })
  assert.equal(empty.includes('【最新裁决指令（必须优先执行）】'), false)
})

test('rotation refuses to prompt for BLOCKED_ON_HUMAN, PAUSED, DONE, and CANCELLED even when the hub says should_rotate', async () => {
  const { server, ctx, bridge, sessionId, agent } = await createClaimedFixture()
  try {
    server.forceRotate.add(1)
    ctx.setTokens(sessionId, 900_000)
    let turn = 10
    for (const status of ['BLOCKED_ON_HUMAN', 'PAUSED', 'DONE', 'CANCELLED']) {
      server.findPackage(1).status = status
      await ctx.emit('session/event', agent.session, {
        type: 'turn/end',
        turn: ++turn,
        reason: { kind: 'completed' },
      })
      await delay(20)
      assert.equal(ctx.followups.length, 1, `${status} must not trigger a rotation prompt`)
      assert.equal(
        server.requests.filter(
          (item) =>
            item.method === 'POST' &&
            item.path === '/api/work-packages/1/sessions' &&
            item.body?.action === 'update_usage',
        ).length,
        0,
        `${status} must skip the rotation/update_usage path entirely`,
      )
    }
    server.findPackage(1).status = 'IN_DEV'
    await ctx.emit('session/event', agent.session, {
      type: 'turn/end',
      turn: ++turn,
      reason: { kind: 'completed' },
    })
    assert.equal(ctx.followups.length, 2, 'IN_DEV still rotates when the hub should_rotate is true')
    assert.ok(ctx.followups[1].message.content[0].text.includes('hub_save_handoff'))
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('a decision_resolved arriving while the rotating session is idle is delivered instead of silently swallowed', async () => {
  const { server, ctx, bridge, sessionId, agent } = await createClaimedFixture()
  try {
    server.forceRotate.add(1)
    await ctx.emit('session/event', agent.session, {
      type: 'turn/end',
      turn: 1,
      reason: { kind: 'completed' },
    })
    assert.equal(ctx.followups.length, 2, 'rotation prompt must be sent first')
    assert.ok(ctx.followups[1].message.content[0].text.includes('[Agent Hub 水位轮转]'))
    agent.status = 'idle'
    await ctx.emit('agent/status', { agent, status: 'idle' })

    server.findPackage(1).status = 'IN_DEV'
    const event = server.emit(
      makeTimelineEvent({
        initiative_id: 1,
        work_package_id: 1,
        event_type: 'decision_resolved',
        payload: {
          decision_id: 9,
          code: 'DEC-009',
          action: 'DIRECTIVE',
          comment: '主人已裁决：先修复轮转死锁并补回归测试。',
          status: 'IN_DEV',
        },
      }),
    )
    await waitFor(() => ctx.followups.length === 3, {
      message: 'decision_resolved must be delivered to the idle rotating session',
    })
    const delivered = ctx.followups[2]
    assert.equal(delivered.sessionId, sessionId)
    const text = delivered.message.content[0].text
    assert.ok(text.startsWith('【最新裁决指令（必须优先执行）】'))
    assert.ok(text.includes('主人已裁决：先修复轮转死锁并补回归测试。'))
    assert.equal(
      ctx.calls.filter((call) => call.service === 'agents' && call.method === 'create').length,
      1,
      'no successor session is created while the rotating session is still ACTIVE',
    )
    assert.ok(bridge.records.get(1).lastTriggerEventId >= event.id)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('failed hub_submit suppresses its duplicate SSE gate_failed echo but still delivers a later genuine gate_failed', async () => {
  const { server, ctx, bridge, agent } = await createClaimedFixture()
  try {
    server.gateFailure = 'worktree contains uncommitted changes'
    const result = await ctx.tools.get('hub_submit').execute(
      { summary: '触发一次门禁失败' },
      { agent, signal: new AbortController().signal },
    )
    assert.equal(result.outcome, 'failed')
    assert.equal(result.evidence.failed ?? result.evidence.passed, false)
    await delay(40)
    assert.equal(
      ctx.followups.length,
      1,
      'the failed tool result already carried the evidence; SSE must not queue a duplicate followup',
    )
    const echo = server.timeline.filter((event) => event.event_type === 'gate_failed').at(-1)
    assert.ok(echo, 'mock hub must have emitted gate_failed before responding')
    assert.ok(bridge.records.get(1).lastTriggerEventId >= echo.id)

    server.emit(
      makeTimelineEvent({
        initiative_id: 1,
        work_package_id: 1,
        event_type: 'gate_failed',
        payload: { summary: 'later genuine gate failure', failures: 2, to: 'IN_DEV' },
      }),
    )
    await waitFor(() => ctx.followups.length === 2, {
      message: 'a later gate_failed outside the submit echo must still wake the lead',
    })
    assert.ok(ctx.followups[1].message.content[0].text.includes('later genuine gate failure'))
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})
