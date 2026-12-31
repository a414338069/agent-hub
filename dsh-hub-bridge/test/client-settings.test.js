import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import vm from 'node:vm'

import { createFakeReact } from './support/fake-react.js'

const clientSource = readFileSync(new URL('../client.js', import.meta.url), 'utf8')

function jsonResponse(body, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  })
}

function makeCatalog() {
  return [
    {
      id: 'deepseek',
      name: 'DeepSeek',
      models: [
        { id: 'deepseek-chat', name: 'DeepSeek Chat', reasoning: null },
        {
          id: 'deepseek-reasoner',
          name: 'DeepSeek Reasoner',
          reasoning: {
            efforts: [
              { id: 'low', name: '低' },
              { id: 'medium', name: '中' },
              { id: 'high', name: '高' },
            ],
            defaultEffort: 'medium',
          },
        },
        {
          id: 'vendor/model:v2',
          name: 'Tricky Model',
          reasoning: {
            efforts: [
              { id: 'fast', name: '快速' },
              { id: 'deep', name: '深度' },
            ],
            defaultEffort: 'deep',
          },
        },
      ],
    },
    {
      id: 'acme:prod',
      name: 'Acme Prod',
      models: [{ id: 'plain', name: 'Plain', reasoning: null }],
    },
  ]
}

function makeState(overrides = {}) {
  const baseUrl = overrides.config?.baseUrl ?? 'http://127.0.0.1:7788'
  const config = {
    baseUrl,
    model: null,
    handoffTokenThreshold: 400000,
    handoffRoundThreshold: 3,
    heartbeatIntervalMs: 30000,
    ...(overrides.config ?? {}),
  }
  const connection = {
    state: 'connected',
    lastError: null,
    lastConnectedAt: 1,
    lastDisconnectedAt: null,
    disconnects: 0,
    ...(overrides.status?.connection ?? {}),
  }
  const status = {
    started: true,
    stopped: false,
    baseUrl: config.baseUrl,
    ...(overrides.status ?? {}),
    connection,
  }
  return {
    config,
    status,
    defaultModel:
      overrides.defaultModel !== undefined
        ? overrides.defaultModel
        : { provider: 'deepseek', model: 'deepseek-chat', reasoningEffort: 'high' },
    catalog: overrides.catalog !== undefined ? overrides.catalog : makeCatalog(),
    catalogNotice: overrides.catalogNotice !== undefined ? overrides.catalogNotice : null,
    persistable: overrides.persistable !== undefined ? overrides.persistable : true,
  }
}

function loadClient(responses = [], options = {}) {
  const { React, mount } = createFakeReact()
  const registrations = []
  const requireCalls = []
  const fetchCalls = []
  const queue = [...responses]
  const fetchStub = async (url, init) => {
    if (url === 'api/dsh-hub-bridge/sessions' && !options.scriptSessions) {
      return jsonResponse({
        hubOnline: true,
        capabilities: { archive: true, delete: true },
        groups: [],
        totals: { groups: 0, sessions: 0, visible: 0, archived: 0 },
      })
    }
    fetchCalls.push({ url, init })
    if (queue.length === 0) throw new Error(`unexpected fetch: ${url}`)
    const entry = queue.shift()
    const result = typeof entry === 'function' ? entry(url, init) : entry
    if (result instanceof Error) throw result
    return await result
  }
  const context = {
    window: {
      __ModuleLoader__: {
        load(registration) {
          registrations.push(registration)
        },
      },
    },
    document: { baseURI: 'http://127.0.0.1:1/' },
    console,
    setTimeout,
    clearTimeout,
    AbortController,
    fetch: fetchStub,
  }
  const script = new vm.Script(clientSource, { filename: 'dsh-hub-bridge/client.js' })
  script.runInNewContext(context)
  assert.equal(registrations.length, 1, 'the bundle must register exactly one module')
  const registration = registrations[0]
  const requireStub = (specifier) => {
    requireCalls.push(specifier)
    if (specifier === 'react') return React
    throw new Error(`unexpected require: ${specifier}`)
  }
  const exports = registration.factory(requireStub)
  return { registration, exports, requireCalls, fetchCalls, mount, React }
}

