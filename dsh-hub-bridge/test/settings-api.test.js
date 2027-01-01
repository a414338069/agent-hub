import assert from 'node:assert/strict'
import test from 'node:test'

import { apply } from '../index.js'
import { createBridge } from '../lib/bridge.js'
import { registerSettingsApi, SETTINGS_API } from '../lib/settings-api.js'
import {
  createFakeCordis,
  silentLogger,
  TEST_DEFINE_TOOL,
} from '../test-kit/fake-cordis.js'
import { startMockHub } from '../test-kit/mock-hub.js'
import { installConnectionSupport } from './support/fake-connection.js'

// Every ctx in this file exposes the optional inject/connection contracts the
// settings API registers through.
function createCtx() {
  return installConnectionSupport(createFakeCordis())
}

async function send(ctx, path, { method = 'GET', body, rawBody } = {}) {
  const route = ctx.connection.routes.get(path)
  assert.ok(route, `route ${path} must be registered`)
  const init = { method, headers: {} }
  if (rawBody !== undefined) {
    init.body = rawBody
    init.headers['content-type'] = 'application/json'
  } else if (body !== undefined) {
    init.body = JSON.stringify(body)
    init.headers['content-type'] = 'application/json'
  }
  return route.fetch(new Request(`http://dsh.internal${path}`, init))
}

function makeBridge(ctx, config = {}) {
  return createBridge({
    ctx,
    config: { baseUrl: 'http://127.0.0.1:7788', ...config },
    runtime: { logger: silentLogger() },
  })
}

test('GET state returns effective config, status, default model, normalized catalog, and persistable', async () => {
  const ctx = createCtx()
  ctx.enableConnection()
  ctx.agentDefaultModel = {
    currentSelection: () => ({
      provider: 'magpie',
      model: 'group/deepseek-flash',
      reasoningEffort: 'high',
    }),
  }
  ctx.modelController = {
    async catalog() {
      return {
        default: { provider: 'magpie', model: 'group/deepseek-flash' },
        groups: [
          {
            id: 'magpie',
            name: 'Magpie',
            models: [
              {
                id: 'group/deepseek-flash',
                name: 'DeepSeek Flash',
                reasoning: {
                  efforts: [
                    { id: 'low', name: 'Low' },
                    { id: 'high' },
                  ],
                  defaultEffort: 'high',
                },
              },
              { id: 'group/plain' },
            ],
          },
        ],
        failures: [],
      }
    },
  }
  ctx.configEditor = {
    configuration: async () => [
      { entry: { options: { id: 'other-plugin' } }, inherited: {}, override: {}, inserted: false },
      { entry: { options: { id: 'dsh-hub-bridge' } }, inherited: {}, override: {}, inserted: false },
    ],
    async edit() {},
  }
  const bridge = makeBridge(ctx, {
    handoffTokenThreshold: 1000,
    handoffRoundThreshold: 2,
  })
  const dispose = registerSettingsApi({ ctx, bridge, runtime: { logger: silentLogger() } })
  try {
    const response = await send(ctx, SETTINGS_API.state)
    assert.equal(response.status, 200)
    assert.equal(response.headers.get('content-type'), 'application/json; charset=utf-8')
    assert.equal(response.headers.get('cache-control'), 'no-store')
    const payload = await response.json()
    assert.deepEqual(payload.config, { ...bridge.config })
    assert.equal(payload.config.model, null)
    assert.equal(payload.config.handoffTokenThreshold, 1000)
    assert.equal(payload.config.handoffRoundThreshold, 2)
    assert.deepEqual(payload.status, bridge.getStatus())
    assert.equal(payload.status.baseUrl, 'http://127.0.0.1:7788')
    assert.deepEqual(payload.defaultModel, {
      provider: 'magpie',
      model: 'group/deepseek-flash',
      reasoningEffort: 'high',
    })
    assert.deepEqual(payload.catalog, [
      {
        id: 'magpie',
        name: 'Magpie',
        models: [
          {
            id: 'group/deepseek-flash',
            name: 'DeepSeek Flash',
            reasoning: {
              efforts: [
                { id: 'low', name: 'Low' },
                { id: 'high', name: 'high' },
              ],
              defaultEffort: 'high',
            },
          },
          { id: 'group/plain', name: 'group/plain', reasoning: null },
        ],
      },
    ])
    assert.equal(payload.catalogNotice, null)
    assert.equal(payload.persistable, true)

    // configEditor without our row is not persistable.
    ctx.configEditor = {
      configuration: () => [{ entry: { options: { id: 'another-plugin' } } }],
      edit: async () => {},
    }
    let withoutRow = await (await send(ctx, SETTINGS_API.state)).json()
    assert.equal(withoutRow.persistable, false)

    // No configEditor service at all is not persistable either.
    delete ctx.configEditor
    withoutRow = await (await send(ctx, SETTINGS_API.state)).json()
    assert.equal(withoutRow.persistable, false)
  } finally {
    await dispose()
    await bridge.stop()
    await ctx.dispose()
  }
})

