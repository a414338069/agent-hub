import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import test from 'node:test'

import { apply, inject } from '../index.js'
import { createBridge } from '../lib/bridge.js'
import { normalizeConfig } from '../lib/config.js'
import { defineTool } from '../lib/define-tool.js'
import { createHubToolDefinitions, registerHubTools } from '../lib/tools.js'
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
  tempBranchFor,
  worktreePathFor,
} from '../test-kit/mock-hub.js'

function seedTimeline(server, partial) {
  const event = makeTimelineEvent(partial)
  event.id = server.nextEventId++
  server.timeline.push(event)
  return event
}

test('the package is a zero-dependency DSH host-only bundle and apply registers exactly four tools', async () => {
  const pkg = JSON.parse(await readFile(new URL('../package.json', import.meta.url), 'utf8'))
  assert.equal(pkg.name, 'dsh-hub-bridge')
  assert.equal(pkg.type, 'module')
  assert.equal(pkg.private, true)
  assert.equal(pkg.engines.dsh, '^0.4.0-alpha.1')
  assert.equal(pkg.dsh.bundle.patch, './cordis.patch.yml')
  assert.deepEqual(pkg.dsh.client, { platform: 'web', immediately: true })
  assert.equal(pkg.dependencies, undefined)
  assert.equal(pkg.peerDependencies, undefined)
  assert.deepEqual(pkg.exports, {
    '.': './index.js',
    './client': './client.js',
    './package.json': './package.json',
  })
  assert.ok(pkg.files.includes('client.js'))
  const patch = await readFile(new URL('../cordis.patch.yml', import.meta.url), 'utf8')
  assert.ok(patch.includes('id: dsh-hub-bridge'))
  assert.ok(patch.includes('name: dsh-hub-bridge'))
  assert.ok(patch.includes('baseUrl: http://127.0.0.1:7788'))
  assert.equal(normalizeConfig().baseUrl, 'http://127.0.0.1:7788')
  assert.deepEqual(inject, [
    'tools',
    'agents',
    'agentPresets',
    'sessionTitle',
    'tokenMeter',
    'sessionController',
  ])

  const server = await startMockHub()
  const ctx = createFakeCordis()
  let dispose
  try {
    dispose = await apply(
      ctx,
      { baseUrl: server.url, reconnectBaseDelayMs: 5, reconnectMaxDelayMs: 20 },
      { defineTool: TEST_DEFINE_TOOL, logger: silentLogger() },
    )
    assert.equal(typeof dispose, 'function')
    assert.deepEqual(
      [...ctx.tools.keys()].sort(),
      ['hub_escalate', 'hub_get_context', 'hub_save_handoff', 'hub_submit'],
    )
    assert.equal(ctx.toolDefs.length, 4)
    for (const definition of ctx.toolDefs) {
      assert.equal(typeof definition.description, 'string')
      assert.ok(definition.description.length > 20)
      assert.equal(typeof definition.parameters, 'object')
      assert.equal(definition.output.schema.type, 'object')
      assert.equal(typeof definition.output.render, 'function')
      assert.equal(typeof definition.execute, 'function')
      const rendered = definition.output.render({}, { ok: true })
      assert.deepEqual(rendered, [{ type: 'text', text: '{"ok":true}' }])
    }
  } finally {
    if (dispose) await dispose()
    else if (ctx.tools) await ctx.dispose()
    await server.close()
    await ctx.dispose()
  }
})