function getComponent(exports) {
  const calls = []
  let injected
  let registered
  const dispose = () => {}
  const ctx = {
    slots: {
      inject(name, factory) {
        injected = { name, factory }
        return dispose
      },
      register(options, component) {
        registered = { options, component }
        return dispose
      },
    },
  }
  calls.push(exports.apply(ctx))
  assert.ok(injected, 'apply must call ctx.slots.inject')
  assert.equal(injected.name, 'settings.section')
  calls.push(injected.factory())
  assert.ok(registered, 'the slot factory must call ctx.slots.register')
  return { options: registered.options, component: registered.component, calls }
}

async function mountWithScript(responses) {
  const client = loadClient(responses)
  const { component } = getComponent(client.exports)
  const view = await client.mount(component, { close() {} })
  return { client, view, component }
}

function maybeControl(view, label) {
  return view.find((candidate) => candidate?.props?.['aria-label'] === label)
}

function control(view, label) {
  const node = maybeControl(view, label)
  assert.ok(node, `missing control: ${label}`)
  return node
}

function button(view, text) {
  const node = view.find(
    (candidate) => candidate?.type === 'button' && view.text(candidate) === text,
  )
  assert.ok(node, `missing button: ${text}`)
  return node
}

function assertText(view, expected) {
  const paragraphs = view.findAll(
    (candidate) => candidate?.type === 'p' && view.text(candidate) === expected,
  )
  assert.ok(
    paragraphs.length > 0,
    `missing text: ${expected}\nactual: ${view
      .findAll((candidate) => candidate?.type === 'p')
      .map((node) => view.text(node))
      .join(' | ')}`,
  )
}

test('client.js is a classic script that registers the settings section', () => {
  assert.doesNotThrow(() => new vm.Script(clientSource, { filename: 'client.js' }))
  const client = loadClient([])
  assert.equal(client.registration.id, 'dsh-hub-bridge')
  assert.deepEqual(client.requireCalls, ['react'])
  assert.deepEqual([...client.exports.inject], ['slots'])
  assert.equal(typeof client.exports.apply, 'function')
  if (client.exports.name !== undefined) {
    assert.equal(typeof client.exports.name, 'string')
  }
  assert.doesNotThrow(() => client.exports.apply({}))
  assert.doesNotThrow(() => client.exports.apply(undefined))

  const { options, component } = getComponent(client.exports)
  assert.equal(typeof component, 'function')
  assert.equal(typeof options.label, 'function')
  assert.deepEqual(
    { ...options, label: options.label() },
    {
      name: 'settings.section',
      id: 'agent-hub',
      order: 15,
      label: 'Agent Hub 桥接',
    },
  )
  assert.deepEqual(Object.keys(options).sort(), ['id', 'label', 'name', 'order'])
})

test('the bundle requires react and nothing else', async () => {
  const client = loadClient([jsonResponse(makeState())])
  const { component } = getComponent(client.exports)
  await client.mount(component, { close() {} })
  assert.deepEqual(client.requireCalls, ['react'])
  assert.equal(client.fetchCalls[0].url, 'api/dsh-hub-bridge/state')
  assert.equal(client.fetchCalls[0].init.method, 'GET')
})

test('default model option follows the global-default labels', async () => {
  const withEffort = await mountWithScript([
    jsonResponse(
      makeState({
        defaultModel: { provider: 'deepseek', model: 'deepseek-chat', reasoningEffort: 'high' },
      }),
    ),
  ])
  const select = control(withEffort.view, '交付席执行模型')
  const first = select.props.children.find((child) => child?.type === 'option')
  assert.equal(first.props.value, '')
  assert.equal(
    withEffort.view.text(first),
    '跟随 DSH 全局默认（当前：deepseek/deepseek-chat / high）',
  )

  const withoutEffort = await mountWithScript([
    jsonResponse(
      makeState({ defaultModel: { provider: 'deepseek', model: 'deepseek-chat' } }),
    ),
  ])
  const second = control(withoutEffort.view, '交付席执行模型').props.children.find(
    (child) => child?.type === 'option',
  )
  assert.equal(
    withoutEffort.view.text(second),
    '跟随 DSH 全局默认（当前：deepseek/deepseek-chat）',
  )

  const nullDefault = await mountWithScript([jsonResponse(makeState({ defaultModel: null }))])
  const third = control(nullDefault.view, '交付席执行模型').props.children.find(
    (child) => child?.type === 'option',
  )
  assert.equal(nullDefault.view.text(third), '跟随 DSH 全局默认（当前：未设置）')
})