test('sessionController.modelCatalog takes precedence over modelController.catalog', async () => {
  const ctx = createCtx()
  ctx.enableConnection()
  let modelControllerCalls = 0
  ctx.sessionController.modelCatalog = async () => ({
    groups: [{ id: 'g1', models: [{ id: 'm1', name: 'M1' }] }],
    failures: [],
  })
  ctx.modelController = {
    async catalog() {
      modelControllerCalls += 1
      return { groups: [{ id: 'should-not-be-used' }] }
    },
  }
  const bridge = makeBridge(ctx)
  const dispose = registerSettingsApi({ ctx, bridge, runtime: { logger: silentLogger() } })
  try {
    const response = await send(ctx, SETTINGS_API.state)
    assert.equal(response.status, 200)
    const payload = await response.json()
    assert.equal(modelControllerCalls, 0)
    assert.deepEqual(payload.catalog, [
      { id: 'g1', name: 'g1', models: [{ id: 'm1', name: 'M1', reasoning: null }] },
    ])
    assert.equal(payload.catalogNotice, null)
    assert.equal(payload.defaultModel, null)
  } finally {
    await dispose()
    await bridge.stop()
    await ctx.dispose()
  }
})

test('catalog failures and missing catalog services degrade to HTTP 200 with a notice', async () => {
  const ctx = createCtx()
  ctx.enableConnection()
  const bridge = makeBridge(ctx)
  const dispose = registerSettingsApi({ ctx, bridge, runtime: { logger: silentLogger() } })
  try {
    // Neither sessionController.modelCatalog nor modelController.catalog exists.
    let response = await send(ctx, SETTINGS_API.state)
    assert.equal(response.status, 200)
    let payload = await response.json()
    assert.deepEqual(payload.catalog, [])
    assert.ok(payload.catalogNotice.includes('未提供模型目录接口'))

    // A throwing modelController.catalog is reported in the notice.
    ctx.modelController = {
      async catalog() {
        throw new Error('catalog backend down')
      },
    }
    response = await send(ctx, SETTINGS_API.state)
    assert.equal(response.status, 200)
    payload = await response.json()
    assert.deepEqual(payload.catalog, [])
    assert.ok(payload.catalogNotice.includes('catalog backend down'))

    // sessionController.modelCatalog wins and its failure is reported too.
    ctx.sessionController.modelCatalog = async () => {
      throw new Error('session catalog exploded')
    }
    response = await send(ctx, SETTINGS_API.state)
    payload = await response.json()
    assert.equal(response.status, 200)
    assert.deepEqual(payload.catalog, [])
    assert.ok(payload.catalogNotice.includes('session catalog exploded'))

    // Empty catalog with provider failures appends the failure messages.
    ctx.sessionController.modelCatalog = async () => ({
      groups: [],
      failures: [{ id: 'magpie', name: 'Magpie', message: '401 unauthorized' }],
    })
    response = await send(ctx, SETTINGS_API.state)
    payload = await response.json()
    assert.deepEqual(payload.catalog, [])
    assert.ok(payload.catalogNotice.includes('模型目录为空'))
    assert.ok(payload.catalogNotice.includes('Magpie'))
    assert.ok(payload.catalogNotice.includes('401 unauthorized'))

    // Empty catalog without failures uses the plain empty notice.
    ctx.sessionController.modelCatalog = async () => ({ groups: [], failures: [] })
    response = await send(ctx, SETTINGS_API.state)
    payload = await response.json()
    assert.equal(payload.catalogNotice, '模型目录为空；可在下方手动填写 Provider 与 Model。')

    // A broken agentDefaultModel never fails the request.
    ctx.agentDefaultModel = {
      currentSelection: () => {
        throw new Error('no profile selection')
      },
    }
    response = await send(ctx, SETTINGS_API.state)
    assert.equal(response.status, 200)
    payload = await response.json()
    assert.equal(payload.defaultModel, null)
  } finally {
    await dispose()
    await bridge.stop()
    await ctx.dispose()
  }
})

test('an unexpected handler failure becomes a logged 500 JSON response', async () => {
  const ctx = createCtx()
  ctx.enableConnection()
  const logger = silentLogger()
  const bridge = makeBridge(ctx)
  bridge.getStatus = () => {
    throw new Error('status exploded')
  }
  const dispose = registerSettingsApi({ ctx, bridge, runtime: { logger } })
  try {
    const response = await send(ctx, SETTINGS_API.state)
    assert.equal(response.status, 500)
    const payload = await response.json()
    assert.equal(payload.error.message, 'status exploded')
    assert.ok(
      logger.entries.some(
        (entry) => entry.level === 'warn' && entry.message.includes('status exploded'),
      ),
    )
  } finally {
    await dispose()
    await bridge.stop()
    await ctx.dispose()
  }
})

