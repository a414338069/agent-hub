import assert from 'node:assert/strict'
import test from 'node:test'

import { createBridge } from '../lib/bridge.js'
import { registerHubTools } from '../lib/tools.js'
import {
  createFakeCordis,
  silentLogger,
  TEST_DEFINE_TOOL,
  waitFor,
} from '../test-kit/fake-cordis.js'
import { makeInitiative, makeWorkPackage, startMockHub } from '../test-kit/mock-hub.js'

function installEvents(agent, events) {
  agent.session.seq = events.length
  agent.session.snapshotEvents = (fromSeq = 0) => events.slice(fromSeq)
}

test('exact four-bucket usage folds chunks/messages by (turn, step), reports at turn/end and hub_submit, and upserts idempotently', async () => {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({ id: 1, code: 'WP-USAGE', initiative_id: 1 })
  const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
  const ctx = createFakeCordis()
  const bridge = createBridge({
    ctx,
    config: {
      baseUrl: server.url,
      handoffTokenThreshold: 400_000,
      handoffRoundThreshold: 9,
      reconnectBaseDelayMs: 5,
      reconnectMaxDelayMs: 20,
      heartbeatIntervalMs: 1000,
    },
    runtime: { logger: silentLogger() },
  })
  registerHubTools({ ctx, bridge, defineTool: TEST_DEFINE_TOOL })
  bridge.start()
  try {
    await waitFor(() => ctx.followups.length === 1)
    await waitFor(() => server.sseConnections.length === 1)
    const sessionId = ctx.followups[0].sessionId
    const agent = ctx.liveAgent(sessionId)
    const events = [
      {
        seq: 0,
        type: 'request/header',
        data: { header: { config: { provider: 'deepseek', model: 'deepseek-chat' } } },
      },
      {
        seq: 1,
        type: 'assistant/chunk',
        data: {
          turn: 1,
          step: 2,
          chunk: {
            type: 'usage',
            usage: { inputTokens: 100, outputTokens: 20, cacheReadTokens: 300, cacheWriteTokens: 40 },
          },
        },
      },
      {
        seq: 2,
        type: 'assistant/message',
        data: {
          turn: 1,
          step: 2,
          usage: { inputTokens: 120, outputTokens: 25, cacheReadTokens: 300, cacheWriteTokens: 40 },
          message: { source: { provider: 'deepseek', model: 'deepseek-chat' } },
        },
      },
      {
        seq: 3,
        type: 'assistant/chunk',
        data: {
          turn: 2,
          step: 1,
          chunk: {
            type: 'usage',
            usage: { inputTokens: 50, outputTokens: 10, cacheReadTokens: 500, cacheWriteTokens: 20 },
          },
        },
      },
    ]
    installEvents(agent, events)

    await ctx.emit('session/event', agent.session, {
      type: 'turn/end',
      turn: 1,
      reason: { kind: 'completed' },
    })
    let rows = [...server.usageRows.values()]
    assert.equal(rows.length, 1)
    assert.equal(rows[0].model, 'deepseek-chat')
    assert.equal(rows[0].seat, 'lead')
    assert.equal(rows[0].initiative_id, 1)
    assert.equal(rows[0].work_package_id, 1)
    assert.equal(rows[0].session_id, sessionId)
    assert.equal(rows[0].harness, 'dsh_desktop')
    assert.equal(rows[0].source, 'exact_events')
    assert.equal(rows[0].input_tokens, 170)
    assert.equal(rows[0].output_tokens, 35)
    assert.equal(rows[0].cache_read_tokens, 800)
    assert.equal(rows[0].cache_write_tokens, 60)
    assert.equal(rows[0].context_peak_tokens, 570)
    assert.equal(rows[0].turns_count, 2)
    assert.equal(
      server.requests.filter((item) => item.path === '/api/usage/report').length,
      1,
    )

    // The next slice replaces (turn=2, step=1) and adds a second model.
    events.push(
      {
        seq: 4,
        type: 'assistant/message',
        data: {
          turn: 2,
          step: 1,
          usage: { inputTokens: 60, outputTokens: 12, cacheReadTokens: 500, cacheWriteTokens: 25 },
          message: { source: { provider: 'deepseek', model: 'deepseek-chat' } },
        },
      },
      {
        seq: 5,
        type: 'assistant/chunk',
        data: {
          turn: 3,
          step: 1,
          chunk: {
            type: 'usage',
            usage: { inputTokens: 10, outputTokens: 5, cacheReadTokens: 0, cacheWriteTokens: 0 },
          },
        },
      },
      {
        seq: 6,
        type: 'assistant/message',
        data: {
          turn: 3,
          step: 2,
          usage: { inputTokens: 7, outputTokens: 3, cacheReadTokens: 0, cacheWriteTokens: 0 },
          message: { source: { provider: 'magpie', model: 'deepseek-reasoner' } },
        },
      },
    )
    installEvents(agent, events)

    const submitted = await ctx.tools.get('hub_submit').execute(
      { summary: '携带精确 4 桶 usage 交工' },
      { agent, signal: new AbortController().signal },
    )
    assert.equal(submitted.status, 'IN_REVIEW')
    rows = [...server.usageRows.values()]
    assert.equal(rows.length, 2)
    const deepseek = rows.find((row) => row.model === 'deepseek-chat')
    assert.deepEqual(
      {
        input: deepseek.input_tokens,
        output: deepseek.output_tokens,
        cacheRead: deepseek.cache_read_tokens,
        cacheWrite: deepseek.cache_write_tokens,
        peak: deepseek.context_peak_tokens,
        turns: deepseek.turns_count,
      },
      { input: 190, output: 42, cacheRead: 800, cacheWrite: 65, peak: 585, turns: 3 },
    )
    const reasoner = rows.find((row) => row.model === 'deepseek-reasoner')
    assert.deepEqual(
      {
        input: reasoner.input_tokens,
        output: reasoner.output_tokens,
        cacheRead: reasoner.cache_read_tokens,
        cacheWrite: reasoner.cache_write_tokens,
        peak: reasoner.context_peak_tokens,
        turns: reasoner.turns_count,
      },
      { input: 7, output: 3, cacheRead: 0, cacheWrite: 0, peak: 7, turns: 1 },
    )
    const postsAfterSubmit = server.requests.filter(
      (item) => item.method === 'POST' && item.path === '/api/usage/report',
    ).length
    assert.equal(postsAfterSubmit, 3, 'turn/end (1 row) + hub_submit (2 model rows)')

    // Re-reporting the same folded state replaces the server rows instead of
    // adding to them, and a changed slice would replace the prior value.
    await ctx.emit('session/event', agent.session, {
      type: 'turn/end',
      turn: 2,
      reason: { kind: 'completed' },
    })
    const afterAgain = [...server.usageRows.values()]
    assert.equal(afterAgain.length, 2)
    assert.equal(afterAgain.find((row) => row.model === 'deepseek-chat').input_tokens, 190)
    assert.equal(afterAgain.find((row) => row.model === 'deepseek-chat').output_tokens, 42)
    assert.equal(
      server.requests.filter((item) => item.path === '/api/usage/report').length,
      postsAfterSubmit + 2,
    )
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('step/end reports mid-turn usage respecting throttle window while turn/end reports immediately', async () => {
  const initiative = makeInitiative({ id: 2 })
  const pkg = makeWorkPackage({ id: 2, code: 'WP-STEP-USAGE', initiative_id: 2 })
  const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
  const ctx = createFakeCordis()
  const bridge = createBridge({
    ctx,
    config: {
      baseUrl: server.url,
      usageStepThrottleMs: 10_000,
      handoffTokenThreshold: 400_000,
      handoffRoundThreshold: 9,
      reconnectBaseDelayMs: 5,
      reconnectMaxDelayMs: 20,
      heartbeatIntervalMs: 1000,
    },
    runtime: { logger: silentLogger() },
  })
  registerHubTools({ ctx, bridge, defineTool: TEST_DEFINE_TOOL })
  bridge.start()
  try {
    await waitFor(() => ctx.followups.length === 1)
    await waitFor(() => server.sseConnections.length === 1)
    const sessionId = ctx.followups[0].sessionId
    const agent = ctx.liveAgent(sessionId)
    const events = [
      {
        seq: 0,
        type: 'request/header',
        data: { header: { config: { provider: 'deepseek', model: 'deepseek-chat' } } },
      },
      {
        seq: 1,
        type: 'assistant/message',
        data: {
          turn: 1,
          step: 1,
          usage: { inputTokens: 100, outputTokens: 20, cacheReadTokens: 300, cacheWriteTokens: 0 },
          message: { source: { provider: 'deepseek', model: 'deepseek-chat' } },
        },
      },
    ]
    installEvents(agent, events)

    // First step/end reports immediately.
    await ctx.emit('session/event', agent.session, { type: 'step/end', turn: 1, step: 1 })
    assert.equal(server.requests.filter((item) => item.path === '/api/usage/report').length, 1)
    assert.equal([...server.usageRows.values()][0].input_tokens, 100)

    // Second step/end within throttle window is skipped.
    events.push({
      seq: 2,
      type: 'assistant/message',
      data: {
        turn: 1,
        step: 2,
        usage: { inputTokens: 50, outputTokens: 10, cacheReadTokens: 200, cacheWriteTokens: 0 },
        message: { source: { provider: 'deepseek', model: 'deepseek-chat' } },
      },
    })
    installEvents(agent, events)
    await ctx.emit('session/event', agent.session, { type: 'step/end', turn: 1, step: 2 })
    assert.equal(server.requests.filter((item) => item.path === '/api/usage/report').length, 1)

    // turn/end bypasses throttle and reports latest folded totals immediately.
    await ctx.emit('session/event', agent.session, {
      type: 'turn/end',
      turn: 1,
      reason: { kind: 'completed' },
    })
    assert.equal(server.requests.filter((item) => item.path === '/api/usage/report').length, 2)
    assert.equal([...server.usageRows.values()][0].input_tokens, 150)
    assert.equal([...server.usageRows.values()][0].cache_read_tokens, 500)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})
