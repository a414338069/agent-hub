import assert from 'node:assert/strict'
import test from 'node:test'

import { createBridge } from '../lib/bridge.js'
import { normalizeConfig, normalizeModel } from '../lib/config.js'
import { registerHubTools } from '../lib/tools.js'
import {
  createFakeCordis,
  silentLogger,
  TEST_DEFINE_TOOL,
  waitFor,
} from '../test-kit/fake-cordis.js'
import { makeInitiative, makeWorkPackage, startMockHub } from '../test-kit/mock-hub.js'

async function createClaimedFixture(config = {}) {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({ id: 1, code: 'WP-HOT', initiative_id: 1 })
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
      ...config,
    },
    runtime: { logger: silentLogger() },
  })
  registerHubTools({ ctx, bridge, defineTool: TEST_DEFINE_TOOL })
  bridge.start()
  await waitFor(() => ctx.followups.length === 1)
  await waitFor(() => bridge.getStatus().connection.state === 'connected')
  const sessionId = ctx.followups[0].sessionId
  const agent = ctx.liveAgent(sessionId)
  return { server, ctx, bridge, sessionId, agent }
}

test('normalizeConfig normalizes and validates the optional model override', () => {
  assert.equal(normalizeConfig().model, null)
  assert.equal(normalizeModel(undefined), null)
  assert.equal(normalizeModel(null), null)
  assert.equal(normalizeModel({ provider: '  ', model: '' }), null)

  const model = normalizeModel({
    provider: ' magpie ',
    model: ' group/deepseek-flash ',
    reasoningEffort: ' high ',
  })
  assert.deepEqual(model, {
    provider: 'magpie',
    model: 'group/deepseek-flash',
    reasoningEffort: 'high',
  })
  assert.ok(Object.isFrozen(model))
  assert.deepEqual(normalizeModel({ provider: 'm', model: 'x', reasoningEffort: '  ' }), {
    provider: 'm',
    model: 'x',
  })
  assert.throws(() => normalizeModel({ provider: 'magpie', model: '' }), {
    name: 'TypeError',
    message: 'model.provider and model.model must both be set',
  })
  assert.throws(() => normalizeModel({ provider: '', model: 'group/flash' }), {
    name: 'TypeError',
    message: 'model.provider and model.model must both be set',
  })
  for (const invalid of ['magpie/group/flash', 42, [], { provider: 1, model: 'x' }]) {
    assert.throws(() => normalizeModel(invalid), {
      name: 'TypeError',
      message: 'model must be null or an object { provider, model, reasoningEffort? }',
    })
  }
  assert.throws(() => normalizeModel({ provider: 'a', model: 'b', reasoningEffort: 7 }), TypeError)

  const config = normalizeConfig({ model })
  assert.deepEqual(config.model, model)
  assert.ok(Object.isFrozen(config))

  assert.equal(normalizeConfig().reasoningEffort, null)
  assert.equal(normalizeConfig({ reasoningEffort: null }).reasoningEffort, null)
  assert.equal(normalizeConfig({ reasoningEffort: '  ' }).reasoningEffort, null)
  for (const effort of ['low', 'medium', 'high', 'max']) {
    assert.equal(normalizeConfig({ reasoningEffort: ` ${effort} ` }).reasoningEffort, effort)
  }
  for (const invalid of ['turbo', 'LOW', 7, [], {}]) {
    assert.throws(() => normalizeConfig({ reasoningEffort: invalid }), {
      name: 'TypeError',
      message: 'reasoningEffort must be null or one of low, medium, high, max',
    })
  }
})

