import assert from 'node:assert/strict'
import test from 'node:test'

import { apply } from '../index.js'
import { createBridge } from '../lib/bridge.js'
import { registerDshHostServiceInjection } from '../lib/dsh-sessions.js'
import {
  createFakeCordis,
  delay,
  silentLogger,
  TEST_DEFINE_TOOL,
  waitFor,
} from '../test-kit/fake-cordis.js'
import { startMockHub } from '../test-kit/mock-hub.js'

/**
 * Cordis-like optional dependency injection that can resolve *after* the
 * plugin applied. The stock test double in support/fake-connection.js only
 * resolves synchronously, which cannot prove the bridge stays unblocked while
 * `workspaceRegistry` is still unavailable.
 */
function installDynamicInject(ctx) {
  const services = new Map()
  const pending = []
  const calls = []
  ctx.injectCalls = calls
  ctx.inject = (deps, callback) => {
    const names = Array.isArray(deps) ? [...deps] : [deps]
    const record = { deps: names, called: false, released: false, disposed: false }
    calls.push(record)
    const disposers = []
    let disposed = false
    let activated = false
    const tryActivate = () => {
      if (activated || disposed) return
      if (!names.every((name) => services.has(name))) return
      activated = true
      record.called = true
      const child = {}
      for (const name of names) child[name] = services.get(name)
      const dispose = callback(child, {})
      if (typeof dispose === 'function') {
        disposers.push(() => {
          record.released = true
          return dispose()
        })
      }
    }
    pending.push(tryActivate)
    tryActivate()
    return {
      async dispose() {
        if (disposed) return
        disposed = true
        record.disposed = true
        for (const run of disposers.splice(0).reverse()) {
          await run()
        }
      },
    }
  }
  ctx.provideService = (name, service) => {
    services.set(name, service)
    for (const activate of [...pending]) activate()
    return service
  }
  return ctx
}