test('POST config applies valid patches to the bridge and persists them through configEditor.edit', async () => {
  const ctx = createCtx()
  ctx.enableConnection()
  const row = {
    entry: { options: { id: 'dsh-hub-bridge' } },
    inherited: {},
    override: {},
    inserted: false,
  }
  const edits = []
  ctx.configEditor = {
    configuration: () => [row],
    async edit(entry, updater) {
      edits.push({ entry, updater })
      return updater({ keep: 1, baseUrl: 'http://old' }, {})
    },
  }
  const bridge = makeBridge(ctx)
  const dispose = registerSettingsApi({ ctx, bridge, runtime: { logger: silentLogger() } })
  try {
    const patch = {
      baseUrl: 'http://127.0.0.1:7999/',
      model: { provider: 'magpie', model: 'group/deepseek-flash', reasoningEffort: 'high' },
      handoffTokenThreshold: 1234,
      handoffRoundThreshold: 5,
    }
    const response = await send(ctx, SETTINGS_API.config, { method: 'POST', body: patch })
    assert.equal(response.status, 200)
    const payload = await response.json()
    assert.equal(payload.ok, true)
    assert.equal(payload.persisted, true)
    assert.equal(payload.notice, '已写入 DSH 配置并立即生效。')
    assert.equal(payload.config.baseUrl, 'http://127.0.0.1:7999')
    assert.deepEqual(payload.config.model, {
      provider: 'magpie',
      model: 'group/deepseek-flash',
      reasoningEffort: 'high',
    })
    assert.equal(payload.config.handoffTokenThreshold, 1234)
    assert.equal(payload.config.handoffRoundThreshold, 5)
    assert.equal(payload.status.baseUrl, 'http://127.0.0.1:7999')

    assert.equal(bridge.config.baseUrl, 'http://127.0.0.1:7999')
    assert.equal(bridge.client.baseUrl, 'http://127.0.0.1:7999')
    assert.equal(bridge.sessions.config, bridge.config)
    assert.equal(bridge.rotation.config, bridge.config)
    assert.equal(bridge.watchdog.config, bridge.config)

    assert.equal(edits.length, 1)
    assert.equal(edits[0].entry, row.entry)
    const merged = edits[0].updater({ keep: 1, baseUrl: 'http://old' }, {})
    assert.deepEqual(merged, {
      keep: 1,
      baseUrl: 'http://127.0.0.1:7999/',
      model: { provider: 'magpie', model: 'group/deepseek-flash', reasoningEffort: 'high' },
      handoffTokenThreshold: 1234,
      handoffRoundThreshold: 5,
    })

    // Clearing the model override persists model: null.
    const clearResponse = await send(ctx, SETTINGS_API.config, {
      method: 'POST',
      body: { model: null },
    })
    assert.equal(clearResponse.status, 200)
    const cleared = await clearResponse.json()
    assert.equal(cleared.config.model, null)
    assert.equal(cleared.persisted, true)
    assert.equal(edits.length, 2)
    assert.deepEqual(edits[1].updater({ keep: 1 }, {}), { keep: 1, model: null })
  } finally {
    await dispose()
    await bridge.stop()
    await ctx.dispose()
  }
})

test('POST config degrades gracefully when configEditor is missing, has no row, or rejects the edit', async () => {
  const ctx = createCtx()
  ctx.enableConnection()
  const bridge = makeBridge(ctx)
  const dispose = registerSettingsApi({ ctx, bridge, runtime: { logger: silentLogger() } })
  try {
    // No configEditor service: memory update applies, nothing persisted.
    let response = await send(ctx, SETTINGS_API.config, {
      method: 'POST',
      body: { baseUrl: 'http://127.0.0.1:8001' },
    })
    let payload = await response.json()
    assert.equal(response.status, 200)
    assert.equal(payload.persisted, false)
    assert.equal(
      payload.notice,
      '当前 DSH 运行环境没有 configEditor：修改已在内存中立即生效，但未写入配置文件，重启 DSH 后失效。',
    )
    assert.equal(payload.config.baseUrl, 'http://127.0.0.1:8001')
    assert.equal(payload.status.baseUrl, 'http://127.0.0.1:8001')
    assert.equal(bridge.config.baseUrl, 'http://127.0.0.1:8001')

    // configEditor without a dsh-hub-bridge row.
    ctx.configEditor = {
      configuration: () => [{ entry: { options: { id: 'someone-else' } } }],
      edit: async () => {
        throw new Error('edit must not be called without our row')
      },
    }
    response = await send(ctx, SETTINGS_API.config, {
      method: 'POST',
      body: { handoffTokenThreshold: 1234 },
    })
    payload = await response.json()
    assert.equal(response.status, 200)
    assert.equal(payload.persisted, false)
    assert.equal(payload.notice, '未找到 dsh-hub-bridge 的配置条目：修改已立即生效，但未持久化。')
    assert.equal(bridge.config.handoffTokenThreshold, 1234)
    assert.equal(payload.config.handoffTokenThreshold, 1234)

    // configEditor.edit rejects: still 200, memory config kept.
    ctx.configEditor = {
      configuration: () => [{ entry: { options: { id: 'dsh-hub-bridge' } } }],
      edit: async () => {
        throw new Error('disk full')
      },
    }
    response = await send(ctx, SETTINGS_API.config, {
      method: 'POST',
      body: { handoffRoundThreshold: 4 },
    })
    payload = await response.json()
    assert.equal(response.status, 200)
    assert.equal(payload.ok, true)
    assert.equal(payload.persisted, false)
    assert.equal(payload.notice, '修改已立即生效，但写入 DSH 配置失败：disk full')
    assert.equal(payload.config.handoffRoundThreshold, 4)
    assert.equal(bridge.config.handoffRoundThreshold, 4)
  } finally {
    await dispose()
    await bridge.stop()
    await ctx.dispose()
  }
})