test('local updateConfig alone never rotates; the hub /api/config threshold is the single source and getStatus reports the connection', async () => {
  const { server, ctx, bridge, sessionId, agent } = await createClaimedFixture()
  try {
    ctx.setTokens(sessionId, 100)
    await ctx.emit('session/event', agent.session, {
      type: 'turn/end',
      turn: 1,
      reason: { kind: 'completed' },
    })
    assert.equal(ctx.followups.length, 1, '100 tokens is below the default threshold')

    const updated = bridge.updateConfig({ handoffTokenThreshold: 10 })
    assert.equal(updated.baseUrl, server.url)
    assert.equal(bridge.config.handoffTokenThreshold, 10)
    assert.equal(bridge.rotation.config, bridge.config)
    assert.equal(bridge.sessions.config, bridge.config)
    assert.equal(bridge.watchdog.config, bridge.config)

    await ctx.emit('session/event', agent.session, {
      type: 'turn/end',
      turn: 2,
      reason: { kind: 'completed' },
    })
    assert.equal(
      ctx.followups.length,
      1,
      'a local-only threshold drift must not trigger rotation; the hub should_rotate is authoritative',
    )

    const patched = await bridge.client.request('PATCH', '/api/config', {
      body: { handoff_token_threshold: 100 },
    })
    assert.equal(patched.handoff_token_threshold, 100)
    await ctx.emit('session/event', agent.session, {
      type: 'turn/end',
      turn: 3,
      reason: { kind: 'completed' },
    })
    assert.equal(ctx.followups.length, 2, 'the hub threshold must drive the next rotation sample')
    const prompt = ctx.followups[1].message.content[0].text
    assert.ok(prompt.includes('hub_save_handoff'))
    assert.ok(prompt.includes('totalTokens=100'))

    const status = bridge.getStatus()
    assert.equal(status.started, true)
    assert.equal(status.stopped, false)
    assert.equal(status.baseUrl, server.url)
    assert.equal(status.connection.state, 'connected')
    assert.equal(status.connection.lastError, null)
    assert.equal(typeof status.connection.lastConnectedAt, 'number')
    assert.equal(status.connection.lastDisconnectedAt, null)
    assert.equal(status.connection.disconnects, 0)
    assert.deepEqual(JSON.parse(JSON.stringify(status)), status)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('updateConfig baseUrl makes the bridge reconnect to the second hub and abort the old SSE connection', async () => {
  const first = await startMockHub()
  const second = await startMockHub()
  const ctx = createFakeCordis()
  const bridge = createBridge({
    ctx,
    config: { baseUrl: first.url, reconnectBaseDelayMs: 5, reconnectMaxDelayMs: 20 },
    runtime: { logger: silentLogger() },
  })
  try {
    bridge.start()
    await waitFor(() => first.sseClients.length === 1)
    await waitFor(() => bridge.getStatus().connection.state === 'connected')
    assert.ok(first.requests.some((request) => request.path === '/api/status'))

    const status = bridge.updateConfig({ baseUrl: `${second.url}/` })
    assert.equal(status.baseUrl, second.url)
    assert.equal(bridge.config.baseUrl, second.url)
    assert.equal(bridge.client.baseUrl, second.url)

    await waitFor(() => second.sseClients.length === 1, {
      message: 'expected a new SSE connection to the second hub',
    })
    await waitFor(() => second.requests.some((request) => request.path === '/api/status'), {
      message: 'expected reconcile against the second hub',
    })
    await waitFor(() => bridge.getStatus().connection.state === 'connected')
    assert.equal(
      second.sseConnections.some(
        (connection) => new URL(connection.url, 'http://placeholder').pathname === '/api/events',
      ),
      true,
    )
    await waitFor(() => first.sseClients.length === 0, {
      message: 'old SSE connection must be aborted',
    })
  } finally {
    await bridge.stop()
    await first.close()
    await second.close()
    await ctx.dispose()
  }
})

test('updateConfig rejects invalid patches without changing state and is frozen after stop', async () => {
  const ctx = createFakeCordis()
  const bridge = createBridge({
    ctx,
    config: { baseUrl: 'http://127.0.0.1:7788' },
    runtime: { logger: silentLogger() },
  })
  try {
    const before = bridge.config
    assert.throws(() => bridge.updateConfig({ baseUrl: 'not a url' }), {
      name: 'TypeError',
      message: /baseUrl is not a valid URL/,
    })
    assert.throws(
      () => bridge.updateConfig({ baseUrl: 'ftp://example.com' }),
      /baseUrl must use http or https/,
    )
    assert.throws(
      () => bridge.updateConfig({ handoffTokenThreshold: 0 }),
      /handoffTokenThreshold must be a positive integer/,
    )
    assert.throws(
      () => bridge.updateConfig({ handoffRoundThreshold: 2.5 }),
      /handoffRoundThreshold must be a positive integer/,
    )
    assert.throws(
      () => bridge.updateConfig({ model: 'magpie/group/flash' }),
      /model must be null or an object/,
    )
    assert.throws(
      () => bridge.updateConfig({ model: { provider: 'p', model: 'm', reasoningEffort: 7 } }),
      /reasoningEffort/,
    )
    assert.throws(
      () => bridge.updateConfig({ reasoningEffort: 'turbo' }),
      /reasoningEffort must be null or one of low, medium, high, max/,
    )
    for (const invalid of ['bad', [], null]) {
      assert.throws(() => bridge.updateConfig(invalid), {
        name: 'TypeError',
        message: 'config patch must be an object',
      })
    }
    assert.equal(bridge.config, before)
    assert.equal(bridge.rotation.config, before)
    assert.equal(bridge.sessions.config, before)
    assert.equal(bridge.watchdog.config, before)
    assert.equal(bridge.client.baseUrl, before.baseUrl)

    const noop = bridge.updateConfig({ handoffTokenThreshold: undefined })
    assert.equal(noop.baseUrl, before.baseUrl)
    assert.equal(bridge.config.handoffTokenThreshold, before.handoffTokenThreshold)

    const valid = bridge.updateConfig({
      model: { provider: ' magpie ', model: ' group/deepseek-flash ', reasoningEffort: 'high' },
      reasoningEffort: 'max',
      handoffTokenThreshold: 12,
      handoffRoundThreshold: 2,
    })
    assert.equal(valid.baseUrl, before.baseUrl)
    assert.deepEqual(bridge.config.model, {
      provider: 'magpie',
      model: 'group/deepseek-flash',
      reasoningEffort: 'high',
    })
    assert.equal(bridge.config.reasoningEffort, 'max')
    assert.equal(bridge.config.handoffTokenThreshold, 12)
    assert.equal(bridge.config.handoffRoundThreshold, 2)
    assert.equal(bridge.sessions.config, bridge.config)
    assert.equal(bridge.rotation.config, bridge.config)
    assert.equal(bridge.watchdog.config, bridge.config)
    assert.ok(Object.isFrozen(bridge.config))
    assert.ok(Object.isFrozen(bridge.config.model))

    await bridge.sessions.createSession({
      id: 9,
      code: 'WP-HOT-MODEL',
      title: '热更新模型',
      worktree_path: 'D:\\tmp\\wp-hot-model',
    })
    const create = ctx.calls.findLast(
      (call) => call.service === 'agents' && call.method === 'create',
    )
    assert.deepEqual(create.options.agentOptions, {
      provider: 'magpie',
      model: 'group/deepseek-flash',
      reasoningEffort: 'high',
    })

    await bridge.stop()
    assert.throws(() => bridge.updateConfig({ handoffTokenThreshold: 5 }), {
      name: 'Error',
      message: 'agent-hub bridge is stopped; configuration is frozen',
    })
  } finally {
    await bridge.stop()
    await ctx.dispose()
  }
})