test('catalog models render one optgroup per provider with unambiguous values', async () => {
  const { view } = await mountWithScript([
    jsonResponse(makeState({ catalogNotice: '目录已刷新' })),
  ])
  const select = control(view, '交付席执行模型')
  const groups = select.props.children.filter((child) => child?.type === 'optgroup')
  assert.deepEqual(
    groups.map((group) => group.props.label),
    ['DeepSeek', 'Acme Prod'],
  )
  assert.equal(groups[0].props.children.length, 3)
  assert.equal(groups[1].props.children.length, 1)
  const tricky = groups[0].props.children.find((option) => view.text(option) === 'Tricky Model')
  assert.ok(tricky)
  assert.equal(tricky.props.value, JSON.stringify(['deepseek', 'vendor/model:v2']))
  const plain = groups[1].props.children[0]
  assert.equal(plain.props.value, JSON.stringify(['acme:prod', 'plain']))
  assertText(view, '目录已刷新')
})

test('reasoning effort follows catalog metadata and keeps fallback options without efforts', async () => {
  const state = makeState({
    config: { model: { provider: 'deepseek', model: 'deepseek-reasoner' } },
  })
  const { view } = await mountWithScript([jsonResponse(state)])
  assert.equal(
    control(view, '交付席执行模型').props.value,
    JSON.stringify(['deepseek', 'deepseek-reasoner']),
  )
  const effortSelect = control(view, '思考深度')
  assert.equal(effortSelect.type, 'select')
  assert.deepEqual(
    effortSelect.props.children.map((option) => view.text(option)),
    ['低', '中', '高'],
  )
  assert.equal(effortSelect.props.value, 'medium')

  await view.change(control(view, '思考深度'), 'high')
  assert.equal(control(view, '思考深度').props.value, 'high')

  await view.change(
    control(view, '交付席执行模型'),
    JSON.stringify(['deepseek', 'deepseek-chat']),
  )
  const fallbackEffort = control(view, '思考深度')
  assert.equal(fallbackEffort.type, 'select')
  assert.equal(fallbackEffort.props.value, 'high')
  assert.deepEqual(
    fallbackEffort.props.children.map((option) => view.text(option)),
    ['默认', '低', '中', '高', '最高'],
  )
  assert.deepEqual(
    fallbackEffort.props.children.map((option) => option.props.value),
    ['', 'low', 'medium', 'high', 'max'],
  )

  await view.change(
    control(view, '交付席执行模型'),
    JSON.stringify(['deepseek', 'vendor/model:v2']),
  )
  const trickyEffort = control(view, '思考深度')
  assert.equal(trickyEffort.type, 'select')
  assert.equal(trickyEffort.props.value, 'deep')
  assert.deepEqual(
    trickyEffort.props.children.map((option) => view.text(option)),
    ['快速', '深度'],
  )
})

test('tricky model ids round-trip and configured effort is preserved on save', async () => {
  const state = makeState({
    config: {
      model: { provider: 'deepseek', model: 'vendor/model:v2', reasoningEffort: 'fast' },
    },
  })
  const client = loadClient([
    jsonResponse(state),
    jsonResponse({
      ok: true,
      config: state.config,
      status: state.status,
      persisted: true,
      notice: null,
    }),
    jsonResponse(state),
  ])
  const { component } = getComponent(client.exports)
  const view = await client.mount(component, {})
  assert.equal(
    control(view, '交付席执行模型').props.value,
    JSON.stringify(['deepseek', 'vendor/model:v2']),
  )
  assert.equal(control(view, '思考深度').props.value, 'fast')
  await view.click(button(view, '保存'))
  const body = JSON.parse(client.fetchCalls[1].init.body)
  assert.deepEqual(body.model, {
    provider: 'deepseek',
    model: 'vendor/model:v2',
    reasoningEffort: 'fast',
  })
  assert.equal(client.fetchCalls.length, 3)
})