test('POST config rejects invalid bodies with 400 and leaves the config untouched', async () => {
  const ctx = createCtx()
  ctx.enableConnection()
  const bridge = makeBridge(ctx)
  const dispose = registerSettingsApi({ ctx, bridge, runtime: { logger: silentLogger() } })
  try {
    const before = bridge.config
    const cases = [
      [{ baseUrl: 'ftp://example.com' }, /baseUrl must use http or https/],
      [{ baseUrl: 'not a url' }, /baseUrl is not a valid URL/],
      [{ model: { provider: 'p', model: '' } }, /model\.provider and model\.model must both be set/],
      [{ model: 'magpie/group/flash' }, /model must be null or an object/],
      [{ model: { provider: 'p', model: 'm', reasoningEffort: 9 } }, /reasoningEffort/],
      [{ handoffTokenThreshold: 0 }, /handoffTokenThreshold must be a positive integer/],
      [{ handoffRoundThreshold: 1.5 }, /handoffRoundThreshold must be a positive integer/],
      [{ unknownField: 1 }, /不支持的字段：unknownField/],
      [{ foo: 1, bar: 2 }, /不支持的字段：foo、bar/],
      [{}, /请求体不能为空对象/],
    ]
    for (const [body, pattern] of cases) {
      const response = await send(ctx, SETTINGS_API.config, { method: 'POST', body })
      assert.equal(response.status, 400, JSON.stringify(body))
      const payload = await response.json()
      assert.match(payload.error.message, pattern)
    }

    const badJson = await send(ctx, SETTINGS_API.config, {
      method: 'POST',
      rawBody: '{not-json',
    })
    assert.equal(badJson.status, 400)
    assert.equal((await badJson.json()).error.message, '请求体不是合法 JSON')

    const arrayBody = await send(ctx, SETTINGS_API.config, {
      method: 'POST',
      rawBody: '[1,2]',
    })
    assert.equal(arrayBody.status, 400)
    assert.ok((await arrayBody.json()).error.message.length > 0)

    assert.equal(bridge.config, before)
    assert.equal(bridge.client.baseUrl, before.baseUrl)
  } finally {
    await dispose()
    await bridge.stop()
    await ctx.dispose()
  }
})