test('registerDshHostServiceInjection binds a late workspaceRegistry and releases it on dispose', async () => {
  const ctx = createFakeCordis()
  // The real Host exposes workspaceRegistry only through `ctx.inject`, not as
  // a readable property of the root ctx.
  delete ctx.workspaceRegistry
  installDynamicInject(ctx)
  const server = await startMockHub()
  const logger = silentLogger()
  const bridge = createBridge({
    ctx,
    config: { baseUrl: server.url, reconnectBaseDelayMs: 5, reconnectMaxDelayMs: 20 },
    runtime: { logger },
  })
  const dispose = registerDshHostServiceInjection({ ctx, bridge, runtime: { logger } })
  try {
    const workspaceInject = ctx.injectCalls.find((call) =>
      call.deps.includes('workspaceRegistry'),
    )
    const sessionsInject = ctx.injectCalls.find((call) => call.deps.includes('sessions'))
    assert.ok(workspaceInject, 'workspaceRegistry injection must be registered')
    assert.ok(sessionsInject, 'sessions injection must be registered')
    assert.equal(workspaceInject.called, false)
    assert.equal(bridge.sessions.workspaceRegistry(), undefined)

    // Missing registry degrades to an explicit failure instead of blocking.
    const before = await bridge.sessions.cleanupSessions({
      action: 'archive',
      sessionIds: ['dyn-1'],
    })
    assert.equal(before.failed, 1)
    assert.equal(before.results[0].reason, '当前 DSH 未提供归档接口')

    const archived = []
    const registry = {
      archivedSessionIds: archived,
      async archiveSession(id) {
        archived.push(id)
      },
      async deleteSession() {},
      async listStoredHeaders() {
        return []
      },
    }
    ctx.provideService('workspaceRegistry', registry)
    assert.equal(workspaceInject.called, true)
    assert.equal(bridge.sessions.workspaceRegistry(), registry)
    const after = await bridge.sessions.cleanupSessions({
      action: 'archive',
      sessionIds: ['dyn-1'],
    })
    assert.equal(after.succeeded, 1)
    assert.deepEqual(archived, ['dyn-1'])

    await dispose()
    assert.equal(workspaceInject.disposed, true)
    assert.equal(workspaceInject.released, true)
    assert.equal(bridge.sessions.workspaceRegistry(), undefined)
    const released = await bridge.sessions.cleanupSessions({
      action: 'archive',
      sessionIds: ['dyn-2'],
    })
    assert.equal(released.failed, 1)
    assert.equal(released.results[0].reason, '当前 DSH 未提供归档接口')
  } finally {
    await dispose()
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('apply stays unblocked without workspaceRegistry and disposes the optional injections on stop', async () => {
  const ctx = createFakeCordis()
  delete ctx.workspaceRegistry
  installDynamicInject(ctx)
  const server = await startMockHub()
  try {
    const stop = await apply(
      ctx,
      { baseUrl: server.url, reconnectBaseDelayMs: 5, reconnectMaxDelayMs: 20 },
      { defineTool: TEST_DEFINE_TOOL, logger: silentLogger() },
    )
    assert.deepEqual([...ctx.tools.keys()].sort(), [
      'hub_escalate',
      'hub_get_context',
      'hub_save_handoff',
      'hub_submit',
    ])
    assert.deepEqual(
      ctx.injectCalls.map((call) => call.deps),
      [['connection'], ['workspaceRegistry'], ['sessions']],
    )
    const workspaceInject = ctx.injectCalls[1]
    assert.equal(workspaceInject.called, false)
    await waitFor(() => server.sseConnections.length === 1, {
      message: 'SSE must connect while workspaceRegistry is still unavailable',
    })
    ctx.provideService('workspaceRegistry', { archiveSession: async () => {} })
    assert.equal(workspaceInject.called, true)
    await stop()
    assert.equal(workspaceInject.disposed, true)
    assert.equal(workspaceInject.released, true)
    assert.equal(ctx.tools.size, 0, 'stop must release the registered Hub tools')
  } finally {
    await server.close()
    await ctx.dispose()
  }
})

test('SSE dsh_sessions_cleanup archives and deletes through the injected registry and posts cleanup-result receipts', async () => {
  const ctx = createFakeCordis()
  delete ctx.workspaceRegistry
  installDynamicInject(ctx)
  const archived = []
  const deleted = []
  const receipts = []
  const server = await startMockHub()
  const originalFetch = globalThis.fetch
  const fetchImpl = async (url, init) => {
    const target = String(url)
    if (target.endsWith('/api/dsh-sessions/cleanup-result')) {
      receipts.push({
        method: init?.method,
        body: JSON.parse(String(init?.body ?? '{}')),
      })
      return new Response(JSON.stringify({ accepted: true }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    }
    return originalFetch(url, init)
  }
  let eventStream = null
  const bufferedEvents = []
  server.sseHook = async ({ res }) => {
    if (eventStream) return false
    eventStream = res
    for (const block of bufferedEvents.splice(0)) res.write(block)
    return false
  }
  const sendCleanupEvent = (payload) => {
    const block = `event: dsh_sessions_cleanup\ndata: ${JSON.stringify(payload)}\n\n`
    if (eventStream) eventStream.write(block)
    else bufferedEvents.push(block)
  }

  const stop = await apply(
    ctx,
    { baseUrl: server.url, reconnectBaseDelayMs: 5, reconnectMaxDelayMs: 20 },
    { defineTool: TEST_DEFINE_TOOL, logger: silentLogger(), fetchImpl },
  )
  try {
    await waitFor(() => eventStream !== null, {
      message: 'bridge SSE must connect before workspaceRegistry exists',
    })
    const workspaceInject = ctx.injectCalls.find((call) =>
      call.deps.includes('workspaceRegistry'),
    )
    assert.equal(workspaceInject.called, false)

    const headers = [{ id: 'hub-wp-code-hit', title: '[WP-CLN-1] Completed task', updatedAt: 10 }]
    const registry = {
      archivedSessionIds: archived,
      listStoredHeaders: async () => headers,
      archiveSession: async (id) => {
        if (!archived.includes(id)) archived.push(id)
      },
      deleteSession: async (id) => {
        deleted.push(id)
        const index = headers.findIndex((header) => header.id === id)
        if (index >= 0) headers.splice(index, 1)
      },
    }
    ctx.provideService('workspaceRegistry', registry)
    assert.equal(workspaceInject.called, true)
    await delay(5)

    // Archive: DB-registered session id + title-prefix match from the injected registry.
    sendCleanupEvent({
      request_id: 'req-archive-1',
      initiative_id: 14,
      initiative_code: 'REQ-CLN',
      action: 'archive',
      session_ids: ['hub-wp-db-hit'],
      work_package_codes: ['WP-CLN-1'],
    })
    await waitFor(() => receipts.length === 1, {
      message: 'archive receipt must be posted to cleanup-result',
    })
    assert.deepEqual([...archived].sort(), ['hub-wp-code-hit', 'hub-wp-db-hit'])
    assert.equal(receipts[0].method, 'POST')
    assert.equal(receipts[0].body.request_id, 'req-archive-1')
    assert.equal(receipts[0].body.initiative_id, 14)
    assert.equal(receipts[0].body.action, 'archive')
    assert.equal(receipts[0].body.requested, 2)
    assert.equal(receipts[0].body.succeeded, 2)
    assert.equal(receipts[0].body.skipped, 0)
    assert.equal(receipts[0].body.failed, 0)
    assert.deepEqual(receipts[0].body.results, [
      { sessionId: 'hub-wp-db-hit', status: 'succeeded' },
      { sessionId: 'hub-wp-code-hit', status: 'succeeded' },
    ])

    // Delete: real deleteSession on the injected registry.
    sendCleanupEvent({
      request_id: 'req-delete-2',
      initiative_id: 14,
      initiative_code: 'REQ-CLN',
      action: 'delete',
      session_ids: ['hub-wp-delete-db'],
      work_package_codes: [],
    })
    await waitFor(() => receipts.length === 2, {
      message: 'delete receipt must be posted to cleanup-result',
    })
    assert.deepEqual(deleted, ['hub-wp-delete-db'])
    assert.equal(receipts[1].body.request_id, 'req-delete-2')
    assert.equal(receipts[1].body.action, 'delete')
    assert.equal(receipts[1].body.requested, 1)
    assert.equal(receipts[1].body.succeeded, 1)
    assert.deepEqual(receipts[1].body.results, [
      { sessionId: 'hub-wp-delete-db', status: 'succeeded' },
    ])

    // A Host without archiveSession posts the real per-session failure reason
    // so the UI can report it instead of a fake success.
    delete registry.archiveSession
    sendCleanupEvent({
      request_id: 'req-archive-failed-3',
      initiative_id: 14,
      initiative_code: 'REQ-CLN',
      action: 'archive',
      session_ids: ['hub-wp-missing-api'],
      work_package_codes: [],
    })
    await waitFor(() => receipts.length === 3, {
      message: 'failed receipt must still be posted to cleanup-result',
    })
    assert.equal(receipts[2].body.requested, 1)
    assert.equal(receipts[2].body.succeeded, 0)
    assert.equal(receipts[2].body.failed, 1)
    assert.deepEqual(receipts[2].body.results, [
      { sessionId: 'hub-wp-missing-api', status: 'failed', reason: '当前 DSH 未提供归档接口' },
    ])

    await stop()
    assert.equal(workspaceInject.released, true)
  } finally {
    await stop()
    await server.close()
    await ctx.dispose()
  }
})