test('a configured model missing from the catalog gets an extra option', async () => {
  const state = makeState({
    config: { model: { provider: 'old-provider', model: 'legacy/model:1' } },
  })
  const client = loadClient([
    jsonResponse(state),
    jsonResponse({
      ok: true,
      config: state.config,
      status: state.status,
      persisted: true,
      notice: null,
    }),
    jsonResponse(state),
  ])
  const { component } = getComponent(client.exports)
  const view = await client.mount(component, {})
  const encoded = JSON.stringify(['old-provider', 'legacy/model:1'])
  const select = control(view, '交付席执行模型')
  assert.equal(select.props.value, encoded)
  const stale = select.props.children.find((child) => child?.props?.value === encoded)
  assert.ok(stale)
  assert.equal(view.text(stale), 'old-provider/legacy/model:1')
  assert.equal(control(view, '思考深度').props.value, 'high')
  await view.click(button(view, '保存'))
  assert.deepEqual(JSON.parse(client.fetchCalls[1].init.body).model, {
    provider: 'old-provider',
    model: 'legacy/model:1',
    reasoningEffort: 'high',
  })
})

test('selecting the global-default option saves a null model', async () => {
  const state = makeState({
    config: { model: { provider: 'deepseek', model: 'deepseek-reasoner' } },
  })
  const client = loadClient([
    jsonResponse(state),
    jsonResponse({
      ok: true,
      config: state.config,
      status: state.status,
      persisted: true,
      notice: null,
    }),
    jsonResponse(state),
  ])
  const { component } = getComponent(client.exports)
  const view = await client.mount(component, {})
  await view.change(control(view, '交付席执行模型'), '')
  assert.equal(control(view, '交付席执行模型').props.value, '')
  assert.deepEqual(
    control(view, '思考深度').props.children.map((option) => view.text(option)),
    ['跟随默认', '低', '中', '高', '最高'],
  )
  assert.equal(control(view, '思考深度').props.value, '')
  await view.click(button(view, '保存'))
  const body = JSON.parse(client.fetchCalls[1].init.body)
  assert.deepEqual(Object.keys(body).sort(), [
    'baseUrl',
    'handoffRoundThreshold',
    'handoffTokenThreshold',
    'model',
    'reasoningEffort',
  ])
  assert.deepEqual(body, {
    baseUrl: 'http://127.0.0.1:7788',
    model: null,
    reasoningEffort: null,
    handoffTokenThreshold: 400000,
    handoffRoundThreshold: 3,
  })
})

test('empty catalog shows manual inputs, blocks half-filled model, and maps a full pair', async () => {
  const initial = makeState({ catalog: [], config: { model: null } })
  const updated = makeState({
    catalog: [],
    config: { model: { provider: 'my-provider', model: 'my/model:1', reasoningEffort: 'high' } },
  })
  const client = loadClient([
    jsonResponse(initial),
    jsonResponse({
      ok: true,
      config: updated.config,
      status: updated.status,
      persisted: true,
      notice: null,
    }),
    jsonResponse(updated),
  ])
  const { component } = getComponent(client.exports)
  const view = await client.mount(component, {})
  assert.equal(maybeControl(view, '交付席执行模型'), null)
  assert.ok(view.find((node) => node?.type === 'legend' && view.text(node) === '手动填写'))
  assert.equal(control(view, 'Provider').props.type, 'text')
  assert.equal(control(view, 'Model').props.type, 'text')
  assert.equal(control(view, '思考深度').props.type, 'text')

  await view.change(control(view, 'Provider'), '  my-provider  ')
  await view.click(button(view, '保存'))
  assert.equal(client.fetchCalls.length, 1, 'half-filled manual model must not POST')
  assertText(view, 'Provider 与 Model 需同时填写')

  await view.change(control(view, 'Model'), '  my/model:1  ')
  await view.change(control(view, '思考深度'), '  high  ')
  await view.click(button(view, '保存'))
  assert.equal(client.fetchCalls.length, 3)
  const body = JSON.parse(client.fetchCalls[1].init.body)
  assert.deepEqual(body.model, {
    provider: 'my-provider',
    model: 'my/model:1',
    reasoningEffort: 'high',
  })
  assertText(view, '已保存并立即生效。')
})