test('all four Host Tools auto-bind exec.agent.id, forward AbortSignal to every fetch, and invalidate a rotated session', async () => {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({ id: 1, code: 'WP-TOOLS', initiative_id: 1 })
  const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
  const ctx = createFakeCordis()
  const realFetch = globalThis.fetch.bind(globalThis)
  const fetchCalls = []
  const spyFetch = (url, init = {}) => {
    fetchCalls.push({
      url: String(url),
      method: String(init.method ?? 'GET').toUpperCase(),
      signal: init.signal,
      body: init.body,
    })
    return realFetch(url, init)
  }
  let uuidCounter = 0
  const dispose = await apply(
    ctx,
    {
      baseUrl: server.url,
      reconnectBaseDelayMs: 5,
      reconnectMaxDelayMs: 20,
      heartbeatIntervalMs: 1000,
    },
    {
      defineTool: TEST_DEFINE_TOOL,
      fetchImpl: spyFetch,
      logger: silentLogger(),
      randomUUID: () => `00000000-0000-4000-8000-${String(++uuidCounter).padStart(12, '0')}`,
    },
  )
  try {
    await waitFor(() => ctx.followups.length === 1)
    await waitFor(() => server.sseConnections.length === 1)
    const firstSessionId = ctx.followups[0].sessionId
    assert.equal(firstSessionId, 'hub-wp-1-00000000-0000-4000-8000-000000000001')
    const firstAgent = ctx.liveAgent(firstSessionId)
    const signal = new AbortController().signal

    // Feedback used by hub_get_context is present in the durable timeline.
    seedTimeline(server, {
      work_package_id: 1,
      event_type: 'review_rejected',
      payload: { comment: '请补充边界用例' },
    })
    seedTimeline(server, {
      work_package_id: 1,
      event_type: 'gate_failed',
      payload: { summary: 'dirty worktree' },
    })
    seedTimeline(server, {
      work_package_id: 1,
      event_type: 'merge_conflict',
      payload: { detail: 'conflict in shared.txt' },
    })

    const contextTool = ctx.tools.get('hub_get_context')
    let start = fetchCalls.length
    const context = await contextTool.execute({}, { agent: firstAgent, signal })
    assert.equal(context.work_package.id, 1)
    assert.equal(context.work_package.code, 'WP-TOOLS')
    assert.equal(context.blueprint.read_only, true)
    assert.equal(context.blueprint.version, 1)
    assert.equal(context.blueprint.locked, true)
    assert.ok(context.blueprint.markdown.includes('只读蓝图'))
    assert.equal(context.latest_handoff, null)
    const contextTypes = context.feedback.map((event) => event.event_type)
    assert.deepEqual(contextTypes, ['review_rejected', 'gate_failed', 'merge_conflict'])
    assert.equal(context.feedback[0].payload.comment, '请补充边界用例')
    let calls = fetchCalls.slice(start)
    assert.ok(calls.length >= 4)
    assert.ok(calls.every((call) => call.signal === signal), 'every hub_get_context fetch must forward exec.signal')
    assert.ok(calls.every((call) => !call.url.includes('/api/events')))

    const escalateTool = ctx.tools.get('hub_escalate')
    start = fetchCalls.length
    const blueprintDecision = await escalateTool.execute(
      {
        background: '蓝图没有覆盖异常分支',
        options: ['补充蓝图', '拆出一个新工作包'],
        architect_advice: '建议补充蓝图',
      },
      { agent: firstAgent, signal },
    )
    assert.equal(blueprintDecision.kind, 'BLUEPRINT_BOUNDARY')
    let escalation = server.requests.filter((item) => item.path.endsWith('/escalate')).at(-1)
    assert.deepEqual(escalation.body, {
      kind: 'blueprint_boundary',
      seat: 'lead',
      background: '蓝图没有覆盖异常分支',
      options: ['补充蓝图', '拆出一个新工作包'],
      architect_advice: '建议补充蓝图',
    })
    calls = fetchCalls.slice(start)
    assert.ok(calls.length >= 1 && calls.every((call) => call.signal === signal))

    start = fetchCalls.length
    const anomalyDecision = await escalateTool.execute(
      { kind: 'execution_anomaly', anomaly: 'blocked', detail: '等待外部审批' },
      { agent: firstAgent, signal },
    )
    assert.equal(anomalyDecision.kind, 'EXECUTION_ANOMALY')
    escalation = server.requests.filter((item) => item.path.endsWith('/escalate')).at(-1)
    assert.deepEqual(escalation.body, {
      kind: 'execution_anomaly',
      anomaly: 'blocked',
      detail: '等待外部审批',
    })
    calls = fetchCalls.slice(start)
    assert.ok(calls.length >= 1 && calls.every((call) => call.signal === signal))

    const submitTool = ctx.tools.get('hub_submit')
    start = fetchCalls.length
    const submitted = await submitTool.execute(
      { summary: 'Host Tool 交工' },
      { agent: firstAgent, signal },
    )
    assert.equal(submitted.outcome, 'passed')
    assert.equal(submitted.status, 'IN_REVIEW')
    assert.equal(submitted.evidence.clean, true)
    const submitRequest = server.requests.filter((item) => item.path.endsWith('/submit')).at(-1)
    assert.deepEqual(submitRequest.body, { summary: 'Host Tool 交工' })
    calls = fetchCalls.slice(start)
    assert.ok(calls.length >= 3, 'submit, usage update, and session should_rotate query')
    assert.ok(
      calls.every((call) => call.signal === signal),
      'post-submit waterline bookkeeping inside the tool must also forward exec.signal',
    )
    assert.ok(calls.some((call) => call.method === 'POST' && call.url.endsWith('/submit')))
    assert.ok(
      calls.some(
        (call) =>
          call.method === 'POST' &&
          call.url.endsWith('/sessions') &&
          JSON.parse(call.body).action === 'update_usage',
      ),
    )
    assert.equal(ctx.followups.length, 1)

    const handoffArgs = {
      progress_summary: '实现已经完成，等待下一轮',
      changed_files: ['src/feature.js', 'test/feature.test.js'],
      key_decisions: '保持零依赖',
      remaining_risks: '待审阅确认',
      next_actions: '按审阅意见收尾',
    }
    start = fetchCalls.length
    const handoff = await ctx.tools
      .get('hub_save_handoff')
      .execute(handoffArgs, { agent: firstAgent, signal })
    assert.equal(handoff.version, 1)
    assert.equal(handoff.source_session_id, firstSessionId)
    const handoffRequest = server.requests.filter((item) => item.path.endsWith('/handoffs')).at(-1)
    assert.deepEqual(handoffRequest.body, {
      ...handoffArgs,
      source_session_id: firstSessionId,
    })
    const handoffFetch = fetchCalls
      .slice(start)
      .find((call) => call.method === 'POST' && call.url.endsWith('/handoffs'))
    assert.equal(handoffFetch.signal, signal)
    await waitFor(
      () => server.sessionList(1).find((item) => item.session_id === firstSessionId)?.status === 'ROTATED',
    )

    // Return the package to IN_DEV. Its old session is ROTATED, so the next
    // round creates a successor with the saved handoff.
    server.findPackage(1).status = 'IN_DEV'
    server.emit({
      initiative_id: 1,
      work_package_id: 1,
      event_type: 'review_rejected',
      payload: { comment: '交班后的第一条审阅反馈' },
    })
    const successorFollowup = await waitFor(
      () => ctx.followups.find((item) => item.sessionId !== firstSessionId),
      { message: 'expected successor after handoff' },
    )
    const secondSessionId = successorFollowup.sessionId
    assert.notEqual(secondSessionId, firstSessionId)
    const secondAgent = ctx.liveAgent(secondSessionId)
    assert.match(successorFollowup.message.content[0].text, /实现已经完成，等待下一轮/)
    // The handoff continuation and the separately queued review_rejected
    // event may both target the successor. Wait for the feedback delivery to
    // settle before measuring the next tool's fetch slice.
    await waitFor(
      () =>
        ctx.followups.some(
          (item) =>
            item.sessionId === secondSessionId &&
            item.message.content[0].text.includes('交班后的第一条审阅反馈'),
        ),
      { message: 'expected review feedback to settle on the successor' },
    )
    await delay(20)

    const signal2 = new AbortController().signal
    start = fetchCalls.length
    const context2 = await contextTool.execute({}, { agent: secondAgent, signal: signal2 })
    assert.equal(context2.latest_handoff.version, 1)
    assert.equal(context2.latest_handoff.progress_summary, handoffArgs.progress_summary)
    assert.equal(context2.feedback.at(-1).event_type, 'review_rejected')
    assert.equal(
      context2.feedback.at(-1).payload.comment,
      '交班后的第一条审阅反馈',
    )
    calls = fetchCalls.slice(start)
    assert.ok(calls.length >= 4 && calls.every((call) => call.signal === signal2))

    // The rotated session is no longer strongly bound and cannot submit.
    const submitPostsBefore = server.requests.filter(
      (item) => item.method === 'POST' && item.path.endsWith('/submit'),
    ).length
    start = fetchCalls.length
    await assert.rejects(
      submitTool.execute({ summary: 'rotated session must not submit' }, { agent: firstAgent, signal }),
      /not bound to an active Agent Hub delivery session/,
    )
    assert.equal(
      server.requests.filter((item) => item.method === 'POST' && item.path.endsWith('/submit')).length,
      submitPostsBefore,
    )
    assert.equal(server.findPackage(1).status, 'IN_DEV')
    calls = fetchCalls.slice(start)
    assert.ok(calls.length >= 1 && calls.every((call) => call.signal === signal))

    // A tool call without exec.agent.id fails before making any HTTP request.
    start = fetchCalls.length
    await assert.rejects(
      contextTool.execute({}, { signal }),
      /hub_get_context failed: .*exec\.agent\.id/,
    )
    assert.equal(fetchCalls.length, start)
  } finally {
    await dispose()
    await server.close()
    await ctx.dispose()
  }
})

