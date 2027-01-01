import assert from 'node:assert/strict'
import test from 'node:test'

import { apply } from '../index.js'
import {
  AUTONOMOUS_LEAD_DENIAL,
  AUTONOMOUS_LEAD_SECTION_NAME,
  DELIVERY_TOOL_NAMES,
  DshSessionService,
  REVIEWER_MCP_DENIAL,
  REVIEWER_MCP_TOOL_NAMES,
} from '../lib/dsh-sessions.js'
import { buildTaskText } from '../lib/messages.js'
import {
  createFakeCordis,
  silentLogger,
  TEST_DEFINE_TOOL,
  waitFor,
} from '../test-kit/fake-cordis.js'
import {
  makeInitiative,
  makeWorkPackage,
  startMockHub,
} from '../test-kit/mock-hub.js'

function createHost({
  pluginGuard = true,
  scopedGuard = true,
  scopedPrompt = true,
} = {}) {
  const ctx = createFakeCordis()
  const pluginGuards = []
  const pluginGuardDisposals = []
  if (pluginGuard) {
    ctx.tools.guard = (guard) => {
      pluginGuards.push(guard)
      let disposed = false
      return () => {
        if (disposed) return
        disposed = true
        pluginGuardDisposals.push(guard)
      }
    }
  }

  const states = new Map()
  const attach = (agent) => {
    if (states.has(agent)) return states.get(agent)
    const state = {
      agent,
      sessionGuards: [],
      sessionGuardDisposals: 0,
      sections: [],
      sectionDisposals: 0,
    }
    const scopedTools = scopedGuard
      ? {
          guard(guard) {
            state.sessionGuards.push(guard)
            return () => {
              state.sessionGuardDisposals += 1
            }
          },
        }
      : {}
    const scopedSystemPrompt = scopedPrompt
      ? {
          section(section) {
            state.sections.push(section)
            return () => {
              state.sectionDisposals += 1
            }
          },
        }
      : {}
    agent.ctx = {
      get(name) {
        if (name === 'tools') return scopedTools
        if (name === 'systemPrompt') return scopedSystemPrompt
        return undefined
      },
    }
    states.set(agent, state)
    return state
  }

  const originalCreate = ctx.agents.create
  ctx.agents.create = async (options) => {
    const handle = await originalCreate(options)
    attach(handle.agent)
    return handle
  }
  const originalResume = ctx.agents.resume
  ctx.agents.resume = async (options) => {
    const handle = await originalResume(options)
    attach(handle.agent)
    return handle
  }

  return {
    ctx,
    pluginGuards,
    pluginGuardDisposals,
    states,
    stateFor: attach,
  }
}

function makeService(host, uuid = '00000000-0000-4000-8000-000000000001') {
  return new DshSessionService({
    ctx: host.ctx,
    randomUUID: () => uuid,
    logger: silentLogger(),
  })
}

function makePackage(id = 1, code = 'WP-GUARD') {
  return {
    id,
    code,
    title: '硬拦截测试',
    worktree_path: `D:\\tmp\\wt-${id}`,
  }
}

test('managed session guard blocks local question tools and reviewer MCP tools while letting delivery Hub tools through', async () => {
  const host = createHost()
  const service = makeService(host)
  let created
  try {
    created = await service.createSession(makePackage())
    const state = host.stateFor(created.agent)
    assert.equal(state.sessionGuards.length, 1)
    assert.equal(service.ownedSessionIds.has(created.sessionId), true)
    assert.equal(state.sessionGuards[0], service.toolGuard)

    for (const name of ['ask_user_question', 'request_user_input']) {
      const reason = state.sessionGuards[0]({
        agent: created.agent,
        name,
        arguments: { questions: [{ id: 'confirm', question: '是否继续？' }] },
      })
      assert.equal(typeof reason, 'string')
      assert.ok(reason.trim().length > 0)
      assert.match(reason, /当前是 Agent Hub 无人值守交付席会话/)
      assert.match(reason, /严禁调用本地提问工具等待人工点击/)
      assert.match(reason, /自主决策并继续执行/)
      assert.match(reason, /hub_escalate/)
      assert.match(reason, /上报裁决/)
    }

    assert.equal(REVIEWER_MCP_TOOL_NAMES.length, 13)
    for (const toolName of REVIEWER_MCP_TOOL_NAMES) {
      for (const name of [toolName, `mcp__agent-hub__${toolName}`, `agent-hub:${toolName}`]) {
        const reason = state.sessionGuards[0]({
          agent: created.agent,
          name,
          arguments: {},
        })
        assert.equal(
          reason,
          REVIEWER_MCP_DENIAL,
          `${name} must be denied in a managed delivery session`,
        )
        assert.match(reason, /审阅席 MCP 工具/)
        assert.match(reason, /交付席只允许使用/)
      }
    }
    assert.equal(
      state.sessionGuards[0]({
        agent: created.agent,
        name: 'mcp__agent-hub__hub_unknown_reviewer_tool',
        arguments: {},
      }),
      REVIEWER_MCP_DENIAL,
      'any tool from the agent-hub MCP server is denied unless it is one of the 4 delivery tools',
    )

    for (const name of [
      ...DELIVERY_TOOL_NAMES,
      'hub_submit',
      'hub_escalate',
      'hub_get_context',
      'mcp__agent-hub__hub_submit',
      'mcp__agent-hub__hub_save_handoff',
      'agent-hub:hub_get_context',
      'mcp__other-server__hub_review_work_package',
      'pwsh',
    ]) {
      assert.equal(
        state.sessionGuards[0]({ agent: created.agent, name, arguments: {} }),
        undefined,
        `${name} must remain allowed`,
      )
    }
  } finally {
    if (created) await service.dispose(created.sessionId)
    await host.ctx.dispose()
  }
})