test('manual inputs with both fields empty save a null model', async () => {
  const state = makeState({
    catalog: [],
    config: { model: { provider: 'stale', model: 'stale-model' } },
  })
  const cleared = makeState({ catalog: [], config: { model: null } })
  const client = loadClient([
    jsonResponse(state),
    jsonResponse({
      ok: true,
      config: cleared.config,
      status: cleared.status,
      persisted: true,
      notice: null,
    }),
    jsonResponse(cleared),
  ])
  const { component } = getComponent(client.exports)
  const view = await client.mount(component, {})
  assert.equal(control(view, 'Provider').props.value, 'stale')
  assert.equal(control(view, 'Model').props.value, 'stale-model')
  await view.change(control(view, 'Provider'), '   ')
  await view.change(control(view, 'Model'), '   ')
  await view.click(button(view, '保存'))
  assert.equal(JSON.parse(client.fetchCalls[1].init.body).model, null)
})

test('invalid thresholds block the POST and show an inline error', async () => {
  const client = loadClient([jsonResponse(makeState())])
  const { component } = getComponent(client.exports)
  const view = await client.mount(component, {})

  for (const value of ['0', '-1', '1.5', 'abc']) {
    await view.change(control(view, 'Token 阈值'), value)
    await view.click(button(view, '保存'))
    assertText(view, '阈值必须是正整数')
    assert.equal(client.fetchCalls.length, 1, `Token 阈值=${value} must not POST`)
  }
  await view.change(control(view, 'Token 阈值'), '400000')
  for (const value of ['0', '2.5', 'xyz']) {
    await view.change(control(view, '轮数阈值'), value)
    await view.click(button(view, '保存'))
    assertText(view, '阈值必须是正整数')
    assert.equal(client.fetchCalls.length, 1, `轮数阈值=${value} must not POST`)
  }
})

test('test connection posts the trimmed baseUrl and renders all result forms', async () => {
  const state = makeState()
  const client = loadClient([
    jsonResponse(state),
    jsonResponse({
      ok: true,
      status: 200,
      ms: 12,
      error: null,
      baseUrl: 'http://127.0.0.1:7788',
    }),
    jsonResponse({
      ok: false,
      status: 503,
      ms: 8,
      error: 'unavailable',
      baseUrl: 'http://127.0.0.1:7788',
    }),
    jsonResponse({
      ok: false,
      status: null,
      ms: 5,
      error: 'connect ECONNREFUSED',
      baseUrl: 'http://127.0.0.1:7788',
    }),
    jsonResponse({ error: { message: 'baseUrl must use http or https' } }, 400),
  ])
  const { component } = getComponent(client.exports)
  const view = await client.mount(component, {})
  assertText(view, '桥接：已连接')
  await view.change(control(view, 'Agent Hub 服务地址'), '  http://127.0.0.1:7788  ')

  await view.click(button(view, '测试连接'))
  const first = client.fetchCalls[1]
  assert.equal(first.url, 'api/dsh-hub-bridge/test')
  assert.equal(first.init.method, 'POST')
  assert.deepEqual({ ...first.init.headers }, {
    accept: 'application/json',
    'content-type': 'application/json',
  })
  assert.deepEqual(JSON.parse(first.init.body), { baseUrl: 'http://127.0.0.1:7788' })
  assertText(view, '连接正常：HTTP 200 · 12 ms')

  await view.click(button(view, '测试连接'))
  assertText(view, '连接失败：HTTP 503 · 8 ms')

  await view.click(button(view, '测试连接'))
  assertText(view, '连接失败：connect ECONNREFUSED')

  await view.click(button(view, '测试连接'))
  assertText(view, '连接失败：baseUrl must use http or https')
  assert.equal(client.fetchCalls.length, 5)
})

