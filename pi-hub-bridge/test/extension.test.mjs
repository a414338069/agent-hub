import test from 'node:test'
import assert from 'node:assert/strict'
import piHubBridge from '../index.js'
import { UNATTENDED_SYSTEM_PROMPT } from '../lib/messages.js'
import {
  makeHandoff,
  makeInitiative,
  makeTimelineEvent,
  makeWorkPackage,
  startMockHub,
} from './support/mock-hub.mjs'

function silentLogger() {
  return { debug() {}, warn() {}, error() {}, log() {} }
}

function createFakePi() {
  const tools = new Map()
  const commands = new Map()
  const handlers = new Map()
  const pi = {
    registerTool(definition) {
      tools.set(definition.name, definition)
    },
    registerCommand(name, definition) {
      commands.set(name, definition)
    },
    on(name, handler) {
      const list = handlers.get(name) ?? []
      list.push(handler)
      handlers.set(name, list)
      return () => {}
    },
  }
  return { pi, tools, commands, handlers }
}

function makeCtx({ sessionId = 'pi-session-1', onShutdown } = {}) {
  const notifications = []
  const ctx = {
    mode: 'rpc',
    hasUI: true,
    cwd: '/tmp/worktree',
    model: { provider: 'fallback', id: 'fallback-model' },
    sessionManager: {
      getSessionId: () => sessionId,
      getSessionFile: () => null,
    },
    ui: {
      notify(text, type) {
        notifications.push({ text, type })
      },
    },
    signal: undefined,
    shutdown() {
      ctx.shutdownCalled = true
      onShutdown?.()
    },
  }
  ctx.notifications = notifications
  return ctx
}

test('ordinary interactive session is silent: only /hub is registered and queries status on demand', async () => {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({ id: 1, initiative_id: 1 })
  const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
  try {
    const { pi, tools, commands, handlers } = createFakePi()
    piHubBridge(pi, {
      env: { AGENT_HUB_BASE_URL: server.url },
      logger: silentLogger(),
    })
    assert.equal(tools.size, 0, 'no hub tools in an ordinary session')
    assert.equal(handlers.size, 0, 'no lifecycle hooks in an ordinary session')
    assert.deepEqual([...commands.keys()], ['hub'])
    assert.equal(server.requests.length, 0, 'loading must not perform network calls')

    const ctx = makeCtx()
    await commands.get('hub').handler('', ctx)
    assert.equal(ctx.notifications.length, 1)
    assert.match(ctx.notifications[0].text, /Agent Hub/)
    assert.match(ctx.notifications[0].text, /工作包总数：1/)
    assert.ok(server.requests.some((item) => item.method === 'GET' && item.path === '/api/status'))
    assert.equal(server.requests.some((item) => item.method === 'POST'), false)
  } finally {
    await server.close()
  }
})