test('tools can reverse-look-up an active delivery session from the server when the in-memory map is empty', async () => {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({
    id: 5,
    code: 'WP-LOOKUP',
    initiative_id: 1,
    status: 'IN_DEV',
    worktree_path: worktreePathFor(initiative, { id: 5, code: 'WP-LOOKUP' }),
    branch_name: tempBranchFor(initiative, { id: 5, code: 'WP-LOOKUP' }),
  })
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [pkg],
    sessions: [
      {
        work_package_id: 5,
        seq: 1,
        harness: 'dsh',
        session_id: 'existing-active-session',
        seat: 'lead',
        status: 'ACTIVE',
        token_used: 123,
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
  registerHubTools({ ctx, bridge, defineTool: TEST_DEFINE_TOOL })
  try {
    const signal = new AbortController().signal
    const context = await ctx.tools
      .get('hub_get_context')
      .execute({}, { agent: { id: 'existing-active-session' }, signal })
    assert.equal(context.work_package.id, 5)
    assert.equal(context.work_package.code, 'WP-LOOKUP')
    await assert.rejects(
      ctx.tools.get('hub_submit').execute({ summary: 'unknown caller' }, { agent: { id: 'stranger' }, signal }),
      /not bound to an active Agent Hub delivery session/,
    )
    assert.equal(
      server.requests.filter((item) => item.method === 'POST' && item.path.endsWith('/submit')).length,
      0,
    )
    assert.equal(
      server.requests.filter((item) => item.path === '/api/work-packages/5/sessions').length >= 2,
      true,
    )
  } finally {
    await bridge.stop()
    await server.close()
    await ctx.dispose()
  }
})

test('local defineTool fallback compiles the parameter shorthand and validates required arguments', async () => {
  const definitions = createHubToolDefinitions({ bridge: {} })
  const submit = defineTool(definitions.find((item) => item.name === 'hub_submit'))
  assert.equal(submit.parameters.type, 'object')
  assert.deepEqual(submit.parameters.required, ['summary'])
  assert.deepEqual(submit.parameters.properties.summary, {
    type: 'string',
    description: 'Concise delivery summary for this submission.',
  })
  const handoff = defineTool(definitions.find((item) => item.name === 'hub_save_handoff'))
  assert.deepEqual(handoff.parameters.required, ['progress_summary', 'next_actions'])
  assert.deepEqual(handoff.parameters.properties.changed_files, {
    type: 'array',
    items: { type: 'string' },
    description: 'Files already changed or created in the worktree.',
  })
  const escalate = defineTool(definitions.find((item) => item.name === 'hub_escalate'))
  assert.deepEqual(escalate.parameters.properties.kind.enum, [
    'blueprint_boundary',
    'execution_anomaly',
    'high_risk',
  ])
  assert.equal(escalate.parameters.required, undefined)
  const context = defineTool(definitions.find((item) => item.name === 'hub_get_context'))
  assert.deepEqual(context.parameters, { type: 'object', properties: {} })

  await assert.rejects(
    () => submit.execute({}, {}),
    (error) =>
      error.code === 'INVALID_ARGS' &&
      error.message === 'invalid arguments: arguments.summary: required',
  )
})

test('apply without an injected defineTool still registers the four tools through the local fallback', async () => {
  const server = await startMockHub()
  const ctx = createFakeCordis()
  let dispose
  try {
    dispose = await apply(
      ctx,
      { baseUrl: server.url, reconnectBaseDelayMs: 5, reconnectMaxDelayMs: 20 },
      { logger: silentLogger() },
    )
    assert.equal(typeof dispose, 'function')
    assert.deepEqual([...ctx.tools.keys()].sort(), [
      'hub_escalate',
      'hub_get_context',
      'hub_save_handoff',
      'hub_submit',
    ])
    assert.deepEqual(ctx.tools.get('hub_submit').parameters.required, ['summary'])
    await assert.rejects(
      () => ctx.tools.get('hub_submit').execute({}, { agent: { id: 'nobody' } }),
      /invalid arguments: arguments\.summary: required/,
    )
  } finally {
    if (dispose) await dispose()
    await server.close()
    await ctx.dispose()
  }
})