test('bridge state line reflects connection state and last error', async () => {
  const cases = [
    [{ state: 'connected', lastError: null }, '桥接：已连接'],
    [{ state: 'connecting', lastError: null }, '桥接：连接中'],
    [{ state: 'disconnected', lastError: null }, '桥接：已断开'],
    [
      { state: 'disconnected', lastError: 'connection lost' },
      '桥接：已断开（最近错误：connection lost）',
    ],
  ]
  for (const [connection, expected] of cases) {
    const client = loadClient([jsonResponse(makeState({ status: { connection } }))])
    const { component } = getComponent(client.exports)
    const view = await client.mount(component, {})
    assertText(view, expected)
  }
})

test('save posts the exact payload, reports success, and re-fetches state', async () => {
  const initial = makeState({
    config: {
      baseUrl: 'http://127.0.0.1:7788',
      model: { provider: 'deepseek', model: 'deepseek-reasoner' },
      handoffTokenThreshold: 400000,
      handoffRoundThreshold: 3,
    },
  })
  const updated = makeState({
    config: {
      baseUrl: 'http://127.0.0.1:9000',
      model: null,
      handoffTokenThreshold: 500000,
      handoffRoundThreshold: 4,
    },
    defaultModel: { provider: 'deepseek', model: 'deepseek-chat' },
  })
  const client = loadClient([
    jsonResponse(initial),
    jsonResponse({
      ok: true,
      config: updated.config,
      status: updated.status,
      persisted: true,
      notice: null,
    }),
    jsonResponse(updated),
  ])
  const { component } = getComponent(client.exports)
  const view = await client.mount(component, {})
  await view.change(control(view, 'Agent Hub 服务地址'), '  http://127.0.0.1:9000  ')
  await view.change(control(view, 'Token 阈值'), '500000')
  await view.change(control(view, '轮数阈值'), '4')
  await view.change(control(view, '思考深度'), 'high')
  await view.click(button(view, '保存'))

  assert.equal(client.fetchCalls.length, 3)
  assert.equal(client.fetchCalls[0].url, 'api/dsh-hub-bridge/state')
  assert.equal(client.fetchCalls[1].url, 'api/dsh-hub-bridge/config')
  assert.equal(client.fetchCalls[1].init.method, 'POST')
  assert.equal(client.fetchCalls[2].url, 'api/dsh-hub-bridge/state')
  assert.equal(client.fetchCalls[2].init.method, 'GET')
  const body = JSON.parse(client.fetchCalls[1].init.body)
  assert.deepEqual(body, {
    baseUrl: 'http://127.0.0.1:9000',
    model: { provider: 'deepseek', model: 'deepseek-reasoner', reasoningEffort: 'high' },
    reasoningEffort: null,
    handoffTokenThreshold: 500000,
    handoffRoundThreshold: 4,
  })
  assert.deepEqual(Object.keys(body).sort(), [
    'baseUrl',
    'handoffRoundThreshold',
    'handoffTokenThreshold',
    'model',
    'reasoningEffort',
  ])
  assertText(view, '已保存并立即生效。')
  assert.equal(
    view.findAll((node) => node?.type === 'p' && view.text(node).startsWith('未持久化：')).length,
    0,
  )
  assert.equal(control(view, 'Agent Hub 服务地址').props.value, 'http://127.0.0.1:9000')
  assert.equal(control(view, 'Token 阈值').props.value, '500000')
  assert.equal(control(view, '轮数阈值').props.value, '4')
  const select = control(view, '交付席执行模型')
  assert.equal(select.props.value, '')
  const first = select.props.children.find((child) => child?.type === 'option')
  assert.equal(view.text(first), '跟随 DSH 全局默认（当前：deepseek/deepseek-chat）')
})

test('save shows the server notice with a persistence prefix when persisted is false', async () => {
  const state = makeState()
  const client = loadClient([
    jsonResponse(state),
    jsonResponse({
      ok: true,
      config: state.config,
      status: state.status,
      persisted: false,
      notice: '配置文件只读',
    }),
    jsonResponse(state),
  ])
  const { component } = getComponent(client.exports)
  const view = await client.mount(component, {})
  await view.click(button(view, '保存'))
  assertText(view, '已保存并立即生效。')
  assertText(view, '未持久化：配置文件只读')
  assert.equal(client.fetchCalls.length, 3)
})