test('guard recognizes all managed agent identity fields and ignores ordinary DSH sessions', async () => {
  const host = createHost()
  const service = makeService(host)
  let created
  try {
    created = await service.createSession(makePackage(2, 'WP-IDENTITY'))
    const guard = service.toolGuard
    const managedAgents = [
      { id: created.sessionId },
      { session: { id: created.sessionId } },
      { session: { header: { id: created.sessionId } } },
    ]
    for (const agent of managedAgents) {
      for (const name of ['ask_user_question', 'request_user_input']) {
        assert.equal(
          guard({ agent, name, arguments: {} }),
          AUTONOMOUS_LEAD_DENIAL,
          `managed identity ${JSON.stringify(agent)} must be denied for ${name}`,
        )
      }
      for (const name of [
        'hub_review_work_package',
        'hub_list_profiles',
        'mcp__agent-hub__hub_complete_initiative',
        'agent-hub:hub_lock_blueprint',
      ]) {
        assert.equal(
          guard({ agent, name, arguments: {} }),
          REVIEWER_MCP_DENIAL,
          `managed identity ${JSON.stringify(agent)} must be denied for ${name}`,
        )
      }
    }

    const ordinaryAgents = [
      { id: 'ordinary-session' },
      {
        id: 'ordinary-agent',
        session: { id: 'ordinary-session-id', header: { id: 'ordinary-header-id' } },
      },
      undefined,
    ]
    for (const agent of ordinaryAgents) {
      for (const name of ['ask_user_question', 'request_user_input']) {
        assert.equal(guard({ agent, name, arguments: {} }), undefined)
      }
      for (const name of [
        'hub_review_work_package',
        'hub_create_initiative',
        'mcp__agent-hub__hub_get_work_package',
        'agent-hub:hub_list_work_packages',
      ]) {
        assert.equal(
          guard({ agent, name, arguments: {} }),
          undefined,
          `ordinary DSH session must stay untouched for ${name}`,
        )
      }
    }
    assert.equal(guard({ name: 'ask_user_question', arguments: {} }), undefined)
    assert.equal(
      guard({ name: 'mcp__agent-hub__hub_review_work_package', arguments: {} }),
      undefined,
    )
  } finally {
    if (created) await service.dispose(created.sessionId)
    await host.ctx.dispose()
  }
})

