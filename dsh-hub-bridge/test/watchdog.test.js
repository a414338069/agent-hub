import assert from 'node:assert/strict'
import test from 'node:test'

import { createBridge } from '../lib/bridge.js'
import { createFakeCordis, delay, silentLogger, waitFor } from '../test-kit/fake-cordis.js'
import { makeInitiative, makeWorkPackage, startMockHub } from '../test-kit/mock-hub.js'

async function createClaimedWatchdogFixture(heartbeatIntervalMs = 1000) {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({ id: 1, code: 'WP-WATCH', initiative_id: 1 })
  const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
  const ctx = createFakeCordis()
  const bridge = createBridge({
    ctx,
    config: {
      baseUrl: server.url,
      reconnectBaseDelayMs: 5,
      reconnectMaxDelayMs: 20,
      heartbeatIntervalMs,
    },
    runtime: { logger: silentLogger() },
  })
  bridge.start()
  await waitFor(() => ctx.followups.length === 1)
  await waitFor(() => server.sseConnections.length === 1)
  const sessionId = ctx.followups[0].sessionId
  return { server, ctx, bridge, sessionId, agent: ctx.liveAgent(sessionId) }
}

function escalations(server) {
  return server.requests.filter(
    (request) => request.method === 'POST' && request.path.endsWith('/escalate'),
  )
}

test('agent/error and turn/end(error) report execution_anomaly/error once per turn', async () => {
  const { server, ctx, bridge, agent } = await createClaimedWatchdogFixture()
  try {
    await ctx.emit('agent/error', {
      agent,
      turn: 7,
      step: 2,
      error: new Error('model stream exploded'),
    })
    assert.equal(escalations(server).length, 1)
    const first = escalations(server)[0].body
    assert.equal(first.kind, 'execution_anomaly')
    assert.equal(first.anomaly, 'error')
    assert.ok(first.detail.includes('turn 7'))
    assert.ok(first.detail.includes('model stream exploded'))

    // The durable turn/end(error) for the same turn is the same anomaly.
    await ctx.emit('session/event', agent.session, {
      type: 'turn/end',
      turn: 7,
      reason: { kind: 'error', error: { code: 'UNKNOWN', message: 'model stream exploded' } },
    })
    assert.equal(escalations(server).length, 1, 'same turn must not be reported twice')

    // A different turn reached only through the durable event is reported too.
    await ctx.emit('session/event', agent.session, {
      type: 'turn/end',
      turn: 8,
      reason: { kind: 'error', error: { code: 'UPSTREAM', message: 'second failure' } },
    })
    assert.equal(escalations(server).length, 2)
    assert.equal(escalations(server)[1].body.anomaly, 'error')
    assert.ok(escalations(server)[1].body.detail.includes('second failure'))
    assert.ok(escalations(server)[1].body.detail.includes('turn 8'))

    // An event for a session with no strong work-package binding is ignored.
    const unrelated = { id: 'unbound-session', session: { id: 'unbound-session' } }
    await ctx.emit('agent/error', { agent: unrelated, turn: 1, step: 1, error: 'nope' })
    assert.equal(escalations(server).length, 2)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('agent/paused reports blocked only when pendingInput probes approval or question', async () => {
  const { server, ctx, bridge, sessionId, agent } = await createClaimedWatchdogFixture()
  try {
    ctx.setPendingInput(sessionId, ['approval'])
    await ctx.emit('agent/paused', { agent, id: 'pause-1' })
    assert.equal(escalations(server).length, 1)
    assert.equal(escalations(server)[0].body.kind, 'execution_anomaly')
    assert.equal(escalations(server)[0].body.anomaly, 'blocked')
    assert.ok(escalations(server)[0].body.detail.includes('pendingInput: approval'))
    assert.ok(
      ctx.calls.some(
        (call) =>
          call.service === 'sessionController' &&
          call.method === 'state' &&
          call.sessionId === sessionId,
      ),
    )

    // Duplicate delivery of the same pause signal is deduplicated.
    await ctx.emit('agent/paused', { agent, id: 'pause-1' })
    assert.equal(escalations(server).length, 1)

    await ctx.emit('agent/resumed', { agent, id: 'pause-1' })
    ctx.setPendingInput(sessionId, ['question'])
    await ctx.emit('agent/paused', { agent, id: 'pause-2' })
    assert.equal(escalations(server).length, 2)
    assert.equal(escalations(server)[1].body.anomaly, 'blocked')
    assert.ok(escalations(server)[1].body.detail.includes('pendingInput: question'))

    ctx.setPendingInput(sessionId, ['other'])
    await ctx.emit('agent/paused', { agent, id: 'pause-3' })
    ctx.setPendingInput(sessionId, [])
    await ctx.emit('agent/paused', { agent, id: 'pause-4' })
    await ctx.emit('agent/status', { agent, status: 'idle' })
    await delay(20)
    assert.equal(escalations(server).length, 2, 'other/empty pendingInput and idle must not escalate')
    assert.ok(
      ctx.calls.filter(
        (call) => call.service === 'sessionController' && call.method === 'state',
      ).length >= 4,
      'agent/paused must actively probe sessionController.state',
    )
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('a running session sends periodic heartbeats and idle stops the timer', async () => {
  const { server, ctx, bridge, agent } = await createClaimedWatchdogFixture(25)
  try {
    const heartbeatRequests = () =>
      server.requests.filter(
        (request) =>
          request.method === 'POST' && request.path === '/api/work-packages/1/heartbeat',
      )
    assert.equal(heartbeatRequests().length, 0)
    await ctx.emit('agent/status', { agent, status: 'running' })
    await waitFor(() => heartbeatRequests().length >= 3, {
      timeoutMs: 1000,
      message: 'expected an immediate and then periodic running heartbeat',
    })
    await ctx.emit('agent/status', { agent, status: 'idle' })
    await delay(20)
    const stoppedAt = heartbeatRequests().length
    await delay(90)
    assert.equal(heartbeatRequests().length, stoppedAt, 'idle must stop further heartbeats')
    assert.equal(escalations(server).length, 0, 'heartbeats/idle are not anomaly events')
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})