test('save reports success when the hub threshold sync succeeds', async () => {
  const state = makeState()
  const client = loadClient([
    jsonResponse(state),
    jsonResponse({
      ok: true,
      config: state.config,
      status: state.status,
      persisted: true,
      notice: '已写入 DSH 配置并立即生效。',
      hubSync: { attempted: true, synced: true, status: 200, notice: null },
    }),
    jsonResponse(state),
  ])
  const { component } = getComponent(client.exports)
  const view = await client.mount(component, {})
  await view.click(button(view, '保存'))
  assertText(view, '已保存并立即生效；水位阈值已同步到中台。')
  assert.equal(
    view.findAll((node) => node?.type === 'p' && view.text(node).startsWith('中台')).length,
    0,
  )
})

test('save shows a clear warning notice when the hub threshold sync fails', async () => {
  const state = makeState()
  const hubNotice =
    '中台离线或无法连接，阈值未同步（connect ECONNREFUSED）：本地设置已保存，但水位轮转仍以中台的阈值为准；中台恢复后请重新保存。'
  const client = loadClient([
    jsonResponse(state),
    jsonResponse({
      ok: true,
      config: state.config,
      status: state.status,
      persisted: true,
      notice: '已写入 DSH 配置并立即生效。',
      hubSync: { attempted: true, synced: false, status: null, notice: hubNotice },
    }),
    jsonResponse(state),
  ])
  const { component } = getComponent(client.exports)
  const view = await client.mount(component, {})
  await view.click(button(view, '保存'))
  assertText(view, '已保存并立即生效。')
  assertText(view, hubNotice)
  const toast = view.find((node) => node?.props?.className === 'ahb-toast')
  assert.ok(toast)
  assert.equal(toast.props['data-kind'], 'warn')
})

test('save failure shows the server error and does not re-fetch state', async () => {
  const client = loadClient([
    jsonResponse(makeState()),
    jsonResponse({ error: { message: 'baseUrl must use http or https' } }, 400),
  ])
  const { component } = getComponent(client.exports)
  const view = await client.mount(component, {})
  await view.change(control(view, 'Agent Hub 服务地址'), 'not a url')
  await view.click(button(view, '保存'))
  assertText(view, '保存失败：baseUrl must use http or https')
  assert.equal(client.fetchCalls.length, 2)
  assert.notEqual(maybeControl(view, '交付席执行模型'), null)
})

test('state load failure renders an error with a working retry', async () => {
  const client = loadClient([
    jsonResponse({ error: { message: 'bridge offline' } }, 503),
    jsonResponse(makeState()),
  ])
  const { component } = getComponent(client.exports)
  const view = await client.mount(component, {})
  assertText(view, '读取失败：bridge offline')
  assert.equal(maybeControl(view, '交付席执行模型'), null)
  await view.click(button(view, '重试'))
  assert.equal(client.fetchCalls.length, 2)
  assert.notEqual(maybeControl(view, '交付席执行模型'), null)
  assert.equal(control(view, 'Token 阈值').props.value, '400000')
})

test('shows a loading message until the initial state request settles', async () => {
  let resolveResponse
  const pending = new Promise((resolve) => {
    resolveResponse = resolve
  })
  const client = loadClient([() => pending])
  const { component } = getComponent(client.exports)
  const view = await client.mount(component, {})
  assertText(view, '正在读取桥接配置…')
  resolveResponse(jsonResponse(makeState()))
  await view.flush()
  assert.notEqual(maybeControl(view, '交付席执行模型'), null)
})

