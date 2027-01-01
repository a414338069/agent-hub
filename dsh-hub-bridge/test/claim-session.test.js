import assert from 'node:assert/strict'
import test from 'node:test'

import { createBridge, initiativeAllowsHarness } from '../lib/bridge.js'
import { delay, createFakeCordis, silentLogger, waitFor } from '../test-kit/fake-cordis.js'
import {
  makeInitiative,
  makeWorkPackage,
  startMockHub,
  worktreePathFor,
} from '../test-kit/mock-hub.js'

function postRequests(server, suffix) {
  return server.requests.filter(
    (request) => request.method === 'POST' && request.path.endsWith(suffix),
  )
}

test('reconcile claims one package under max_concurrency and runs the full native session chain', async () => {
  const trace = []
  const initiative = makeInitiative({ id: 1, max_concurrency: 1 })
  const first = makeWorkPackage({ id: 1, code: 'WP-001', initiative_id: 1 })
  const second = makeWorkPackage({ id: 2, code: 'WP-002', initiative_id: 1 })
  const server = await startMockHub({
    trace,
    initiatives: [initiative],
    packages: [first, second],
  })
  const ctx = createFakeCordis({ trace })
  const firstWorktree = worktreePathFor(initiative, first)
  const workspace = ctx.registerWorkspace(firstWorktree, { id: 'ws-claimed' })
  const logger = silentLogger()
  const bridge = createBridge({
    ctx,
    config: {
      baseUrl: server.url,
      reconnectBaseDelayMs: 5,
      reconnectMaxDelayMs: 20,
      heartbeatIntervalMs: 1000,
    },
    runtime: { logger },
  })
  try {
    bridge.start()
    await waitFor(() => ctx.followups.length === 1, { message: 'expected initial followup' })
    await waitFor(() => server.sseConnections.length === 1)

    assert.equal(postRequests(server, '/claim').length, 1)
    assert.equal(postRequests(server, '/claim')[0].path, '/api/work-packages/1/claim')
    assert.deepEqual(postRequests(server, '/claim')[0].body, { harness: 'dsh_desktop' })
    assert.equal(server.findPackage(1).claimed_harness, 'dsh_desktop')
    assert.equal(server.findPackage(1).status, 'IN_DEV')
    assert.equal(server.findPackage(2).status, 'READY_FOR_DEV')
    assert.equal(ctx.agents.create !== undefined, true)
    assert.equal(ctx.calls.filter((call) => call.method === 'create').length, 1)

    const create = ctx.calls.find((call) => call.service === 'agents' && call.method === 'create')
    const sessionId = ctx.followups[0].sessionId
    assert.match(sessionId, /^hub-wp-1-/)
    assert.equal(create.options.sessionId, sessionId)
    assert.deepEqual(create.options.meta, {
      cwd: firstWorktree,
      agentPreset: 'standard',
    })
    const mount = ctx.calls.find(
      (call) => call.service === 'agentPresets' && call.method === 'mount',
    )
    assert.equal(mount.preset, 'standard')
    assert.ok(mount.agentCtx.mounted.includes('standard'))
    assert.equal(ctx.agentCtxFor.get(sessionId), mount.agentCtx)
    const rename = ctx.calls.find(
      (call) => call.service === 'sessionTitle' && call.method === 'rename',
    )
    assert.equal(rename.sessionId, sessionId)
    assert.equal(rename.title, '[WP-001] 实现测试任务')
    assert.deepEqual(workspace.attachedSessions, [sessionId])

    const register = postRequests(server, '/sessions')[0]
    assert.deepEqual(register.body, {
      action: 'register',
      harness: 'dsh',
      seat: 'lead',
      status: 'ACTIVE',
      session_id: sessionId,
      token_used: 0,
    })
    assert.deepEqual(server.sessionList(1).map((item) => item.status), ['ACTIVE'])

    const followup = ctx.followups[0].message
    assert.equal(followup.role, 'user')
    assert.deepEqual(followup.source, { kind: 'user' })
    const text = followup.content[0].text
    assert.match(text, /\[WP-001\] 实现测试任务/)
    assert.ok(text.includes(firstWorktree))
    assert.ok(text.includes('hub_get_context'))
    assert.ok(text.includes('hub_submit'))

    const indexOf = (predicate) => trace.findIndex(predicate)
    const claimIndex = indexOf(
      (item) =>
        item.kind === 'http' &&
        item.method === 'POST' &&
        item.path === '/api/work-packages/1/claim',
    )
    const createIndex = indexOf(
      (item) => item.kind === 'dsh' && item.service === 'agents' && item.method === 'create',
    )
    const mountIndex = indexOf(
      (item) => item.kind === 'dsh' && item.service === 'agentPresets' && item.method === 'mount',
    )
    const renameIndex = indexOf(
      (item) =>
        item.kind === 'dsh' && item.service === 'sessionTitle' && item.method === 'rename',
    )
    const attachIndex = indexOf(
      (item) => item.kind === 'dsh' && item.service === 'workspace' && item.method === 'attachSession',
    )
    const registerIndex = indexOf(
      (item) =>
        item.kind === 'http' &&
        item.method === 'POST' &&
        item.path === '/api/work-packages/1/sessions',
    )
    const followupIndex = indexOf(
      (item) => item.kind === 'dsh' && item.service === 'agent' && item.method === 'followup',
    )
    assert.ok(
      claimIndex >= 0 &&
        claimIndex < createIndex &&
        createIndex < mountIndex &&
        mountIndex < renameIndex &&
        renameIndex < attachIndex &&
        attachIndex < registerIndex &&
        registerIndex < followupIndex,
      `unexpected call order: ${JSON.stringify(
        trace.filter((item) => item.kind === 'dsh' || item.method === 'POST').map((item) => [item.kind, item.service, item.method, item.path]),
      )}`,
    )
    // Existing active session with no pending rework trigger must not receive a
    // second followup on the IN_DEV reconciliation pass.
    await delay(40)
    assert.equal(ctx.followups.length, 1)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('workspace attach failure is non-blocking and registration/followup still complete', async () => {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({ id: 11, code: 'WP-ATTACH', initiative_id: 1 })
  const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
  const ctx = createFakeCordis()
  ctx.registerWorkspace(worktreePathFor(initiative, pkg), { failAttach: true })
  const logger = silentLogger()
  const bridge = createBridge({
    ctx,
    config: {
      baseUrl: server.url,
      reconnectBaseDelayMs: 5,
      reconnectMaxDelayMs: 20,
      heartbeatIntervalMs: 1000,
    },
    runtime: { logger },
  })
  try {
    bridge.start()
    await waitFor(() => ctx.followups.length === 1)
    assert.equal(server.sessionList(11).length, 1)
    assert.equal(server.sessionList(11)[0].status, 'ACTIVE')
    assert.ok(logger.entries.some((entry) => entry.level === 'warn' && entry.message.includes('workspace attach')))
    assert.equal(ctx.followups.length, 1)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('one reconcile claims up to each initiative concurrency limit across multiple initiatives', async () => {
  const first = makeInitiative({ id: 1, code: 'REQ-A', max_concurrency: 2 })
  const second = makeInitiative({ id: 2, code: 'REQ-B', max_concurrency: 1 })
  const server = await startMockHub({
    initiatives: [first, second],
    packages: [
      makeWorkPackage({ id: 11, code: 'WP-A1', initiative_id: 1 }),
      makeWorkPackage({ id: 12, code: 'WP-A2', initiative_id: 1 }),
      makeWorkPackage({ id: 13, code: 'WP-A3', initiative_id: 1 }),
      makeWorkPackage({ id: 21, code: 'WP-B1', initiative_id: 2 }),
    ],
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
  try {
    bridge.start()
    await waitFor(() => ctx.followups.length === 3, {
      message: 'expected two claims from REQ-A and one from REQ-B',
    })
    await delay(40)
    assert.equal(ctx.followups.length, 3)
    assert.deepEqual(
      postRequests(server, '/claim').map((item) => item.path),
      [
        '/api/work-packages/11/claim',
        '/api/work-packages/12/claim',
        '/api/work-packages/21/claim',
      ],
    )
    assert.equal(server.findPackage(13).status, 'READY_FOR_DEV')
    for (const id of [11, 12, 21]) {
      assert.equal(server.findPackage(id).status, 'IN_DEV')
      assert.equal(server.sessionList(id).length, 1)
      assert.equal(server.sessionList(id)[0].status, 'ACTIVE')
    }
    assert.equal(ctx.calls.filter((call) => call.service === 'agents' && call.method === 'create').length, 3)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('reconcile does nothing while globally paused, when slots are full, or for a non-active initiative', async () => {
  {
    const initiative = makeInitiative({ id: 1 })
    const pkg = makeWorkPackage({ id: 1, initiative_id: 1 })
    const server = await startMockHub({
      initiatives: [initiative],
      packages: [pkg],
      globallyPaused: true,
    })
    const ctx = createFakeCordis()
    const bridge = createBridge({
      ctx,
      config: { baseUrl: server.url, reconnectBaseDelayMs: 5, reconnectMaxDelayMs: 20 },
      runtime: { logger: silentLogger() },
    })
    try {
      bridge.start()
      await waitFor(() => server.requests.some((item) => item.path === '/api/initiatives'))
      await delay(40)
      assert.equal(postRequests(server, '/claim').length, 0)
      assert.equal(ctx.calls.filter((call) => call.service === 'agents').length, 0)
      assert.equal(ctx.followups.length, 0)
    } finally {
      await bridge.stop()
      await server.close()
      await ctx.dispose()
    }
  }
  {
    const active = makeInitiative({ id: 2, code: 'REQ-002', max_concurrency: 1 })
    const paused = makeInitiative({ id: 3, code: 'REQ-003', status: 'PAUSED', max_concurrency: 5 })
    const server = await startMockHub({
      initiatives: [active, paused],
      packages: [
        makeWorkPackage({
          id: 21,
          initiative_id: 2,
          status: 'BLOCKED_ON_HUMAN',
          blocked_from: 'GATE_CHECKING',
        }),
        makeWorkPackage({ id: 22, initiative_id: 2, status: 'READY_FOR_DEV' }),
        makeWorkPackage({ id: 31, initiative_id: 3, status: 'READY_FOR_DEV' }),
      ],
    })
    const ctx = createFakeCordis()
    const bridge = createBridge({
      ctx,
      config: { baseUrl: server.url, reconnectBaseDelayMs: 5, reconnectMaxDelayMs: 20 },
      runtime: { logger: silentLogger() },
    })
    try {
      bridge.start()
      await waitFor(() => server.requests.some((item) => item.path === '/api/initiatives'))
      await delay(40)
      assert.equal(postRequests(server, '/claim').length, 0)
      assert.equal(ctx.calls.filter((call) => call.service === 'agents').length, 0)
      assert.equal(ctx.followups.length, 0)
    } finally {
      await bridge.stop()
      await server.close()
      await ctx.dispose()
    }
  }
})

test('slot accounting mirrors paused_from and blocked_from semantics of the real Hub', async () => {
  const runFixture = async ({ packages, expectClaims, initiative = makeInitiative({ id: 1, max_concurrency: 1 }) }) => {
    const server = await startMockHub({ initiatives: [initiative], packages })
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
    try {
      bridge.start()
      await waitFor(() => server.sseConnections.length === 1)
      await waitFor(() => server.requests.some((item) => item.path === '/api/initiatives'))
      if (expectClaims > 0) {
        await waitFor(() => ctx.followups.length === expectClaims, {
          message: `expected ${expectClaims} claimed package(s)`,
        })
      } else {
        await delay(50)
      }
      return {
        claims: postRequests(server, '/claim').map((item) => item.path),
        followups: ctx.followups.length,
        packages: server.packages.map((item) => ({ id: item.id, status: item.status })),
      }
    } finally {
      await bridge.stop()
      await server.close()
      await ctx.dispose()
    }
  }

  const pausedFromReady = await runFixture({
    packages: [
      makeWorkPackage({
        id: 101,
        initiative_id: 1,
        status: 'PAUSED',
        paused_from: 'READY_FOR_DEV',
      }),
      makeWorkPackage({ id: 102, initiative_id: 1, status: 'READY_FOR_DEV' }),
    ],
    expectClaims: 1,
  })
  assert.deepEqual(pausedFromReady.claims, ['/api/work-packages/102/claim'])
  assert.equal(pausedFromReady.followups, 1)
  assert.equal(pausedFromReady.packages.find((item) => item.id === 102).status, 'IN_DEV')

  const blockedWithoutFrom = await runFixture({
    packages: [
      makeWorkPackage({
        id: 111,
        initiative_id: 1,
        status: 'BLOCKED_ON_HUMAN',
        blocked_from: null,
      }),
      makeWorkPackage({ id: 112, initiative_id: 1, status: 'READY_FOR_DEV' }),
    ],
    expectClaims: 1,
  })
  assert.deepEqual(blockedWithoutFrom.claims, ['/api/work-packages/112/claim'])
  assert.equal(blockedWithoutFrom.followups, 1)

  const pausedFromActiveBlocked = await runFixture({
    packages: [
      makeWorkPackage({
        id: 121,
        initiative_id: 1,
        status: 'PAUSED',
        paused_from: 'BLOCKED_ON_HUMAN',
        blocked_from: 'IN_REVIEW',
      }),
      makeWorkPackage({ id: 122, initiative_id: 1, status: 'READY_FOR_DEV' }),
    ],
    expectClaims: 0,
  })
  assert.deepEqual(pausedFromActiveBlocked.claims, [])
  assert.equal(pausedFromActiveBlocked.followups, 0)
  assert.equal(
    pausedFromActiveBlocked.packages.find((item) => item.id === 122).status,
    'READY_FOR_DEV',
  )
})

test('global resume triggers a fresh reconcile and claim without an SSE reconnect', async () => {
  const initiative = makeInitiative({ id: 1, status: 'ACTIVE' })
  const pkg = makeWorkPackage({ id: 1, code: 'WP-GLOBAL-RESUME', initiative_id: 1 })
  const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
  server.pauseAll()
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
  try {
    bridge.start()
    await waitFor(() => server.sseConnections.length === 1)
    await waitFor(() => server.requests.some((item) => item.path === '/api/initiatives'))
    await delay(40)
    assert.equal(server.globallyPaused, true)
    assert.equal(postRequests(server, '/claim').length, 0)
    assert.equal(ctx.followups.length, 0)
    const statusBefore = server.requests.filter((item) => item.path === '/api/status').length
    const packagesBefore = server.requests.filter(
      (item) => item.path === '/api/work-packages',
    ).length

    const resumed = server.resumeAll()
    assert.equal(resumed.length, 1)
    await waitFor(() => ctx.followups.length === 1, {
      message: 'initiative_resumed must trigger reconcile and claim',
    })
    assert.equal(server.findInitiative(1).status, 'ACTIVE')
    assert.equal(server.findPackage(1).status, 'IN_DEV')
    assert.equal(postRequests(server, '/claim').length, 1)
    assert.ok(
      server.requests.filter((item) => item.path === '/api/status').length > statusBefore,
    )
    assert.ok(
      server.requests.filter((item) => item.path === '/api/work-packages').length > packagesBefore,
    )
    assert.equal(server.sseConnections.length, 1)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('newly ready packages from dependency unlock or single-package resume are claimed while SSE stays connected', async () => {
  {
    const initiative = makeInitiative({ id: 1 })
    const pkg = makeWorkPackage({
      id: 1,
      code: 'WP-UNLOCKED',
      initiative_id: 1,
      status: 'BLOCKED_BY_DEP',
    })
    const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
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
    try {
      bridge.start()
      await waitFor(() => server.sseConnections.length === 1)
      await delay(40)
      assert.equal(ctx.followups.length, 0)
      server.findPackage(1).status = 'READY_FOR_DEV'
      server.emit({
        initiative_id: 1,
        work_package_id: 1,
        event_type: 'work_package_state_changed',
        payload: {
          from: 'BLOCKED_BY_DEP',
          to: 'READY_FOR_DEV',
          reason: 'all_dependencies_done',
        },
      })
      await waitFor(() => ctx.followups.length === 1, {
        message: 'work_package_state_changed to READY_FOR_DEV must trigger claim',
      })
      assert.equal(postRequests(server, '/claim').length, 1)
      assert.equal(server.findPackage(1).status, 'IN_DEV')
      assert.equal(server.sseConnections.length, 1)
    } finally {
      await bridge.stop()
      await server.close()
      await ctx.dispose()
    }
  }
  {
    const initiative = makeInitiative({ id: 1 })
    const pkg = makeWorkPackage({
      id: 2,
      code: 'WP-RESUMED-READY',
      initiative_id: 1,
      status: 'PAUSED',
      paused_from: 'READY_FOR_DEV',
    })
    const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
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
    try {
      bridge.start()
      await waitFor(() => server.sseConnections.length === 1)
      await delay(40)
      assert.equal(ctx.followups.length, 0)
      server.findPackage(2).status = 'READY_FOR_DEV'
      server.findPackage(2).paused_from = null
      server.emit({
        initiative_id: 1,
        work_package_id: 2,
        event_type: 'work_package_resumed',
        payload: { from: 'PAUSED', to: 'READY_FOR_DEV' },
      })
      await waitFor(() => ctx.followups.length === 1, {
        message: 'work_package_resumed to READY_FOR_DEV must trigger claim',
      })
      assert.equal(postRequests(server, '/claim').length, 1)
      assert.equal(server.findPackage(2).status, 'IN_DEV')
      assert.equal(server.sseConnections.length, 1)
    } finally {
      await bridge.stop()
      await server.close()
      await ctx.dispose()
    }
  }
})

test('a dropped SSE stream triggers full reconcile without duplicate claim, create, or followup', async () => {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({ id: 1, code: 'WP-RECONNECT', initiative_id: 1 })
  const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
  const ctx = createFakeCordis()
  const bridge = createBridge({
    ctx,
    config: {
      baseUrl: server.url,
      reconnectBaseDelayMs: 8,
      reconnectMaxDelayMs: 24,
      heartbeatIntervalMs: 1000,
    },
    runtime: { logger: silentLogger() },
  })
  try {
    bridge.start()
    await waitFor(() => ctx.followups.length === 1)
    await waitFor(() => server.sseConnections.length === 1)
    await waitFor(() => server.sseClients.length === 1)
    const statusCountBefore = server.requests.filter((item) => item.path === '/api/status').length
    const packagesCountBefore = server.requests.filter(
      (item) => item.path === '/api/work-packages',
    ).length
    server.sseClients[0].res.end()
    await waitFor(() => server.sseConnections.length >= 2, {
      message: 'expected SSE reconnect after server closed stream',
    })
    await waitFor(
      () =>
        server.requests.filter((item) => item.path === '/api/status').length > statusCountBefore &&
        server.requests.filter((item) => item.path === '/api/work-packages').length >
          packagesCountBefore,
      { message: 'reconnect must call status and work-packages again' },
    )
    await delay(40)
    assert.equal(postRequests(server, '/claim').length, 1)
    assert.equal(ctx.calls.filter((call) => call.method === 'create').length, 1)
    assert.equal(ctx.followups.length, 1)
    assert.ok(server.sseConnections[1].cursor >= 1)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('merge_succeeded frees a concurrency slot and claims the queued package on the same SSE connection', async () => {
  const initiative = makeInitiative({ id: 1, max_concurrency: 1 })
  const first = makeWorkPackage({ id: 1, code: 'WP-MERGE-ACTIVE', initiative_id: 1 })
  const second = makeWorkPackage({ id: 2, code: 'WP-MERGE-QUEUED', initiative_id: 1 })
  const server = await startMockHub({ initiatives: [initiative], packages: [first, second] })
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
  try {
    bridge.start()
    await waitFor(() => ctx.followups.length === 1, {
      message: 'expected the first package to fill the only concurrency slot',
    })
    await waitFor(() => server.sseConnections.length === 1)
    await waitFor(() => server.sseClients.length === 1)
    await delay(30)
    assert.equal(server.findPackage(1).status, 'IN_DEV')
    assert.equal(server.findPackage(2).status, 'READY_FOR_DEV')
    assert.equal(ctx.followups.length, 1)
    assert.equal(postRequests(server, '/claim').length, 1)

    server.findPackage(1).status = 'DONE'
    server.emit({
      initiative_id: 1,
      work_package_id: 1,
      event_type: 'merge_succeeded',
      actor: 'system',
      payload: { from: 'MERGING', to: 'DONE' },
    })

    await waitFor(() => ctx.followups.length === 2, {
      message: 'merge_succeeded must release the slot and claim the queued READY_FOR_DEV package',
    })
    assert.equal(server.findPackage(2).status, 'IN_DEV')
    assert.deepEqual(
      postRequests(server, '/claim').map((item) => item.path),
      ['/api/work-packages/1/claim', '/api/work-packages/2/claim'],
    )
    const sessions = server.sessionList(2)
    assert.equal(sessions.length, 1)
    assert.equal(sessions[0].status, 'ACTIVE')
    assert.equal(sessions[0].harness, 'dsh')
    assert.equal(sessions[0].seat, 'lead')
    assert.equal(ctx.followups[1].sessionId, sessions[0].session_id)
    assert.equal(server.sseConnections.length, 1)
    assert.equal(server.sseClients.length, 1)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('decision_resolved CANCELLED frees a concurrency slot and claims the queued package on the same SSE connection', async () => {
  const initiative = makeInitiative({ id: 1, max_concurrency: 3 })
  const packages = [1, 2, 3, 4].map((id) =>
    makeWorkPackage({ id, code: `WP-CANCEL-${id}`, initiative_id: 1 }),
  )
  const server = await startMockHub({ initiatives: [initiative], packages })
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
  try {
    bridge.start()
    await waitFor(() => ctx.followups.length === 3, {
      message: 'expected three packages claimed up to max_concurrency',
    })
    await waitFor(() => server.sseConnections.length === 1)
    await waitFor(() => server.sseClients.length === 1)
    await delay(30)
    for (const id of [1, 2, 3]) assert.equal(server.findPackage(id).status, 'IN_DEV')
    assert.equal(server.findPackage(4).status, 'READY_FOR_DEV')
    assert.equal(ctx.followups.length, 3)
    assert.equal(postRequests(server, '/claim').length, 3)

    server.findPackage(2).status = 'CANCELLED'
    server.emit({
      initiative_id: 1,
      work_package_id: 2,
      event_type: 'decision_resolved',
      actor: 'owner',
      payload: {
        decision_id: 1,
        code: 'DEC-CANCEL',
        action: 'CANCEL_WORK_PACKAGE',
        comment: '取消阻塞工作包，释放并发槽位',
        status: 'CANCELLED',
      },
    })

    await waitFor(() => ctx.followups.length === 4, {
      message: 'decision_resolved CANCELLED must release the slot and claim the queued package',
    })
    assert.equal(server.findPackage(2).status, 'CANCELLED')
    assert.equal(server.findPackage(4).status, 'IN_DEV')
    assert.deepEqual(
      postRequests(server, '/claim').map((item) => item.path),
      [
        '/api/work-packages/1/claim',
        '/api/work-packages/2/claim',
        '/api/work-packages/3/claim',
        '/api/work-packages/4/claim',
      ],
    )
    const sessions = server.sessionList(4)
    assert.equal(sessions.length, 1)
    assert.equal(sessions[0].status, 'ACTIVE')
    assert.equal(sessions[0].harness, 'dsh')
    assert.equal(sessions[0].seat, 'lead')
    assert.ok(ctx.followups.some((item) => item.sessionId === sessions[0].session_id))
    assert.equal(server.sseConnections.length, 1)
    assert.equal(server.sseClients.length, 1)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('claiming requires dsh_desktop in seats.tech_leads when present, with backward compatibility when absent', async () => {
  const scenarios = [
    {
      name: 'listed with dsh_desktop',
      harnessStatus: { seats: { tech_leads: ['pi_agent', 'dsh_desktop'] } },
      expectClaim: true,
    },
    {
      name: 'excluded from tech_leads',
      harnessStatus: { seats: { tech_leads: ['pi_agent'] } },
      expectClaim: false,
    },
    {
      name: 'empty tech_leads',
      harnessStatus: { seats: { tech_leads: [] } },
      expectClaim: false,
    },
    {
      name: 'status without seats.tech_leads',
      harnessStatus: { harnesses: ['pi_agent'], seats: { architects: ['dsh_desktop'] } },
      expectClaim: true,
    },
    {
      name: 'default mock status',
      harnessStatus: null,
      expectClaim: true,
    },
  ]
  for (const scenario of scenarios) {
    const initiative = makeInitiative({ id: 1 })
    const pkg = makeWorkPackage({ id: 1, code: 'WP-HARNESS-STATUS', initiative_id: 1 })
    const server = await startMockHub({
      initiatives: [initiative],
      packages: [pkg],
      harnessStatus: scenario.harnessStatus,
    })
    const ctx = createFakeCordis()
    const bridge = createBridge({
      ctx,
      config: { baseUrl: server.url, reconnectBaseDelayMs: 5, reconnectMaxDelayMs: 20 },
      runtime: { logger: silentLogger() },
    })
    try {
      await bridge.reconcile({ initial: true })
      const claims = postRequests(server, '/claim')
      assert.ok(
        server.requests.some((item) => item.method === 'GET' && item.path === '/api/harness/status'),
        `${scenario.name}: harness status must be consulted before claiming`,
      )
      if (scenario.expectClaim) {
        assert.equal(claims.length, 1, scenario.name)
        assert.deepEqual(claims[0].body, { harness: 'dsh_desktop' }, scenario.name)
        assert.equal(server.findPackage(1).status, 'IN_DEV', scenario.name)
        assert.equal(server.findPackage(1).claimed_harness, 'dsh_desktop', scenario.name)
        assert.equal(ctx.followups.length, 1, scenario.name)
      } else {
        assert.equal(claims.length, 0, scenario.name)
        assert.equal(server.findPackage(1).status, 'READY_FOR_DEV', scenario.name)
        assert.equal(ctx.followups.length, 0, scenario.name)
      }
    } finally {
      await bridge.stop()
      await server.close()
      await ctx.dispose()
    }
  }
})

test('reconcile skips IN_DEV recovery for packages claimed by another harness', async () => {
  const initiative = makeInitiative({ id: 1 })
  const foreign = makeWorkPackage({
    id: 31,
    code: 'WP-FOREIGN',
    initiative_id: 1,
    status: 'IN_DEV',
    claimed_harness: 'pi_agent',
    worktree_path: worktreePathFor(initiative, { id: 31, code: 'WP-FOREIGN' }),
    branch_name: 'hub-wp/REQ-001/WP-FOREIGN',
  })
  const own = makeWorkPackage({
    id: 32,
    code: 'WP-OWN',
    initiative_id: 1,
    status: 'IN_DEV',
    claimed_harness: 'dsh_desktop',
    worktree_path: worktreePathFor(initiative, { id: 32, code: 'WP-OWN' }),
    branch_name: 'hub-wp/REQ-001/WP-OWN',
  })
  const legacy = makeWorkPackage({
    id: 33,
    code: 'WP-LEGACY',
    initiative_id: 1,
    status: 'IN_DEV',
    claimed_harness: null,
    worktree_path: worktreePathFor(initiative, { id: 33, code: 'WP-LEGACY' }),
    branch_name: 'hub-wp/REQ-001/WP-LEGACY',
  })
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [foreign, own, legacy],
  })
  const ctx = createFakeCordis()
  const bridge = createBridge({
    ctx,
    config: { baseUrl: server.url, reconnectBaseDelayMs: 5, reconnectMaxDelayMs: 20 },
    runtime: { logger: silentLogger() },
  })
  try {
    await bridge.reconcile({ initial: true })
    assert.equal(server.sessionList(31).length, 0, 'foreign package must not get a restored session')
    assert.equal(server.sessionList(32).length, 1, 'own claimed_harness package recovers normally')
    assert.equal(server.sessionList(33).length, 1, 'null claimed_harness stays backward compatible')
    assert.equal(ctx.followups.length, 2)
    assert.ok(ctx.followups.every((item) => !item.sessionId.startsWith('hub-wp-31-')))
    assert.equal(
      server.requests.filter(
        (item) =>
          item.method === 'GET' && item.path === '/api/work-packages/31/sessions',
      ).length,
      0,
      'foreign packages are skipped before sessions/timeline recovery calls',
    )
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('SSE wake triggers skip packages claimed by another harness', async () => {
  const initiative = makeInitiative({ id: 1 })
  const foreign = makeWorkPackage({
    id: 41,
    code: 'WP-SSE-FOREIGN',
    initiative_id: 1,
    status: 'IN_DEV',
    claimed_harness: 'pi_agent',
    worktree_path: worktreePathFor(initiative, { id: 41, code: 'WP-SSE-FOREIGN' }),
    branch_name: 'hub-wp/REQ-001/WP-SSE-FOREIGN',
  })
  const server = await startMockHub({ initiatives: [initiative], packages: [foreign] })
  const ctx = createFakeCordis()
  const bridge = createBridge({
    ctx,
    config: { baseUrl: server.url, reconnectBaseDelayMs: 5, reconnectMaxDelayMs: 20 },
    runtime: { logger: silentLogger() },
  })
  try {
    bridge.start()
    await waitFor(() => server.sseClients.length === 1)
    await delay(30)
    assert.equal(ctx.followups.length, 0)

    server.emit({
      initiative_id: 1,
      work_package_id: 41,
      event_type: 'gate_failed',
      actor: 'system',
      payload: { summary: 'gate failed', to: 'IN_DEV' },
    })
    server.emit({
      initiative_id: 1,
      work_package_id: 41,
      event_type: 'review_rejected',
      actor: 'architect',
      payload: { comment: '打回' },
    })
    await waitFor(
      () =>
        server.requests.filter(
          (item) => item.method === 'GET' && item.path === '/api/work-packages/41',
        ).length >= 2,
      { message: 'SSE wake triggers must fetch the package before skipping it' },
    )
    await delay(40)
    assert.equal(ctx.followups.length, 0)
    assert.equal(
      ctx.calls.filter((call) => call.service === 'agents' && call.method === 'create').length,
      0,
    )
    assert.equal(server.sessionList(41).length, 0)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('mock hub keeps claimed_harness null when an older client claims with no body', async () => {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({ id: 51, code: 'WP-OLD-CLIENT', initiative_id: 1 })
  const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
  try {
    const response = await fetch(`${server.url}/api/work-packages/51/claim`, {
      method: 'POST',
    })
    assert.equal(response.status, 200)
    const claimed = await response.json()
    assert.equal(claimed.claimed_harness, null)
    assert.equal(server.findPackage(51).claimed_harness, null)
  } finally {
    await server.close()
  }
})

test('initiativeAllowsHarness admits missing/empty lists and only listed harnesses', () => {
  assert.equal(initiativeAllowsHarness({}, 'dsh_desktop'), true)
  assert.equal(initiativeAllowsHarness({ delivery_harnesses: null }, 'dsh_desktop'), true)
  assert.equal(initiativeAllowsHarness({ delivery_harnesses: [] }, 'dsh_desktop'), true)
  assert.equal(initiativeAllowsHarness({ delivery_harnesses: ['pi_agent'] }, 'dsh_desktop'), false)
  assert.equal(
    initiativeAllowsHarness({ delivery_harnesses: ['pi_agent', 'dsh_desktop'] }, 'dsh_desktop'),
    true,
  )
  assert.equal(
    initiativeAllowsHarness({ delivery_harnesses: [' DSH_DESKTOP '] }, 'dsh_desktop'),
    true,
  )
  assert.equal(
    initiativeAllowsHarness({ delivery_harnesses: ['codex_cli', 'claude_code'] }, 'dsh_desktop'),
    false,
  )
  assert.equal(initiativeAllowsHarness({ delivery_harnesses: [''] }, 'dsh_desktop'), false)
})

test('initiative delivery_harnesses pre-filters claims and initiative_routing_updated rebalances', async () => {
  const initiative = makeInitiative({
    id: 1,
    max_concurrency: 3,
    delivery_harnesses: ['pi_agent', 'codex_cli'],
  })
  const pkg = makeWorkPackage({ id: 1, code: 'WP-ROUTING', initiative_id: 1 })
  const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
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
  try {
    bridge.start()
    await waitFor(
      () =>
        server.sseClients.length === 1 &&
        server.requests.some((item) => item.path === '/api/initiatives'),
      { message: 'initial reconcile and SSE connection' },
    )
    await delay(80)
    assert.equal(
      postRequests(server, '/claim').length,
      0,
      'initiative routing snapshot excludes dsh_desktop; no /claim may be issued',
    )
    assert.equal(server.findPackage(1).status, 'READY_FOR_DEV')
    assert.equal(ctx.followups.length, 0)

    server.findInitiative(1).delivery_harnesses = ['dsh_desktop']
    server.emit({
      initiative_id: 1,
      work_package_id: null,
      event_type: 'initiative_routing_updated',
      actor: 'owner',
      payload: {
        code: initiative.code,
        delivery_harnesses: ['dsh_desktop'],
        previous: { delivery_harnesses: ['pi_agent', 'codex_cli'] },
      },
    })
    await waitFor(() => ctx.followups.length === 1, {
      message: 'initiative_routing_updated must reconcile and claim for the newly allowed harness',
    })
    const claims = postRequests(server, '/claim')
    assert.equal(claims.length, 1)
    assert.equal(claims[0].path, '/api/work-packages/1/claim')
    assert.deepEqual(claims[0].body, { harness: 'dsh_desktop' })
    assert.equal(server.findPackage(1).status, 'IN_DEV')
    assert.equal(server.findPackage(1).claimed_harness, 'dsh_desktop')
    assert.equal(server.sseConnections.length, 1)
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('missing or empty initiative delivery_harnesses keeps backward-compatible DSH claims', async () => {
  for (const delivery_harnesses of [undefined, [], null]) {
    const name = delivery_harnesses === undefined ? 'missing' : JSON.stringify(delivery_harnesses)
    const initiative = makeInitiative({ id: 1, delivery_harnesses })
    const pkg = makeWorkPackage({ id: 1, code: 'WP-ROUTING-LEGACY', initiative_id: 1 })
    const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
    const ctx = createFakeCordis()
    const bridge = createBridge({
      ctx,
      config: { baseUrl: server.url, reconnectBaseDelayMs: 5, reconnectMaxDelayMs: 20 },
      runtime: { logger: silentLogger() },
    })
    try {
      await bridge.reconcile({ initial: true })
      const claims = postRequests(server, '/claim')
      assert.equal(claims.length, 1, `${name}: legacy routing snapshot must still claim`)
      assert.deepEqual(claims[0].body, { harness: 'dsh_desktop' }, name)
      assert.equal(server.findPackage(1).status, 'IN_DEV', name)
      assert.equal(ctx.followups.length, 1, name)
    } finally {
      await bridge.stop()
      await server.close()
      await ctx.dispose()
    }
  }
})
