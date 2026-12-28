import assert from 'node:assert/strict'
import test from 'node:test'

import { createBridge } from '../lib/bridge.js'
import { createFakeCordis, silentLogger } from '../test-kit/fake-cordis.js'
import {
  makeInitiative,
  makeWorkPackage,
  startMockHub,
  tempBranchFor,
  worktreePathFor,
} from '../test-kit/mock-hub.js'

test('reconcile reuses the fetched package snapshot instead of GETting each IN_DEV package', async () => {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({
    id: 21,
    code: 'WP-REUSE',
    initiative_id: 1,
    status: 'IN_DEV',
    worktree_path: worktreePathFor(initiative, { id: 21, code: 'WP-REUSE' }),
    branch_name: tempBranchFor(initiative, { id: 21, code: 'WP-REUSE' }),
  })
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [pkg],
    sessions: [
      {
        work_package_id: 21,
        seq: 1,
        harness: 'dsh',
        session_id: 'existing-reconcile-session',
        seat: 'lead',
        status: 'ACTIVE',
        token_used: 0,
        rounds_in_session: 0,
        started_at: 1,
        ended_at: null,
      },
    ],
  })
  const ctx = createFakeCordis()
  const bridge = createBridge({
    ctx,
    config: { baseUrl: server.url, reconnectBaseDelayMs: 5, reconnectMaxDelayMs: 20 },
    runtime: { logger: silentLogger() },
  })
  try {
    await bridge.reconcile({ initial: true })
    await bridge.reconcile()

    const perPackageGets = server.requests.filter(
      (request) => request.method === 'GET' && request.path === '/api/work-packages/21',
    )
    assert.deepEqual(perPackageGets, [], 'reconcile must not re-fetch a package from the list pass')
    assert.equal(
      server.requests.filter((request) => request.path === '/api/work-packages').length,
      2,
      'only the collection GET remains per reconcile',
    )
    assert.equal(
      server.requests.filter(
        (request) => request.method === 'GET' && request.path === '/api/work-packages/21/sessions',
      ).length,
      2,
      'the per-package session/should_rotate lookup still runs',
    )
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('resolveBinding queries active sessions first, caches the binding, and does not fall back on an authoritative miss', async () => {
  const seen = []
  const signal = new AbortController().signal
  const sessions = [
    {
      work_package_id: 42,
      session_id: 'active-dsh',
      seat: 'lead',
      harness: 'dsh',
      status: 'ACTIVE',
    },
    {
      work_package_id: 43,
      session_id: 'rotated-dsh',
      seat: 'lead',
      harness: 'dsh',
      status: 'ROTATED',
    },
    {
      work_package_id: 44,
      session_id: 'architect-dsh',
      seat: 'architect',
      harness: 'dsh',
      status: 'ACTIVE',
    },
    {
      work_package_id: 45,
      session_id: 'lead-antigravity',
      seat: 'lead',
      harness: 'antigravity',
      status: 'ACTIVE',
    },
  ]
  const fetchImpl = async (url, init = {}) => {
    seen.push({
      url: String(url),
      method: String(init.method ?? 'GET').toUpperCase(),
      signal: init.signal,
    })
    return new Response(JSON.stringify(sessions), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    })
  }
  const newBridge = () =>
    createBridge({
      ctx: {},
      config: { baseUrl: 'http://127.0.0.1:9' },
      runtime: { fetchImpl, logger: silentLogger() },
    })
  const bridge = newBridge()

  assert.deepEqual(await bridge.resolveBinding('active-dsh', { signal }), {
    workPackageId: 42,
    sessionId: 'active-dsh',
  })
  assert.equal(seen.length, 1)
  assert.equal(seen[0].method, 'GET')
  assert.equal(new URL(seen[0].url).pathname, '/api/sessions')
  assert.equal(new URL(seen[0].url).search, '?status=ACTIVE')
  assert.equal(seen[0].signal, signal, 'the caller AbortSignal must reach the active sessions GET')
  assert.equal(
    seen.some((request) => request.url.includes('/api/work-packages')),
    false,
    'a successful active-session lookup must not scan work packages',
  )

  await bridge.resolveBinding('active-dsh', { signal })
  assert.equal(seen.length, 1, 'the resolved binding is cached in memory')

  await assert.rejects(
    bridge.resolveBinding('rotated-dsh', { signal }),
    /not bound to an active Agent Hub delivery session/,
  )
  assert.equal(seen.length, 2, 'a reachable empty/missing active-session result is authoritative')
  assert.equal(new URL(seen[1].url).pathname, '/api/sessions')

  const otherBridge = newBridge()
  await assert.rejects(
    otherBridge.resolveBinding('architect-dsh', { signal }),
    /not bound to an active Agent Hub delivery session/,
  )
  await assert.rejects(
    otherBridge.resolveBinding('lead-antigravity', { signal }),
    /not bound to an active Agent Hub delivery session/,
  )
  assert.equal(seen.length, 4)
  assert.equal(
    seen.some((request) => request.url.includes('/api/work-packages')),
    false,
    'non-lead or non-DSH sessions are rejected directly by the active-session filter',
  )
})