test('global-default mode keeps reasoning effort visible with follow-default and low/medium/high/max override', async () => {
  const initial = makeState({ config: { model: null, reasoningEffort: 'max' } })
  const cleared = makeState({ config: { model: null, reasoningEffort: null } })
  const client = loadClient([
    jsonResponse(initial),
    jsonResponse({
      ok: true,
      config: cleared.config,
      status: cleared.status,
      persisted: true,
      notice: null,
    }),
    jsonResponse(cleared),
  ])
  const { component } = getComponent(client.exports)
  const view = await client.mount(component, {})
  const effort = control(view, '思考深度')
  assert.equal(effort.type, 'select')
  assert.deepEqual(
    effort.props.children.map((option) => option.props.value),
    ['', 'low', 'medium', 'high', 'max'],
  )
  assert.deepEqual(
    effort.props.children.map((option) => view.text(option)),
    ['跟随默认', '低', '中', '高', '最高'],
  )
  assert.equal(effort.props.value, 'max')
  await view.change(effort, '')
  await view.click(button(view, '保存'))
  const body = JSON.parse(client.fetchCalls[1].init.body)
  assert.equal(body.model, null)
  assert.equal(body.reasoningEffort, null)
  assert.equal(control(view, '思考深度').props.value, '')

  const highInitial = makeState({ config: { model: null, reasoningEffort: null } })
  const highSaved = makeState({ config: { model: null, reasoningEffort: 'high' } })
  const second = loadClient([
    jsonResponse(highInitial),
    jsonResponse({
      ok: true,
      config: highSaved.config,
      status: highSaved.status,
      persisted: true,
      notice: null,
    }),
    jsonResponse(highSaved),
  ])
  const secondView = await second.mount(getComponent(second.exports).component, {})
  await secondView.change(control(secondView, '思考深度'), 'high')
  await secondView.click(button(secondView, '保存'))
  const secondBody = JSON.parse(second.fetchCalls[1].init.body)
  assert.equal(secondBody.model, null)
  assert.equal(secondBody.reasoningEffort, 'high')
})

test('specific model without catalog efforts keeps fallback options and saves the chosen effort', async () => {
  const initial = makeState({ config: { model: null, reasoningEffort: 'max' } })
  const updated = makeState({
    config: {
      model: { provider: 'deepseek', model: 'deepseek-chat', reasoningEffort: 'max' },
      reasoningEffort: null,
    },
  })
  const client = loadClient([
    jsonResponse(initial),
    jsonResponse({
      ok: true,
      config: updated.config,
      status: updated.status,
      persisted: true,
      notice: null,
    }),
    jsonResponse(updated),
  ])
  const { component } = getComponent(client.exports)
  const view = await client.mount(component, {})
  await view.change(
    control(view, '交付席执行模型'),
    JSON.stringify(['deepseek', 'deepseek-chat']),
  )
  const effort = control(view, '思考深度')
  assert.equal(effort.type, 'select')
  assert.equal(effort.props.value, 'high')
  assert.deepEqual(
    effort.props.children.map((option) => option.props.value),
    ['', 'low', 'medium', 'high', 'max'],
  )
  await view.change(effort, 'max')
  assert.equal(control(view, '思考深度').props.value, 'max')
  await view.click(button(view, '保存'))
  const body = JSON.parse(client.fetchCalls[1].init.body)
  assert.deepEqual(body.model, {
    provider: 'deepseek',
    model: 'deepseek-chat',
    reasoningEffort: 'max',
  })
  assert.equal(body.reasoningEffort, null)
})

test('switching to catalog models without defaultEffort prefers high, then medium, then the first effort', async () => {
  const catalog = [
    {
      id: 'deepseek',
      name: 'DeepSeek',
      models: [
        {
          id: 'high-available',
          name: 'High Available',
          reasoning: { efforts: [{ id: 'low', name: '低' }, { id: 'high', name: '高' }] },
        },
        {
          id: 'medium-only',
          name: 'Medium Only',
          reasoning: { efforts: [{ id: 'low', name: '低' }, { id: 'medium', name: '中' }] },
        },
        {
          id: 'low-only',
          name: 'Low Only',
          reasoning: { efforts: [{ id: 'low', name: '低' }] },
        },
        {
          id: 'explicit-default',
          name: 'Explicit Default',
          reasoning: {
            efforts: [{ id: 'low', name: '低' }, { id: 'high', name: '高' }],
            defaultEffort: 'low',
          },
        },
      ],
    },
  ]
  const { view } = await mountWithScript([
    jsonResponse(makeState({ catalog, config: { model: null, reasoningEffort: null } })),
  ])
  for (const [modelId, expected] of [
    ['high-available', 'high'],
    ['medium-only', 'medium'],
    ['low-only', 'low'],
    ['explicit-default', 'low'],
  ]) {
    await view.change(
      control(view, '交付席执行模型'),
      JSON.stringify(['deepseek', modelId]),
    )
    assert.equal(control(view, '思考深度').props.value, expected, modelId)
  }
})