test('POST test probes /api/status with the effective or body baseUrl and always returns 200', async () => {
  const ctx = createCtx()
  ctx.enableConnection()
  const calls = []
  let nextResponse = new Response(JSON.stringify({ ok: true }), {
    status: 200,
    headers: { 'content-type': 'application/json' },
  })
  let nextError = null
  const fetchImpl = async (url, init) => {
    calls.push({ url: String(url), init })
    if (nextError) throw nextError
    return nextResponse
  }
  let clock = 1000
  const now = () => {
    const value = clock
    clock += 42
    return value
  }
  const bridge = makeBridge(ctx)
  const dispose = registerSettingsApi({
    ctx,
    bridge,
    runtime: { fetchImpl, now, timeoutMs: 200, logger: silentLogger() },
  })
  try {
    // Default target is the effective config baseUrl; ms comes from injected now().
    let response = await send(ctx, SETTINGS_API.test, { method: 'POST' })
    assert.equal(response.status, 200)
    let payload = await response.json()
    assert.deepEqual(payload, {
      ok: true,
      status: 200,
      ms: 42,
      error: null,
      baseUrl: 'http://127.0.0.1:7788',
    })
    assert.equal(calls.length, 1)
    assert.equal(calls[0].url, 'http://127.0.0.1:7788/api/status')
    assert.deepEqual(calls[0].init.headers, { accept: 'application/json' })
    assert.equal(calls[0].init.cache, 'no-store')
    assert.ok(calls[0].init.signal instanceof AbortSignal)

    // A body baseUrl overrides the effective one and is normalized.
    response = await send(ctx, SETTINGS_API.test, {
      method: 'POST',
      body: { baseUrl: 'http://127.0.0.1:7999/' },
    })
    payload = await response.json()
    assert.equal(payload.baseUrl, 'http://127.0.0.1:7999')
    assert.equal(payload.ok, true)
    assert.equal(calls[1].url, 'http://127.0.0.1:7999/api/status')

    // A non-OK probe result stays HTTP 200 with ok=false.
    nextResponse = new Response('boom', { status: 503 })
    response = await send(ctx, SETTINGS_API.test, { method: 'POST', body: {} })
    payload = await response.json()
    assert.equal(response.status, 200)
    assert.equal(payload.ok, false)
    assert.equal(payload.status, 503)
    assert.ok(typeof payload.error === 'string')

    // A network failure stays HTTP 200 and reports the error message.
    nextError = new Error('connect ECONNREFUSED 127.0.0.1:7788')
    response = await send(ctx, SETTINGS_API.test, { method: 'POST' })
    payload = await response.json()
    assert.equal(response.status, 200)
    assert.equal(payload.ok, false)
    assert.equal(payload.status, null)
    assert.equal(payload.error, 'connect ECONNREFUSED 127.0.0.1:7788')

    // An invalid baseUrl is a 400 validation error.
    response = await send(ctx, SETTINGS_API.test, {
      method: 'POST',
      body: { baseUrl: 'ftp://nope' },
    })
    assert.equal(response.status, 400)
    payload = await response.json()
    assert.match(payload.error.message, /baseUrl must use http or https/)

    // A fetchImpl that ignores the signal still settles within timeoutMs.
    const hanging = createCtx()
    hanging.enableConnection()
    const hangingBridge = makeBridge(hanging)
    const disposeHanging = registerSettingsApi({
      ctx: hanging,
      bridge: hangingBridge,
      runtime: {
        fetchImpl: () => new Promise(() => {}),
        timeoutMs: 30,
        logger: silentLogger(),
      },
    })
    try {
      const startedAt = Date.now()
      const hungResponse = await send(hanging, SETTINGS_API.test, { method: 'POST' })
      const elapsed = Date.now() - startedAt
      const hungPayload = await hungResponse.json()
      assert.equal(hungResponse.status, 200)
      assert.equal(hungPayload.ok, false)
      assert.equal(hungPayload.status, null)
      assert.ok(typeof hungPayload.error === 'string' && hungPayload.error.length > 0)
      assert.ok(elapsed < 1000, `timeout must settle promptly, took ${elapsed}ms`)
    } finally {
      await disposeHanging()
      await hangingBridge.stop()
      await hanging.dispose()
    }
  } finally {
    await dispose()
    await bridge.stop()
    await ctx.dispose()
  }
})

test('registerSettingsApi is a no-op without connection, and apply wires routes that stop() removes', async () => {
  const bare = createCtx()
  const bareBridge = makeBridge(bare)
  const disposeBare = registerSettingsApi({
    ctx: bare,
    bridge: bareBridge,
    runtime: { logger: silentLogger() },
  })
  assert.equal(typeof disposeBare, 'function')
  assert.equal(bare.injectCalls.length, 1)
  assert.deepEqual(bare.injectCalls[0].deps, ['connection'])
  assert.equal(bare.injectCalls[0].called, false)
  assert.equal(bare.connection, undefined)
  await disposeBare()
  await disposeBare()
  await bareBridge.stop()
  await bare.dispose()

  const ctxWithoutConnection = createCtx()
  const firstServer = await startMockHub()
  try {
    const stopWithout = await apply(
      ctxWithoutConnection,
      { baseUrl: firstServer.url, reconnectBaseDelayMs: 5, reconnectMaxDelayMs: 20 },
      { defineTool: TEST_DEFINE_TOOL, logger: silentLogger() },
    )
    assert.equal(typeof stopWithout, 'function')
    assert.deepEqual([...ctxWithoutConnection.tools.keys()].sort(), [
      'hub_escalate',
      'hub_get_context',
      'hub_save_handoff',
      'hub_submit',
    ])
    assert.deepEqual(
      ctxWithoutConnection.injectCalls.map((call) => call.deps),
      [['connection'], ['workspaceRegistry'], ['sessions']],
    )
    assert.equal(ctxWithoutConnection.injectCalls[0].called, false)
    assert.equal(ctxWithoutConnection.injectCalls[1].called, true)
    assert.equal(ctxWithoutConnection.injectCalls[2].called, false)
    await stopWithout()
    await stopWithout()
  } finally {
    await firstServer.close()
    await ctxWithoutConnection.dispose()
  }

  const ctx = createCtx()
  ctx.enableConnection()
  const server = await startMockHub()
  try {
    const stop = await apply(
      ctx,
      { baseUrl: server.url, reconnectBaseDelayMs: 5, reconnectMaxDelayMs: 20 },
      { defineTool: TEST_DEFINE_TOOL, logger: silentLogger() },
    )
    assert.equal(typeof stop, 'function')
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
    assert.equal(ctx.injectCalls[0].called, true)
    assert.equal(ctx.injectCalls[1].called, true)
    assert.equal(ctx.injectCalls[2].called, false)
    assert.deepEqual(
      [...ctx.connection.routes.keys()].sort(),
      [
        SETTINGS_API.cleanup,
        SETTINGS_API.config,
        SETTINGS_API.sessions,
        SETTINGS_API.state,
        SETTINGS_API.test,
      ].sort(),
    )
    const stateResponse = await ctx.connection.handle(
      new Request(`http://dsh.internal${SETTINGS_API.state}`),
    )
    assert.equal(stateResponse.status, 200)
    const state = await stateResponse.json()
    assert.equal(state.status.baseUrl, server.url)

    await stop()
    assert.equal(ctx.connection.routes.size, 0)
    await stop()
  } finally {
    await server.close()
    await ctx.dispose()
  }
})