test('createSession injects the scoped prompt section and dispose releases hooks, ownership, and guard', async () => {
  const host = createHost()
  const service = makeService(host)
  let created
  try {
    created = await service.createSession(makePackage(3, 'WP-PROMPT'))
    const state = host.stateFor(created.agent)
    assert.equal(state.sections.length, 1)
    const section = state.sections[0]
    assert.equal(section.name, AUTONOMOUS_LEAD_SECTION_NAME)
    assert.equal(section.interpolate, false)
    assert.equal(section.order, 100)
    assert.equal(typeof section.text, 'string')
    for (const expected of [
      'Agent Hub',
      '无人值守交付席',
      '已锁定的只读蓝图',
      'hub-tech-lead',
      '动手前先列清单确认/等待提问',
      'ask_user_question',
      'request_user_input',
      '审阅席 MCP 工具',
      'mcp__agent-hub__',
      '13 个审阅席 hub_* 工具',
      'hub_save_handoff',
      'hub_submit',
      'hub_escalate',
    ]) {
      assert.ok(section.text.includes(expected), `prompt section missing ${expected}`)
    }

    // A rotated session is forgotten from the live map, but its still-live
    // agent remains guarded until the handle is actually disposed.
    service.forget(created.sessionId)
    assert.equal(service.ownedSessionIds.has(created.sessionId), true)
    assert.equal(
      service.toolGuard({
        agent: created.agent,
        name: 'ask_user_question',
        arguments: {},
      }),
      AUTONOMOUS_LEAD_DENIAL,
    )

    assert.equal(await service.dispose(created.sessionId), true)
    assert.equal(state.sessionGuardDisposals, 1)
    assert.equal(state.sectionDisposals, 1)
    assert.equal(service.ownedSessionIds.has(created.sessionId), false)
    assert.equal(service.sessionHooks.size, 0)
    assert.equal(
      service.toolGuard({
        agent: created.agent,
        name: 'ask_user_question',
        arguments: {},
      }),
      undefined,
    )
  } finally {
    if (created) await service.dispose(created.sessionId)
    await host.ctx.dispose()
  }
})

test('resume installs the guard and prompt section for a managed session and cleans them on dispose', async () => {
  const host = createHost()
  const service = makeService(host)
  const sessionId = 'hub-wp-9-resumed'
  try {
    const resumed = await service.resume(sessionId)
    const state = host.stateFor(resumed.agent)
    assert.equal(service.ownedSessionIds.has(sessionId), true)
    assert.equal(state.sessionGuards.length, 1)
    assert.equal(state.sections.length, 1)
    assert.equal(state.sessionGuards[0], service.toolGuard)
    assert.equal(state.sections[0].name, AUTONOMOUS_LEAD_SECTION_NAME)
    assert.equal(state.sections[0].interpolate, false)
    assert.equal(
      state.sessionGuards[0]({
        agent: resumed.agent,
        name: 'ask_user_question',
        arguments: {},
      }),
      AUTONOMOUS_LEAD_DENIAL,
    )

    assert.equal(await service.dispose(sessionId), true)
    assert.equal(state.sessionGuardDisposals, 1)
    assert.equal(state.sectionDisposals, 1)
    assert.equal(service.ownedSessionIds.has(sessionId), false)
    assert.equal(
      service.toolGuard({
        agent: resumed.agent,
        name: 'ask_user_question',
        arguments: {},
      }),
      undefined,
    )
  } finally {
    await host.ctx.dispose()
  }
})

test('dispose failure still releases session hooks and removes the session from the guard', async () => {
  const host = createHost()
  const service = makeService(host)
  let created
  try {
    created = await service.createSession(makePackage(4, 'WP-DISPOSE'))
    const state = host.stateFor(created.agent)
    host.ctx.failDispose(created.sessionId, 'EBUSY: resource busy or locked')

    assert.equal(await service.dispose(created.sessionId), false)
    assert.equal(state.sessionGuardDisposals, 1)
    assert.equal(state.sectionDisposals, 1)
    assert.equal(service.ownedSessionIds.has(created.sessionId), false)
    assert.equal(service.sessionHooks.size, 0)
    assert.equal(
      service.toolGuard({
        agent: created.agent,
        name: 'request_user_input',
        arguments: {},
      }),
      undefined,
    )
    created = undefined
  } finally {
    if (created) await service.dispose(created.sessionId)
    await host.ctx.dispose()
  }
})

test('createSession setup failure releases installed hooks, ownership, and the handle', async () => {
  const host = createHost()
  const service = makeService(host)
  host.ctx.sessionTitle.rename = async () => {
    throw new Error('simulated rename failure')
  }
  try {
    await assert.rejects(
      service.createSession(makePackage(5, 'WP-SETUP-FAIL')),
      /simulated rename failure/,
    )
    const state = [...host.states.values()][0]
    assert.ok(state, 'expected the created agent to have scoped services')
    assert.equal(state.sessionGuardDisposals, 1)
    assert.equal(state.sectionDisposals, 1)
    assert.equal(service.ownedSessionIds.size, 0)
    assert.equal(service.sessionHooks.size, 0)
    assert.equal(host.ctx.disposedAgents.length, 1)
  } finally {
    await host.ctx.dispose()
  }
})

