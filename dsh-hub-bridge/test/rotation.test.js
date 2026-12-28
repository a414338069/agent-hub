import assert from 'node:assert/strict'
import test from 'node:test'

import { createBridge } from '../lib/bridge.js'
import { registerHubTools } from '../lib/tools.js'
import {
  createFakeCordis,
  delay,
  silentLogger,
  TEST_DEFINE_TOOL,
  waitFor,
} from '../test-kit/fake-cordis.js'
import { makeInitiative, makeWorkPackage, startMockHub } from '../test-kit/mock-hub.js'

async function createClaimedFixture() {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({ id: 1, code: 'WP-ROTATE', initiative_id: 1 })
  const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
  const ctx = createFakeCordis()
  const bridge = createBridge({
    ctx,
    config: {
      baseUrl: server.url,
      handoffTokenThreshold: 400_000,
      handoffRoundThreshold: 3,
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

test('400,000 tokens triggers exactly one hub_save_handoff prompt; saving the handoff makes the next round use a new session', async () => {
  const fixture = await createClaimedFixture()
  const { server, ctx, bridge, sessionId, agent } = fixture
  try {
    // Deliberately disable the server-side flag so the local 400K fallback is
    // what proves the boundary in this test.
    server.shouldRotate = () => false
    ctx.setTokens(sessionId, 399_999)
    const submit = ctx.tools.get('hub_submit')
    const first = await submit.execute(
      { summary: '第一轮交工' },
      { agent, signal: new AbortController().signal },
    )
    assert.equal(first.outcome, 'passed')
    assert.equal(ctx.followups.length, 1, '399,999 tokens is below the threshold')
    assert.equal(server.sessionList(1)[0].token_used, 399_999)
    assert.equal(server.sessionList(1)[0].rounds_in_session, 1)

    ctx.setTokens(sessionId, 400_000)
    await ctx.emit('session/event', agent.session, {
      type: 'turn/end',
      turn: 2,
      reason: { kind: 'completed' },
    })
    assert.equal(ctx.followups.length, 2, '400,000 tokens must trigger one rotation prompt')
    const prompt = ctx.followups[1].message.content[0].text
    assert.equal(ctx.followups[1].sessionId, sessionId)
    assert.ok(prompt.includes('hub_save_handoff'))
    assert.ok(prompt.includes('ROTATED'))
    assert.ok(prompt.includes('最后一条指令'))
    assert.ok(prompt.includes('totalTokens=400000'))
    assert.equal(server.sessionList(1)[0].token_used, 400_000)

    // A second completed boundary for the same session is recorded but never
    // emits a second rotation prompt.
    ctx.setTokens(sessionId, 450_001)
    await ctx.emit('session/event', agent.session, {
      type: 'turn/end',
      turn: 3,
      reason: { kind: 'completed' },
    })
    assert.equal(ctx.followups.length, 2, 'rotation prompt must be one-shot per session')
    assert.equal(server.sessionList(1)[0].token_used, 450_001)

    const handoffResult = await ctx.tools.get('hub_save_handoff').execute(
      {
        progress_summary: '第一轮实现已完成',
        changed_files: ['src/feature.js'],
        key_decisions: '保持零外部运行时依赖',
        remaining_risks: '等待审阅反馈',
        next_actions: '按最新审阅意见修复并再次交工',
      },
      { agent, signal: new AbortController().signal },
    )
    assert.equal(handoffResult.version, 1)
    assert.equal(handoffResult.source_session_id, sessionId)
    await waitFor(
      () => server.sessionList(1).find((item) => item.session_id === sessionId)?.status === 'ROTATED',
    )
    await delay(30)
    assert.equal(ctx.followups.length, 2)
    assert.equal(ctx.calls.filter((call) => call.service === 'agents' && call.method === 'create').length, 1)

    // The package returns to IN_DEV after review rejection. Its old session is
    // ROTATED, so the bridge creates the successor with the saved handoff.
    server.findPackage(1).status = 'IN_DEV'
    server.emit({
      initiative_id: 1,
      work_package_id: 1,
      event_type: 'review_rejected',
      actor: 'architect',
      payload: { comment: '下一轮审阅意见：请补充边界测试' },
    })
    await waitFor(() => ctx.followups.length === 3, {
      message: 'next IN_DEV round must create a successor session',
    })
    const successorId = ctx.followups[2].sessionId
    assert.notEqual(successorId, sessionId)
    assert.match(successorId, /^hub-wp-1-/)
    const successorText = ctx.followups[2].message.content[0].text
    for (const expected of [
      '最新接力单 v1',
      '第一轮实现已完成',
      'src/feature.js',
      '保持零外部运行时依赖',
      '等待审阅反馈',
      '按最新审阅意见修复并再次交工',
      '下一轮审阅意见：请补充边界测试',
    ]) {
      assert.ok(successorText.includes(expected), `successor prompt missing ${expected}: ${successorText}`)
    }
    const records = server.sessionList(1)
    assert.equal(records.length, 2)
    assert.equal(records[0].status, 'ROTATED')
    assert.equal(records[1].status, 'ACTIVE')
    assert.equal(records[1].session_id, successorId)
    assert.equal(records[1].seq, 2)
    assert.equal(ctx.calls.filter((call) => call.service === 'agents' && call.method === 'create').length, 2)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('the third in-session round triggers rotation while two rounds do not, and repeated completion never double-prompts', async () => {
  const { server, ctx, bridge, sessionId, agent } = await createClaimedFixture()
  try {
    server.sessionList(1)[0].rounds_in_session = 1
    const submit = ctx.tools.get('hub_submit')
    await submit.execute(
      { summary: '推进到第二轮' },
      { agent, signal: new AbortController().signal },
    )
    assert.equal(server.sessionList(1)[0].rounds_in_session, 2)
    assert.equal(ctx.followups.length, 1, 'two completed rounds must not rotate')

    server.findPackage(1).status = 'IN_DEV'
    await submit.execute(
      { summary: '推进到第三轮' },
      { agent, signal: new AbortController().signal },
    )
    assert.equal(server.sessionList(1)[0].rounds_in_session, 3)
    assert.equal(ctx.followups.length, 2, 'third round must prompt handoff')
    assert.equal(ctx.followups[1].sessionId, sessionId)
    assert.ok(ctx.followups[1].message.content[0].text.includes('rounds_in_session=3'))
    assert.equal(server.sessionList(1)[0].token_used, 0)

    await ctx.emit('session/event', agent.session, {
      type: 'turn/end',
      turn: 99,
      reason: { kind: 'completed' },
    })
    assert.equal(ctx.followups.length, 2)
    assert.equal(ctx.calls.filter((call) => call.method === 'create').length, 1)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('server should_rotate can prompt below local thresholds while agent/status idle alone never does', async () => {
  const { server, ctx, bridge, sessionId, agent } = await createClaimedFixture()
  try {
    ctx.setTokens(sessionId, 1000)
    server.forceRotate.add(1)
    await ctx.emit('agent/status', { agent, status: 'idle' })
    await delay(30)
    assert.equal(ctx.followups.length, 1, 'idle is not a completion boundary')
    assert.equal(server.sessionList(1)[0].token_used, 0)
    assert.equal(
      server.requests.filter(
        (item) =>
          item.method === 'POST' &&
          item.path === '/api/work-packages/1/sessions' &&
          item.body?.action === 'update_usage',
      ).length,
      0,
    )

    await ctx.emit('session/event', agent.session, {
      type: 'turn/end',
      turn: 1,
      reason: { kind: 'completed' },
    })
    assert.equal(server.sessionList(1)[0].token_used, 1000)
    assert.equal(ctx.followups.length, 2)
    assert.ok(ctx.followups[1].message.content[0].text.includes('totalTokens=1000'))
    assert.equal(ctx.followups[1].sessionId, sessionId)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})