test('managed mode registers four bound tools, injects constraints, and ignores forged ids', async () => {
  const initiative = makeInitiative({
    id: 1,
    code: 'REQ-PI',
    blueprint_markdown: '# 只读蓝图\n\n- 验收 pi-hub-bridge。\n',
  })
  const pkg = makeWorkPackage({
    id: 5,
    code: 'WP-PI-005',
    initiative_id: 1,
    status: 'IN_DEV',
    claimed_harness: 'pi_agent',
  })
  const handoff = makeHandoff({
    work_package_id: 5,
    source_session_id: 'previous',
    progress_summary: '已有进度',
  })
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [pkg],
    handoffs: [handoff],
    events: [
      makeTimelineEvent({
        id: 1,
        work_package_id: 5,
        event_type: 'review_rejected',
        payload: { comment: '请修复边界' },
      }),
    ],
  })
  try {
    const { pi, tools, commands, handlers } = createFakePi()
    piHubBridge(pi, {
      env: {
        AGENT_HUB_WORK_PACKAGE_ID: '5',
        AGENT_HUB_INITIATIVE_ID: '1',
        AGENT_HUB_SESSION_ID: 'pi-session-5',
        AGENT_HUB_BASE_URL: server.url,
      },
      logger: silentLogger(),
    })
    assert.deepEqual([...tools.keys()].sort(), [
      'hub_escalate',
      'hub_get_context',
      'hub_save_handoff',
      'hub_submit',
    ])
    assert.deepEqual([...commands.keys()], ['hub'])
    assert.deepEqual([...handlers.keys()].sort(), [
      'before_agent_start',
      'session_shutdown',
      'turn_end',
    ])

    for (const [name, definition] of tools) {
      assert.equal(definition.parameters.type, 'object', `${name} parameters`)
      assert.equal(definition.parameters.additionalProperties, false, `${name} rejects extra ids`)
      for (const forbidden of ['work_package_id', 'session_id', 'source_session_id', 'id']) {
        assert.equal(
          Object.hasOwn(definition.parameters.properties, forbidden),
          false,
          `${name} must not expose ${forbidden}`,
        )
      }
    }
    assert.deepEqual(tools.get('hub_submit').parameters.required, ['summary'])

    const ctx = makeCtx({ sessionId: 'pi-session-5' })
    const context = await tools.get('hub_get_context').execute(
      'call-1',
      { work_package_id: 999, session_id: 'forged' },
      undefined,
      undefined,
      ctx,
    )
    assert.equal(context.details.work_package.id, 5)
    assert.equal(context.details.blueprint.read_only, true)
    assert.equal(context.details.blueprint.initiative_code, 'REQ-PI')
    assert.match(context.details.blueprint.markdown, /只读蓝图/)
    assert.equal(context.details.latest_handoff.version, 1)
    assert.equal(context.details.feedback[0].event_type, 'review_rejected')
    assert.equal(
      server.requests.some((item) => item.path.includes('999') || item.path.includes('forged')),
      false,
      'forged ids are never used in requests',
    )

    const injection = await handlers.get('before_agent_start')[0]({ systemPrompt: 'BASE PROMPT' })
    assert.ok(injection.systemPrompt.startsWith('BASE PROMPT\n\n'))
    assert.ok(injection.systemPrompt.includes(UNATTENDED_SYSTEM_PROMPT))
    assert.equal(
      await handlers.get('before_agent_start')[0]({ systemPrompt: injection.systemPrompt }),
      undefined,
      'constraints are injected once',
    )

    const decision = await tools.get('hub_escalate').execute(
      'call-2',
      {
        work_package_id: 999,
        kind: 'blueprint_boundary',
        background: '蓝图缺口',
        options: ['A', 'B'],
        architect_advice: '选 B',
      },
      undefined,
      undefined,
      ctx,
    )
    assert.equal(decision.details.kind, 'BLUEPRINT_BOUNDARY')
    const escalateRequest = server.requests.find(
      (item) => item.method === 'POST' && item.path === '/api/work-packages/5/escalate',
    )
    assert.ok(escalateRequest, 'escalation must target the bound work package')
    assert.deepEqual(escalateRequest.body, {
      kind: 'blueprint_boundary',
      seat: 'lead',
      background: '蓝图缺口',
      options: ['A', 'B'],
      architect_advice: '选 B',
    })

    await commands.get('hub').handler('', ctx)
    assert.match(ctx.notifications.at(-1).text, /WP-PI-005/)
  } finally {
    await server.close()
  }
})

test('hub_submit and hub_save_handoff use bound ids and handoff requests graceful shutdown', async () => {
  const initiative = makeInitiative({ id: 1 })
  const submitPkg = makeWorkPackage({
    id: 7,
    code: 'WP-SUBMIT',
    initiative_id: 1,
    status: 'IN_DEV',
    claimed_harness: 'pi_agent',
  })
  const handoffPkg = makeWorkPackage({
    id: 8,
    code: 'WP-HANDOFF',
    initiative_id: 1,
    status: 'IN_DEV',
    claimed_harness: 'pi_agent',
  })
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [submitPkg, handoffPkg],
    sessions: [
      {
        work_package_id: 8,
        seq: 1,
        harness: 'pi',
        session_id: 'pi-session-8',
        seat: 'lead',
        status: 'ACTIVE',
        token_used: 0,
        rounds_in_session: 0,
        started_at: Date.now(),
        ended_at: null,
      },
    ],
  })
  try {
    const submitPi = createFakePi()
    piHubBridge(submitPi.pi, {
      env: {
        AGENT_HUB_WORK_PACKAGE_ID: '7',
        AGENT_HUB_INITIATIVE_ID: '1',
        AGENT_HUB_SESSION_ID: 'pi-session-7',
        AGENT_HUB_BASE_URL: server.url,
      },
      logger: silentLogger(),
    })
    const ctx7 = makeCtx({ sessionId: 'pi-session-7' })
    const submitted = await submitPi.tools.get('hub_submit').execute(
      'call-1',
      { summary: '实现完成并跑过测试', work_package_id: 8 },
      undefined,
      undefined,
      ctx7,
    )
    assert.equal(submitted.details.outcome, 'passed')
    assert.equal(submitted.details.status, 'IN_REVIEW')
    const submitRequest = server.requests.find(
      (item) => item.method === 'POST' && item.path === '/api/work-packages/7/submit',
    )
    assert.deepEqual(submitRequest.body, { summary: '实现完成并跑过测试' })
    assert.equal(server.findPackage(7).status, 'IN_REVIEW')

    const handoffPi = createFakePi()
    piHubBridge(handoffPi.pi, {
      env: {
        AGENT_HUB_WORK_PACKAGE_ID: '8',
        AGENT_HUB_INITIATIVE_ID: '1',
        AGENT_HUB_SESSION_ID: 'pi-session-8',
        AGENT_HUB_BASE_URL: server.url,
      },
      logger: silentLogger(),
    })
    const ctx8 = makeCtx({ sessionId: 'pi-session-8' })
    const saved = await handoffPi.tools.get('hub_save_handoff').execute(
      'call-2',
      {
        source_session_id: 'forged-session',
        progress_summary: '完成一半',
        changed_files: ['pi-hub-bridge/index.js'],
        key_decisions: '保持零依赖',
        remaining_risks: '待补测试',
        next_actions: '补测试并提交',
      },
      undefined,
      undefined,
      ctx8,
    )
    assert.equal(saved.details.source_session_id, 'pi-session-8')
    assert.equal(saved.details.progress_summary, '完成一半')
    assert.equal(ctx8.shutdownCalled, true)
    const sessions = server.sessionList(8)
    assert.equal(sessions[0].status, 'ROTATED')
    const handoffRequest = server.requests.find(
      (item) => item.method === 'POST' && item.path === '/api/work-packages/8/handoffs',
    )
    assert.equal(handoffRequest.body.source_session_id, 'pi-session-8')
    assert.deepEqual(handoffRequest.body.changed_files, ['pi-hub-bridge/index.js'])
  } finally {
    await server.close()
  }
})