test('session hooks degrade gracefully when scoped tools.guard and systemPrompt.section are unavailable', async () => {
  const host = createHost({ scopedGuard: false, scopedPrompt: false, pluginGuard: false })
  const service = makeService(host)
  let created
  try {
    created = await service.createSession(makePackage(6, 'WP-GRACEFUL'))
    const state = host.stateFor(created.agent)
    assert.equal(state.sessionGuards.length, 0)
    assert.equal(state.sections.length, 0)
    assert.equal(service.ownedSessionIds.has(created.sessionId), true)
    assert.equal(await service.dispose(created.sessionId), true)
    assert.equal(service.ownedSessionIds.has(created.sessionId), false)
  } finally {
    if (created) await service.dispose(created.sessionId)
    await host.ctx.dispose()
  }
})

test('apply registers the plugin-level guard and stop disposes it together with all session hooks', async () => {
  const initiative = makeInitiative({ id: 1 })
  const pkg = makeWorkPackage({ id: 1, code: 'WP-PLUGIN-GUARD', initiative_id: 1 })
  const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
  const host = createHost()
  let stop
  try {
    stop = await apply(
      host.ctx,
      { baseUrl: server.url, reconnectBaseDelayMs: 5, reconnectMaxDelayMs: 20 },
      { defineTool: TEST_DEFINE_TOOL, logger: silentLogger() },
    )
    assert.equal(typeof stop, 'function')
    assert.equal(host.pluginGuards.length, 1)
    const pluginGuard = host.pluginGuards[0]

    await waitFor(() => host.ctx.followups.length === 1)
    const sessionId = host.ctx.followups[0].sessionId
    const agent = host.ctx.liveAgent(sessionId)
    const state = host.stateFor(agent)
    assert.equal(state.sessionGuards.length, 1)
    assert.equal(state.sections.length, 1)

    for (const name of ['ask_user_question', 'request_user_input']) {
      assert.equal(
        pluginGuard({ agent, name, arguments: {} }),
        AUTONOMOUS_LEAD_DENIAL,
      )
    }
    for (const name of [
      'hub_review_work_package',
      'mcp__agent-hub__hub_list_work_packages',
      'agent-hub:hub_create_decision',
    ]) {
      assert.equal(
        pluginGuard({ agent, name, arguments: {} }),
        REVIEWER_MCP_DENIAL,
      )
    }
    assert.equal(
      pluginGuard({ agent, name: 'hub_submit', arguments: {} }),
      undefined,
    )
    assert.equal(
      pluginGuard({ agent, name: 'hub_escalate', arguments: {} }),
      undefined,
    )
    assert.equal(
      pluginGuard({
        agent: { id: 'ordinary-dsh-session' },
        name: 'ask_user_question',
        arguments: {},
      }),
      undefined,
    )
    assert.equal(
      pluginGuard({
        agent: { id: 'ordinary-dsh-session' },
        name: 'mcp__agent-hub__hub_review_work_package',
        arguments: {},
      }),
      undefined,
    )

    await stop()
    assert.equal(host.pluginGuardDisposals.length, 1)
    assert.equal(state.sessionGuardDisposals, 1)
    assert.equal(state.sectionDisposals, 1)
    stop = undefined
  } finally {
    if (stop) await stop()
    await server.close()
    await host.ctx.dispose()
  }
})

test('buildTaskText includes the autonomous discipline against local questions and directs real blockers to hub_escalate', () => {
  const text = buildTaskText({
    workPackage: {
      id: 12,
      code: 'WP-UX-05',
      title: '硬拦截',
      initiative_id: 3,
      status: 'IN_DEV',
      worktree_path: 'D:\\tmp\\wt',
      branch_name: 'hub-wp/REQ-UX-02/WP-UX-05',
      verify_cmd: 'node --test dsh-hub-bridge/test/*.test.js',
    },
    initiative: {
      code: 'REQ-UX-02',
      title: '体验收口',
      blueprint_version: 1,
    },
  })
  for (const expected of [
    '无人值守硬纪律',
    '蓝图已由主人确认锁定',
    '禁止调用 ask_user_question / request_user_input',
    '禁止在回复里反问或等待人工确认',
    '自主拍板',
    'hub_submit',
    'summary',
    'hub_escalate',
    '蓝图缺口',
    '越界',
    '阻塞',
  ]) {
    assert.ok(text.includes(expected), `task text missing ${expected}`)
  }
})