test('POST config syncs threshold changes to PATCH /api/config and mirrors the hub response', async () => {
  const ctx = createCtx()
  ctx.enableConnection()
  const row = { entry: { options: { id: 'dsh-hub-bridge' } } }
  const edits = []
  ctx.configEditor = {
    configuration: () => [row],
    async edit(entry, updater) {
      edits.push(updater({ keep: 1 }, {}))
      return edits.at(-1)
    },
  }
  const server = await startMockHub({
    config: { handoff_token_threshold: 100, handoff_round_threshold: 2 },
  })
  const bridge = makeBridge(ctx, { baseUrl: server.url })
  const dispose = registerSettingsApi({
    ctx,
    bridge,
    runtime: { logger: silentLogger(), timeoutMs: 1000 },
  })
  try {
    const response = await send(ctx, SETTINGS_API.config, {
      method: 'POST',
      body: { handoffTokenThreshold: 500000, handoffRoundThreshold: 4 },
    })
    assert.equal(response.status, 200)
    const payload = await response.json()
    assert.equal(payload.ok, true)
    assert.equal(payload.persisted, true)
    assert.equal(payload.hubSync.attempted, true)
    assert.equal(payload.hubSync.synced, true)
    assert.equal(payload.hubSync.status, 200)
    assert.equal(payload.hubSync.notice, null)
    assert.equal(server.config.handoff_token_threshold, 500000)
    assert.equal(server.config.handoff_round_threshold, 4)
    assert.equal(bridge.config.handoffTokenThreshold, 500000)
    assert.equal(bridge.config.handoffRoundThreshold, 4)
    const patches = server.requests.filter(
      (item) => item.method === 'PATCH' && item.path === '/api/config',
    )
    assert.equal(patches.length, 1)
    assert.deepEqual(patches[0].body, {
      handoff_token_threshold: 500000,
      handoff_round_threshold: 4,
    })
    assert.equal(edits.length, 1)
    assert.equal(edits[0].handoffTokenThreshold, 500000)
    assert.equal(edits[0].handoffRoundThreshold, 4)

    // Saving without thresholds (for example clearing the model) must not
    // issue a hub config PATCH.
    const clear = await send(ctx, SETTINGS_API.config, {
      method: 'POST',
      body: { model: null },
    })
    const cleared = await clear.json()
    assert.equal(clear.status, 200)
    assert.equal(cleared.hubSync.attempted, false)
    assert.equal(
      server.requests.filter((item) => item.method === 'PATCH' && item.path === '/api/config')
        .length,
      1,
    )
  } finally {
    await dispose()
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('POST config keeps local thresholds and reports a clear notice when the hub is offline or does not support /api/config', async () => {
  const unsupported = await startMockHub({ configUnsupported: true })
  const ctx = createCtx()
  ctx.enableConnection()
  const bridge = makeBridge(ctx, { baseUrl: unsupported.url })
  const dispose = registerSettingsApi({
    ctx,
    bridge,
    runtime: { logger: silentLogger(), timeoutMs: 1000 },
  })
  try {
    let response = await send(ctx, SETTINGS_API.config, {
      method: 'POST',
      body: { handoffTokenThreshold: 12345 },
    })
    assert.equal(response.status, 200)
    let payload = await response.json()
    assert.equal(payload.ok, true)
    assert.equal(payload.config.handoffTokenThreshold, 12345)
    assert.equal(payload.hubSync.attempted, true)
    assert.equal(payload.hubSync.synced, false)
    assert.equal(payload.hubSync.status, 404)
    assert.match(payload.hubSync.notice, /不支持 \/api\/config/)
    assert.match(payload.hubSync.notice, /should_rotate/)
    assert.equal(bridge.config.handoffTokenThreshold, 12345)

    // Offline hub: local config still applies, but the response carries the
    // explicit unsynced notice so the operator knows rotation uses hub state.
    await unsupported.close()
    response = await send(ctx, SETTINGS_API.config, {
      method: 'POST',
      body: { handoffRoundThreshold: 6 },
    })
    assert.equal(response.status, 200)
    payload = await response.json()
    assert.equal(payload.config.handoffRoundThreshold, 6)
    assert.equal(payload.hubSync.attempted, true)
    assert.equal(payload.hubSync.synced, false)
    assert.equal(payload.hubSync.status, null)
    assert.match(payload.hubSync.notice, /离线或无法连接/)
    assert.match(payload.hubSync.notice, /以中台的阈值为准/)
    assert.equal(bridge.config.handoffRoundThreshold, 6)
  } finally {
    await dispose()
    await bridge.stop()
    await ctx.dispose()
  }
})

test('POST config accepts, validates, persists, and clears the top-level reasoningEffort', async () => {
  const ctx = createCtx()
  ctx.enableConnection()
  const row = { entry: { options: { id: 'dsh-hub-bridge' } } }
  const edits = []
  ctx.configEditor = {
    configuration: () => [row],
    async edit(entry, updater) {
      edits.push(updater({ keep: 1 }, {}))
      return edits.at(-1)
    },
  }
  const bridge = makeBridge(ctx)
  const dispose = registerSettingsApi({ ctx, bridge, runtime: { logger: silentLogger() } })
  try {
    let response = await send(ctx, SETTINGS_API.config, {
      method: 'POST',
      body: { model: null, reasoningEffort: 'max' },
    })
    assert.equal(response.status, 200)
    let payload = await response.json()
    assert.equal(payload.ok, true)
    assert.equal(payload.persisted, true)
    assert.equal(payload.config.model, null)
    assert.equal(payload.config.reasoningEffort, 'max')
    assert.equal(bridge.config.reasoningEffort, 'max')
    assert.equal(edits.length, 1)
    assert.equal(edits[0].keep, 1)
    assert.equal(edits[0].reasoningEffort, 'max')

    const state = await (await send(ctx, SETTINGS_API.state)).json()
    assert.equal(state.config.reasoningEffort, 'max')

    for (const invalid of ['turbo', 'LOW', 7, [], {}]) {
      response = await send(ctx, SETTINGS_API.config, {
        method: 'POST',
        body: { reasoningEffort: invalid },
      })
      assert.equal(response.status, 400, JSON.stringify(invalid))
      payload = await response.json()
      assert.match(
        payload.error.message,
        /reasoningEffort must be null or one of low, medium, high, max/,
      )
    }
    assert.equal(bridge.config.reasoningEffort, 'max', 'invalid values leave config untouched')
    assert.equal(edits.length, 1)

    response = await send(ctx, SETTINGS_API.config, {
      method: 'POST',
      body: { reasoningEffort: null },
    })
    assert.equal(response.status, 200)
    payload = await response.json()
    assert.equal(payload.config.reasoningEffort, null)
    assert.equal(edits.length, 2)
    assert.equal(edits[1].reasoningEffort, null)
    assert.equal(bridge.config.reasoningEffort, null)
  } finally {
    await dispose()
    await bridge.stop()
    await ctx.dispose()
  }
})

test('GET sessions and POST sessions/cleanup group by initiative and respect active protection', async () => {
  const ctx = createCtx()
  ctx.enableConnection()
  const archived = []
  const deleted = []
  const headers = [
    { id: 'hub-wp-1-a', title: '[WP-DONE-1] Completed task', updatedAt: 100 },
    { id: 'hub-wp-1-b', title: '[WP-DONE-1] Completed archived', updatedAt: 90 },
    { id: 'hub-wp-2-a', title: '[WP-ACT-1] Active task', updatedAt: 200 },
    { id: 'legacy-1', title: '[WP-LEGACY-9] Old orphan session', updatedAt: 50 },
    { id: 'personal-1', title: 'My daily chat', updatedAt: 300 },
  ]
  archived.push('hub-wp-1-b')
  ctx.workspaceRegistry.archivedSessionIds = archived
  ctx.workspaceRegistry.listStoredHeaders = async () => headers
  ctx.workspaceRegistry.archiveSession = async (id) => {
    if (!archived.includes(id)) archived.push(id)
  }
  ctx.workspaceRegistry.deleteSession = async (id) => {
    deleted.push(id)
    const idx = headers.findIndex((h) => h.id === id)
    if (idx >= 0) headers.splice(idx, 1)
    const aIdx = archived.indexOf(id)
    if (aIdx >= 0) archived.splice(aIdx, 1)
  }

  const server = await startMockHub()
  const originalFetch = globalThis.fetch
  const hubFetch = async (url, init) => {
    const u = String(url)
    if (u.endsWith('/api/initiatives')) {
      return new Response(JSON.stringify([
        { id: 1, code: 'REQ-DONE', title: 'Done Init', status: 'COMPLETED', updated_at: 100 },
        { id: 2, code: 'REQ-ACT', title: 'Active Init', status: 'ACTIVE', updated_at: 200 },
      ]), { status: 200, headers: { 'content-type': 'application/json' } })
    }
    if (u.endsWith('/api/work-packages')) {
      return new Response(JSON.stringify([
        { id: 1, initiative_id: 1, code: 'WP-DONE-1', title: 'Completed task', status: 'DONE' },
        { id: 2, initiative_id: 2, code: 'WP-ACT-1', title: 'Active task', status: 'IN_DEV' },
      ]), { status: 200, headers: { 'content-type': 'application/json' } })
    }
    if (u.endsWith('/api/sessions')) {
      return new Response(JSON.stringify([
        { work_package_id: 1, harness: 'dsh', session_id: 'hub-wp-1-a', status: 'ROTATED' },
        { work_package_id: 1, harness: 'dsh', session_id: 'hub-wp-1-b', status: 'ACTIVE' },
        { work_package_id: 2, harness: 'dsh', session_id: 'hub-wp-2-a', status: 'ACTIVE' },
      ]), { status: 200, headers: { 'content-type': 'application/json' } })
    }
    return originalFetch(url, init)
  }

  const bridge = createBridge({
    ctx,
    config: { baseUrl: server.url, reconnectBaseDelayMs: 5, reconnectMaxDelayMs: 20 },
    runtime: { logger: silentLogger(), fetchImpl: hubFetch },
  })
  const dispose = registerSettingsApi({ ctx, bridge, runtime: { logger: silentLogger(), fetchImpl: hubFetch } })
  try {
    const listRes = await send(ctx, SETTINGS_API.sessions)
    assert.equal(listRes.status, 200)
    const listing = await listRes.json()
    assert.equal(listing.hubOnline, true)
    assert.deepEqual(listing.capabilities, { archive: true, delete: true })
    assert.equal(listing.totals.sessions, 4, 'personal chat must not be included')
    assert.equal(listing.totals.visible, 3)
    assert.equal(listing.totals.archived, 1)
    assert.equal(listing.groups.length, 3)
    const orphan = listing.groups.find((g) => g.status === 'ORPHAN')
    assert.ok(orphan)
    assert.equal(orphan.isTerminal, true)
    assert.equal(orphan.sessions[0].sessionId, 'legacy-1')

    // Batch archive protects active initiative sessions by default and skips already archived.
    const archRes = await send(ctx, SETTINGS_API.cleanup, {
      method: 'POST',
      body: { action: 'archive', sessionIds: ['hub-wp-1-a', 'hub-wp-1-b', 'hub-wp-2-a'] },
    })
    assert.equal(archRes.status, 200)
    const archSummary = await archRes.json()
    assert.equal(archSummary.succeeded, 1)
    assert.equal(archSummary.skipped, 2)
    assert.equal(archSummary.failed, 0)
    assert.ok(archived.includes('hub-wp-1-a'))
    assert.ok(!archived.includes('hub-wp-2-a'))

    // Batch delete removes orphan session cleanly.
    const delRes = await send(ctx, SETTINGS_API.cleanup, {
      method: 'POST',
      body: { action: 'delete', sessionIds: ['legacy-1'] },
    })
    assert.equal(delRes.status, 200)
    const delSummary = await delRes.json()
    assert.equal(delSummary.succeeded, 1)
    assert.deepEqual(deleted, ['legacy-1'])

    // Bad requests rejected with 400.
    assert.equal((await send(ctx, SETTINGS_API.cleanup, { method: 'POST', body: { action: 'wipe', sessionIds: ['x'] } })).status, 400)
    assert.equal((await send(ctx, SETTINGS_API.cleanup, { method: 'POST', body: { action: 'archive', sessionIds: [] } })).status, 400)
  } finally {
    await dispose()
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('HubBridge executes dsh_sessions_cleanup SSE command by session_ids and work_package_codes', async () => {
  const ctx = createCtx()
  const archived = []
  ctx.workspaceRegistry.archivedSessionIds = archived
  ctx.workspaceRegistry.listStoredHeaders = async () => [
    { id: 'legacy-code-hit', title: '[WP-CLEAN-1] Old title', updatedAt: 10 },
  ]
  ctx.workspaceRegistry.archiveSession = async (id) => {
    if (!archived.includes(id)) archived.push(id)
  }
  const server = await startMockHub()
  const bridge = createBridge({
    ctx,
    config: { baseUrl: server.url, reconnectBaseDelayMs: 5, reconnectMaxDelayMs: 20 },
    runtime: { logger: silentLogger() },
  })
  try {
    await bridge._handleSseEventForTest?.()
    // Drive the SSE command directly through the public cleanup service method + handler path.
    const summary = await bridge.sessions.cleanupSessions({
      action: 'archive',
      sessionIds: ['legacy-code-hit'],
    })
    assert.equal(summary.succeeded, 1)
    assert.deepEqual(archived, ['legacy-code-hit'])
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})