test('turn_end folds exact four-bucket usage per model and replays as idempotent upsert', async () => {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({
    id: 9,
    code: 'WP-USAGE',
    initiative_id: 1,
    status: 'IN_DEV',
    claimed_harness: 'pi_agent',
  })
  const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
  try {
    const { pi, handlers } = createFakePi()
    piHubBridge(pi, {
      env: {
        AGENT_HUB_WORK_PACKAGE_ID: '9',
        AGENT_HUB_SESSION_ID: 'pi-session-9',
        AGENT_HUB_BASE_URL: server.url,
      },
      logger: silentLogger(),
    })
    const turnEnd = handlers.get('turn_end')[0]
    const ctx = makeCtx({ sessionId: 'pi-session-9' })
    const message = (timestamp, usage) => ({
      role: 'assistant',
      provider: 'acme',
      model: 'm1',
      timestamp,
      usage,
    })
    await turnEnd(
      {
        turnIndex: 1,
        message: message(100, {
          input: 10,
          output: 3,
          reasoning: 2,
          cacheRead: 5,
          cacheWrite: 2,
          totalTokens: 22,
        }),
      },
      ctx,
    )
    await turnEnd(
      {
        turnIndex: 2,
        message: message(200, { input: 7, output: 1, cacheRead: 0, cacheWrite: 4 }),
      },
      ctx,
    )
    assert.deepEqual(await turnEnd({ message: { role: 'user' } }, ctx), undefined)
    // Replay of the same turn must replace, not double count.
    await turnEnd(
      {
        turnIndex: 2,
        message: message(200, { input: 7, output: 1, cacheRead: 0, cacheWrite: 4 }),
      },
      ctx,
    )
    assert.equal(server.usageRows.size, 1)
    const [row] = [...server.usageRows.values()]
    assert.equal(row.initiative_id, 1)
    assert.equal(row.work_package_id, 9)
    assert.equal(row.seat, 'lead')
    assert.equal(row.session_id, 'pi-session-9')
    assert.equal(row.harness, 'pi_agent')
    assert.equal(row.model, 'acme/m1')
    assert.equal(row.input_tokens, 17)
    assert.equal(row.output_tokens, 4)
    assert.equal(row.reasoning_tokens, undefined, 'reasoning is already inside output')
    assert.equal(row.cache_read_tokens, 5)
    assert.equal(row.cache_write_tokens, 6)
    assert.equal(row.context_peak_tokens, 17)
    assert.equal(row.turns_count, 2)
    assert.equal(row.source, 'exact_events')
    assert.equal(
      server.requests.filter(
        (item) => item.method === 'POST' && item.path === '/api/usage/report',
      ).length,
      3,
      'each assistant turn_end reports an upsert row (2 turns + replay; user turn is ignored)',
    )
  } finally {
    await server.close()
  }
})
