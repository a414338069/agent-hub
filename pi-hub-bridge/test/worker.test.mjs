import test from 'node:test'
import assert from 'node:assert/strict'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  PiBridgeWorker,
  buildPiArgs,
  initiativeAllowsHarness,
  resolvePiLaunch,
} from '../worker.mjs'
import {
  makeInitiative,
  makeTimelineEvent,
  makeWorkPackage,
  startMockHub,
  tempBranchFor,
  worktreePathFor,
} from './support/mock-hub.mjs'

const FAKE_CHILD = fileURLToPath(new URL('./fixtures/fake-pi-child.mjs', import.meta.url))
const INDEX_JS = fileURLToPath(new URL('../index.js', import.meta.url))

function silentLogger() {
  return { debug() {}, warn() {}, error() {}, log() {} }
}

function delay(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

async function waitFor(predicate, { timeout = 10_000, interval = 20, message = 'condition' } = {}) {
  const started = Date.now()
  while (true) {
    const value = await predicate()
    if (value) return value
    if (Date.now() - started > timeout) {
      throw new Error(`timed out waiting for ${message}`)
    }
    await delay(interval)
  }
}

function readLog(logPath) {
  if (!existsSync(logPath)) return []
  return readFileSync(logPath, 'utf8')
    .split('\n')
    .filter((line) => line.trim() !== '')
    .map((line) => JSON.parse(line))
}

function setupTemp() {
  const dir = mkdtempSync(join(tmpdir(), 'pi-hub-bridge-test-'))
  return {
    dir,
    logPath: join(dir, 'fake-pi.log'),
    cleanup() {
      rmSync(dir, { recursive: true, force: true })
    },
  }
}

function prepareWorktree(initiative, pkg) {
  const path = worktreePathFor(initiative, pkg)
  mkdirSync(path, { recursive: true })
  return path
}

function createWorker(server, logPath, config = {}) {
  return new PiBridgeWorker({
    config: {
      baseUrl: server.url,
      piCommand: process.execPath,
      piCommandArgs: [FAKE_CHILD],
      reconnectBaseDelayMs: 5,
      reconnectMaxDelayMs: 20,
      childRestartDelayMs: 10,
      shutdownGraceMs: 1500,
      rpcTimeoutMs: 10_000,
      ...config,
    },
    runtime: {
      logger: silentLogger(),
      childEnv: { FAKE_PI_LOG: logPath },
    },
  })
}

function assertSubsequence(actual, expected, label) {
  let index = 0
  for (const item of actual) {
    if (item === expected[index]) index += 1
    if (index === expected.length) return
  }
  assert.fail(`${label}: expected subsequence ${JSON.stringify(expected)} in ${JSON.stringify(actual)}`)
}

test('claiming requires pi_agent in seats.tech_leads with legacy fallback and harness attribution', async () => {
  const scenarios = [
    {
      name: 'listed with dsh_desktop',
      harnessStatus: { seats: { tech_leads: ['dsh_desktop', 'pi_agent'] } },
      expectClaim: true,
    },
    {
      name: 'excluded from tech_leads',
      harnessStatus: { seats: { tech_leads: ['dsh_desktop'] } },
      expectClaim: false,
    },
    {
      name: 'empty tech_leads',
      harnessStatus: { seats: { tech_leads: [] } },
      expectClaim: false,
    },
    {
      name: 'legacy single tech_lead=pi_agent',
      harnessStatus: { seats: { tech_lead: 'pi_agent' } },
      expectClaim: true,
    },
    {
      name: 'legacy single dsh_desktop',
      harnessStatus: { seats: { tech_lead: 'dsh_desktop' } },
      expectClaim: false,
    },
    {
      name: 'status without seats info keeps backward-compatible claim',
      harnessStatus: { harnesses: [] },
      expectClaim: true,
    },
  ]
  for (const scenario of scenarios) {
    const temp = setupTemp()
    const initiative = makeInitiative({ id: 1, code: 'REQ-PI', max_concurrency: 3 })
    const pkg = makeWorkPackage({
      id: 1,
      code: 'WP-CLAIM',
      initiative_id: 1,
      description: '普通工作包',
      scope: 'pi-hub-bridge/**',
      non_goals: '不要越界',
      verify_cmd: 'node --test',
    })
    prepareWorktree(initiative, pkg)
    const server = await startMockHub({
      initiatives: [initiative],
      packages: [pkg],
      harnessStatus: scenario.harnessStatus,
    })
    const worker = createWorker(server, temp.logPath)
    try {
      worker.start()
      if (!scenario.expectClaim) {
        await waitFor(
          () =>
            server.requests.some(
              (item) => item.method === 'GET' && item.path === '/api/harness/status',
            ),
          { message: `${scenario.name}: harness status consulted` },
        )
        await delay(80)
        assert.equal(
          server.requests.filter((item) => item.path.endsWith('/claim')).length,
          0,
          scenario.name,
        )
        assert.equal(server.findPackage(1).status, 'READY_FOR_DEV', scenario.name)
        assert.equal(readLog(temp.logPath).length, 0, `${scenario.name}: no child spawned`)
        continue
      }
      await waitFor(
        () =>
          server.findPackage(1).status === 'IN_DEV' &&
          server.sessionList(1).length === 1 &&
          readLog(temp.logPath).some((entry) => entry.event === 'turn-done'),
        { message: `${scenario.name}: claimed and prompted` },
      )
      assert.equal(server.sseConnections.at(-1).url.includes('client=pi_bridge'), true)
      const claim = server.requests.find((item) => item.path === '/api/work-packages/1/claim')
      assert.deepEqual(claim.body, { harness: 'pi_agent' }, scenario.name)
      assert.equal(server.findPackage(1).claimed_harness, 'pi_agent', scenario.name)
      const session = server.sessionList(1)[0]
      assert.equal(session.seat, 'lead', scenario.name)
      assert.equal(session.status, 'ACTIVE', scenario.name)
      assert.equal(session.harness, 'pi', scenario.name)
      const log = readLog(temp.logPath)
      const start = log.find((entry) => entry.event === 'start')
      assert.equal(start.sessionId, session.session_id, scenario.name)
      assert.equal(start.cwd, server.findPackage(1).worktree_path, scenario.name)
      assertSubsequence(
        start.argv,
        [
          '--mode',
          'rpc',
          '--extension',
          INDEX_JS,
          '--session-id',
          session.session_id,
          '--approve',
          '--exclude-tools',
          'mcp__agent-hub__*',
        ],
        scenario.name,
      )
      const firstPrompt = log.find((entry) => entry.event === 'prompt-received')
      assert.ok(firstPrompt.text.includes('[WP-CLAIM]'), scenario.name)
      assert.ok(firstPrompt.text.includes('改动边界：pi-hub-bridge/**'), scenario.name)
      assert.ok(firstPrompt.text.includes('禁止触碰：不要越界'), scenario.name)
      assert.ok(firstPrompt.text.includes('验收命令：node --test'), scenario.name)
      assert.ok(firstPrompt.text.includes('hub_get_context'), scenario.name)
      assert.ok(firstPrompt.text.includes('禁止调用 ask_user_question'), scenario.name)
    } finally {
      await worker.stop()
      await server.close()
      temp.cleanup()
    }
  }
})

test('closed loop: claim -> pi RPC -> tool calls -> gate submit -> exact 4-bucket token report', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({ id: 1, code: 'REQ-PI', max_concurrency: 3 })
  const pkg = makeWorkPackage({
    id: 1,
    code: 'WP-SUBMIT',
    initiative_id: 1,
    description: 'FAKE:SUBMIT 实现并通过门禁',
  })
  prepareWorktree(initiative, pkg)
  const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
  const worker = createWorker(server, temp.logPath)
  try {
    worker.start()
    await waitFor(
      () =>
        server.findPackage(1).status === 'IN_REVIEW' &&
        server.usageRows.size >= 1 &&
        server.sessionList(1)[0]?.token_used === 160,
      { message: 'submit, usage report, and token waterline update' },
    )
    const session = server.sessionList(1)[0]
    assert.equal(session.status, 'ACTIVE')
    assert.equal(session.token_used, 160)
    const submit = server.requests.find(
      (item) => item.method === 'POST' && item.path === '/api/work-packages/1/submit',
    )
    assert.equal(submit.body.summary, `fake submit from ${session.session_id}`)
    assert.deepEqual(
      server.timeline.map((event) => event.event_type).filter((type) => type === 'gate_passed'),
      ['gate_passed'],
    )

    const rows = [...server.usageRows.values()]
    assert.equal(rows.length, 1)
    const row = rows[0]
    assert.equal(row.work_package_id, 1)
    assert.equal(row.initiative_id, 1)
    assert.equal(row.seat, 'lead')
    assert.equal(row.harness, 'pi_agent')
    assert.equal(row.session_id, session.session_id)
    assert.equal(row.model, 'fake/model-a')
    assert.equal(row.input_tokens, 100)
    assert.equal(row.output_tokens, 20)
    assert.equal(row.cache_read_tokens, 30)
    assert.equal(row.cache_write_tokens, 10)
    assert.equal(row.context_peak_tokens, 140)
    assert.equal(row.turns_count, 1)
    assert.equal(row.source, 'exact_events')
    const usageReport = server.requests.find(
      (item) => item.method === 'POST' && item.path === '/api/usage/report',
    )
    assert.equal(usageReport.body.harness, 'pi_agent')
    assert.equal(usageReport.body.seat, 'lead')
    assert.equal(usageReport.body.session_id, session.session_id)
    const log = readLog(temp.logPath)
    assert.deepEqual(
      log.filter((entry) => entry.event === 'tool-call').map((entry) => entry.name),
      ['hub_get_context', 'hub_submit'],
    )
    assert.equal(log.some((entry) => entry.event === 'job-error'), false)
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('decision_resolved and review_rejected wake continuations with the latest directive on top', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({ id: 1, code: 'REQ-PI', max_concurrency: 3 })
  const pkg = makeWorkPackage({
    id: 1,
    code: 'WP-CONT',
    initiative_id: 1,
    description: '持续交付工作包',
  })
  prepareWorktree(initiative, pkg)
  const server = await startMockHub({ initiatives: [initiative], packages: [pkg] })
  const worker = createWorker(server, temp.logPath)
  try {
    worker.start()
    await waitFor(
      () =>
        readLog(temp.logPath).some((entry) => entry.event === 'turn-done') &&
        server.sessionList(1).length === 1,
      { message: 'initial turn' },
    )
    const sessionId = server.sessionList(1)[0].session_id

    server.emit({
      initiative_id: 1,
      work_package_id: 1,
      event_type: 'decision_resolved',
      actor: 'owner',
      payload: { comment: '按裁决方案 B 执行', code: 'DEC-007', action: 'resume', status: 'IN_DEV' },
    })
    await waitFor(
      () => readLog(temp.logPath).filter((entry) => entry.event === 'prompt-received').length >= 2,
      { message: 'decision continuation prompt' },
    )
    let prompts = readLog(temp.logPath).filter((entry) => entry.event === 'prompt-received')
    assert.ok(
      prompts[1].text.startsWith('【最新裁决指令（必须优先执行）】\n裁决意见：按裁决方案 B 执行'),
      'latest decision directive must be rendered at the very top',
    )
    assert.ok(prompts[1].text.includes('裁决单 DEC-007'))
    assert.ok(prompts[1].text.includes('[WP-CONT]'))

    server.emit({
      initiative_id: 1,
      work_package_id: 1,
      event_type: 'review_rejected',
      actor: 'architect',
      payload: { comment: '请补充边界测试' },
    })
    await waitFor(
      () => readLog(temp.logPath).filter((entry) => entry.event === 'prompt-received').length >= 3,
      { message: 'review rejection continuation prompt' },
    )
    prompts = readLog(temp.logPath).filter((entry) => entry.event === 'prompt-received')
    assert.ok(prompts[2].text.includes('[review_rejected]'))
    assert.ok(prompts[2].text.includes('请补充边界测试'))
    assert.ok(prompts[2].text.includes('[decision_resolved]'))

    const starts = readLog(temp.logPath).filter((entry) => entry.event === 'start')
    assert.equal(starts.length, 1, 'continuations reuse the same RPC child and session')
    assert.equal(starts[0].sessionId, sessionId)
    assert.equal(server.sessionList(1).length, 1)
    assert.equal(server.sessionList(1)[0].status, 'ACTIVE')
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('recovery of an existing active Pi session delivers a pending gate_failed trigger', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({ id: 1, code: 'REQ-PI', max_concurrency: 3 })
  const pkg = makeWorkPackage({
    id: 1,
    code: 'WP-RECOVER',
    initiative_id: 1,
    status: 'IN_DEV',
    claimed_harness: 'pi_agent',
    description: '恢复已有会话',
  })
  const worktree = prepareWorktree(initiative, pkg)
  pkg.worktree_path = worktree
  pkg.branch_name = tempBranchFor(initiative, pkg)
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [pkg],
    sessions: [
      {
        work_package_id: 1,
        seq: 1,
        harness: 'pi',
        session_id: 'pi-recover-1',
        seat: 'lead',
        status: 'ACTIVE',
        token_used: 50,
        rounds_in_session: 0,
        started_at: 1000,
        ended_at: null,
      },
    ],
    events: [
      makeTimelineEvent({
        id: 1,
        work_package_id: 1,
        event_type: 'gate_failed',
        actor: 'system',
        payload: { summary: '上次门禁失败', to: 'IN_DEV' },
        created_at: 2000,
      }),
    ],
  })
  const worker = createWorker(server, temp.logPath)
  try {
    worker.start()
    await waitFor(
      () => readLog(temp.logPath).some((entry) => entry.event === 'turn-done'),
      { message: 'recovered session processed trigger' },
    )
    const log = readLog(temp.logPath)
    const start = log.find((entry) => entry.event === 'start')
    assert.equal(start.sessionId, 'pi-recover-1')
    const prompt = log.find((entry) => entry.event === 'prompt-received')
    assert.ok(prompt.text.includes('[gate_failed]'))
    assert.ok(prompt.text.includes('上次门禁失败'))
    await waitFor(() => server.sessionList(1)[0].token_used === 210, {
      message: 'resumed baseline tokens plus new usage',
    })
    assert.equal(
      server.requests.some(
        (item) => item.method === 'POST' && item.path === '/api/work-packages/1/sessions',
      ),
      true,
      'only update_usage is posted, no duplicate register',
    )
    const register = server.requests.find(
      (item) =>
        item.method === 'POST' &&
        item.path === '/api/work-packages/1/sessions' &&
        item.body?.action === 'register',
    )
    assert.equal(register, undefined)
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('waterline rotation: update_usage -> rotation prompt -> handoff -> successor session with handoff', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({ id: 1, code: 'REQ-PI', max_concurrency: 3 })
  const pkg = makeWorkPackage({
    id: 1,
    code: 'WP-ROTATE',
    initiative_id: 1,
    description: '需要水位接力',
  })
  prepareWorktree(initiative, pkg)
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [pkg],
    config: { handoff_token_threshold: 150, handoff_round_threshold: 3 },
  })
  const worker = createWorker(server, temp.logPath, { handoffTokenThreshold: 150 })
  try {
    worker.start()
    await waitFor(
      () => {
        const sessions = server.sessionList(1)
        const rows = [...server.usageRows.values()]
        return (
          sessions.length >= 2 &&
          sessions[0].status === 'ROTATED' &&
          sessions[1].status === 'ACTIVE' &&
          rows.some((row) => row.session_id === sessions[0].session_id && row.turns_count === 2) &&
          rows.some((row) => row.session_id === sessions[1].session_id && row.turns_count === 1)
        )
      },
      { timeout: 15_000, message: 'rotation relay with successor session' },
    )
    const sessions = server.sessionList(1)
    assert.equal(sessions.length, 2)
    assert.notEqual(sessions[0].session_id, sessions[1].session_id)
    assert.equal(sessions[0].harness, 'pi')
    assert.equal(sessions[1].harness, 'pi')

    const log = readLog(temp.logPath)
    const prompts = log.filter((entry) => entry.event === 'prompt-received')
    const rotationPrompt = prompts.find((entry) => entry.text.includes('[Agent Hub 水位轮转]'))
    assert.ok(rotationPrompt, 'worker must send the rotation prompt')
    assert.equal(rotationPrompt.sessionId, sessions[0].session_id)
    assert.ok(rotationPrompt.text.includes('totalTokens=160'))
    const successorPrompt = prompts.find((entry) => entry.sessionId === sessions[1].session_id)
    assert.ok(successorPrompt, 'successor session receives initial handoff prompt')
    assert.ok(successorPrompt.text.includes('最新接力单'))
    assert.ok(successorPrompt.text.includes(`轮转交接由 ${sessions[0].session_id} 完成`))
    assert.ok(successorPrompt.text.includes('请新会话继续跑测试并提交'))
    assert.ok(successorPrompt.text.includes('已改文件：src/a.js'))

    const starts = log.filter((entry) => entry.event === 'start')
    assert.equal(starts.length, 2)
    assert.equal(starts[0].sessionId, sessions[0].session_id)
    assert.equal(starts[1].sessionId, sessions[1].session_id)
    assertSubsequence(
      starts[1].argv,
      [
        '--mode',
        'rpc',
        '--extension',
        INDEX_JS,
        '--session-id',
        sessions[1].session_id,
        '--approve',
        '--exclude-tools',
        'mcp__agent-hub__*',
      ],
      'successor args',
    )
    assert.ok(
      log.some(
        (entry) =>
          entry.event === 'stdin-end' && entry.sessionId === sessions[0].session_id,
      ),
      'rotating session child gets stdin closed gracefully',
    )

    const updateUsage = server.requests.find(
      (item) =>
        item.method === 'POST' &&
        item.path === '/api/work-packages/1/sessions' &&
        item.body?.action === 'update_usage' &&
        item.body?.session_id === sessions[0].session_id &&
        item.body?.token_used === 160,
    )
    assert.ok(updateUsage, 'waterline token_used is reported before rotation decision')
    assert.ok(server.requests.some((item) => item.path === '/api/work-packages/1/handoffs'))
    assert.ok(
      server.requests.some((item) => item.path.endsWith('/sessions') && item.method === 'POST' && item.body?.action === 'register' && item.body?.session_id === sessions[1].session_id),
    )

    const rows = [...server.usageRows.values()]
    const firstRow = rows.find((row) => row.session_id === sessions[0].session_id)
    assert.equal(firstRow.harness, 'pi_agent')
    assert.equal(firstRow.model, 'fake/model-a')
    assert.equal(firstRow.input_tokens, 140)
    assert.equal(firstRow.output_tokens, 25)
    assert.equal(firstRow.cache_read_tokens, 36)
    assert.equal(firstRow.cache_write_tokens, 14)
    assert.equal(firstRow.context_peak_tokens, 140)
    assert.equal(firstRow.turns_count, 2)
    const secondRow = rows.find((row) => row.session_id === sessions[1].session_id)
    assert.equal(secondRow.harness, 'pi_agent')
    assert.equal(secondRow.input_tokens, 8)
    assert.equal(secondRow.output_tokens, 2)
    assert.equal(secondRow.cache_read_tokens, 1)
    assert.equal(secondRow.cache_write_tokens, 0)
    assert.equal(secondRow.context_peak_tokens, 9)
    assert.equal(secondRow.turns_count, 1)
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('DONE and CANCELLED close stdin gracefully and remove active session records', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({ id: 1, code: 'REQ-PI', max_concurrency: 3 })
  const pkgOne = makeWorkPackage({
    id: 1,
    code: 'WP-DONE',
    initiative_id: 1,
    description: '将完成',
  })
  const pkgTwo = makeWorkPackage({
    id: 2,
    code: 'WP-CANCEL',
    initiative_id: 1,
    description: '将取消',
  })
  prepareWorktree(initiative, pkgOne)
  prepareWorktree(initiative, pkgTwo)
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [pkgOne, pkgTwo],
  })
  const worker = createWorker(server, temp.logPath)
  try {
    worker.start()
    await waitFor(
      () =>
        server.sessionList(1).length === 1 &&
        server.sessionList(2).length === 1 &&
        readLog(temp.logPath).filter((entry) => entry.event === 'turn-done').length >= 2,
      { message: 'both packages running and idle' },
    )
    const sessionOne = server.sessionList(1)[0].session_id
    const sessionTwo = server.sessionList(2)[0].session_id
    server.findPackage(1).status = 'DONE'
    server.findPackage(2).status = 'CANCELLED'
    server.emit({
      initiative_id: 1,
      work_package_id: 1,
      event_type: 'work_package_state_changed',
      actor: 'system',
      payload: { from: 'IN_DEV', to: 'DONE' },
    })
    server.emit({
      initiative_id: 1,
      work_package_id: 2,
      event_type: 'work_package_cancelled',
      actor: 'owner',
      payload: {},
    })
    await waitFor(
      () => {
        const log = readLog(temp.logPath)
        const ended = log.filter((entry) => entry.event === 'stdin-end').map((e) => e.sessionId)
        return ended.includes(sessionOne) && ended.includes(sessionTwo)
      },
      { message: 'both children receive stdin EOF' },
    )
    await waitFor(() => worker.getStatus().sessions.length === 0, {
      message: 'terminal packages removed from worker records',
    })
    assert.equal(server.sessionList(1).length, 1, 'no successor spawned for DONE package')
    assert.equal(server.sessionList(2).length, 1, 'no successor spawned for CANCELLED package')
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('packages claimed by another harness are skipped for both claiming and IN_DEV recovery', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({ id: 1, code: 'REQ-PI', max_concurrency: 3 })
  const readyForeign = makeWorkPackage({
    id: 1,
    code: 'WP-FOREIGN-READY',
    initiative_id: 1,
    claimed_harness: 'dsh_desktop',
  })
  const inDevForeign = makeWorkPackage({
    id: 2,
    code: 'WP-FOREIGN-DEV',
    initiative_id: 1,
    status: 'IN_DEV',
    claimed_harness: 'dsh_desktop',
    description: '不应由 Pi 恢复',
  })
  const ownReady = makeWorkPackage({
    id: 3,
    code: 'WP-OWN',
    initiative_id: 1,
    claimed_harness: null,
  })
  prepareWorktree(initiative, readyForeign)
  const foreignDevPath = prepareWorktree(initiative, inDevForeign)
  inDevForeign.worktree_path = foreignDevPath
  inDevForeign.branch_name = tempBranchFor(initiative, inDevForeign)
  prepareWorktree(initiative, ownReady)
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [readyForeign, inDevForeign, ownReady],
    harnessStatus: { seats: { tech_leads: ['pi_agent', 'dsh_desktop'] } },
  })
  const worker = createWorker(server, temp.logPath)
  try {
    worker.start()
    await waitFor(
      () =>
        server.findPackage(3).status === 'IN_DEV' &&
        server.sessionList(3).length === 1 &&
        readLog(temp.logPath).some((entry) => entry.event === 'turn-done'),
      { message: 'own package claimed and prompted' },
    )
    await delay(120)
    const claims = server.requests.filter(
      (item) => item.method === 'POST' && item.path.endsWith('/claim'),
    )
    assert.deepEqual(
      claims.map((item) => item.path),
      ['/api/work-packages/3/claim'],
    )
    assert.equal(server.findPackage(1).status, 'READY_FOR_DEV')
    assert.equal(server.findPackage(2).status, 'IN_DEV')
    assert.equal(server.sessionList(1).length, 0)
    assert.equal(server.sessionList(2).length, 0)
    const starts = readLog(temp.logPath).filter((entry) => entry.event === 'start')
    assert.equal(starts.length, 1)
    assert.equal(starts[0].workPackageId, '3')
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('resolvePiLaunch honors explicit piCommand and supports model/thinking args', () => {
  const explicit = resolvePiLaunch(
    {
      piCommand: 'custom-pi',
      piCommandArgs: ['--flag'],
    },
    'linux',
  )
  assert.deepEqual(explicit, { command: 'custom-pi', prefixArgs: ['--flag'] })
  assert.equal(typeof resolvePiLaunch({ piCommand: null, piCommandArgs: [] }, 'linux').command, 'string')
  assert.deepEqual(
    buildPiArgs({
      prefixArgs: [],
      extensionPath: '/ext/index.js',
      sessionId: 'sid-1',
      model: { provider: 'acme', model: 'm1' },
      thinking: 'high',
    }),
    [
      '--mode',
      'rpc',
      '--extension',
      '/ext/index.js',
      '--session-id',
      'sid-1',
      '--approve',
      '--provider',
      'acme',
      '--model',
      'm1',
      '--thinking',
      'high',
      '--exclude-tools',
      'mcp__agent-hub__*',
    ],
  )
})

test('initiativeAllowsHarness admits missing/empty lists and only listed harnesses', () => {
  assert.equal(initiativeAllowsHarness({}, 'pi_agent'), true)
  assert.equal(initiativeAllowsHarness({ delivery_harnesses: null }, 'pi_agent'), true)
  assert.equal(initiativeAllowsHarness({ delivery_harnesses: [] }, 'pi_agent'), true)
  assert.equal(initiativeAllowsHarness({ delivery_harnesses: ['dsh_desktop'] }, 'pi_agent'), false)
  assert.equal(
    initiativeAllowsHarness({ delivery_harnesses: ['dsh_desktop', 'pi_agent'] }, 'pi_agent'),
    true,
  )
  assert.equal(initiativeAllowsHarness({ delivery_harnesses: [' PI_AGENT '] }, 'pi_agent'), true)
  assert.equal(
    initiativeAllowsHarness({ delivery_harnesses: ['codex_cli', 'claude_code'] }, 'pi_agent'),
    false,
  )
})

test('initiative delivery_harnesses pre-filters claims and initiative_routing_updated rebalances', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({
    id: 1,
    code: 'REQ-PI-ROUTING',
    max_concurrency: 3,
    delivery_harnesses: ['dsh_desktop', 'codex_cli'],
  })
  const pkg = makeWorkPackage({
    id: 1,
    code: 'WP-ROUTING',
    initiative_id: 1,
    description: 'FAKE:ROUTING',
  })
  prepareWorktree(initiative, pkg)
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [pkg],
    harnessStatus: { seats: { tech_leads: ['pi_agent', 'dsh_desktop'] } },
  })
  const worker = createWorker(server, temp.logPath)
  try {
    worker.start()
    await waitFor(
      () =>
        server.sseClients.length >= 1 &&
        server.requests.some((item) => item.method === 'GET' && item.path === '/api/initiatives'),
      { message: 'initial reconcile and SSE connection' },
    )
    await delay(120)
    assert.equal(
      server.requests.filter((item) => item.method === 'POST' && item.path.endsWith('/claim'))
        .length,
      0,
      'initiative routing snapshot excludes pi_agent; no /claim may be issued',
    )
    assert.equal(server.findPackage(1).status, 'READY_FOR_DEV')
    assert.equal(readLog(temp.logPath).length, 0, 'no pi child may be spawned before routing allows it')

    server.findInitiative(1).delivery_harnesses = ['pi_agent']
    server.emit({
      initiative_id: 1,
      work_package_id: null,
      event_type: 'initiative_routing_updated',
      actor: 'owner',
      payload: {
        code: initiative.code,
        delivery_harnesses: ['pi_agent'],
        previous: { delivery_harnesses: ['dsh_desktop', 'codex_cli'] },
      },
    })
    await waitFor(
      () =>
        server.findPackage(1).status === 'IN_DEV' &&
        server.sessionList(1).length === 1 &&
        readLog(temp.logPath).some((entry) => entry.event === 'turn-done'),
      { message: 'initiative_routing_updated must reconcile and claim for the newly allowed harness' },
    )
    const claims = server.requests.filter(
      (item) => item.method === 'POST' && item.path.endsWith('/claim'),
    )
    assert.deepEqual(
      claims.map((item) => item.path),
      ['/api/work-packages/1/claim'],
    )
    assert.deepEqual(claims[0].body, { harness: 'pi_agent' })
    assert.equal(server.findPackage(1).claimed_harness, 'pi_agent')
    assert.equal(server.sseConnections.length, 1)
    const start = readLog(temp.logPath).find((entry) => entry.event === 'start')
    assertSubsequence(
      start.argv,
      ['--mode', 'rpc', '--approve', '--exclude-tools', 'mcp__agent-hub__*'],
      'routing test launch args',
    )
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('missing or empty initiative delivery_harnesses keeps backward-compatible Pi claims', async () => {
  for (const delivery_harnesses of [undefined, [], null]) {
    const name = delivery_harnesses === undefined ? 'missing' : JSON.stringify(delivery_harnesses)
    const temp = setupTemp()
    const initiative = makeInitiative({
      id: 1,
      code: 'REQ-PI-LEGACY',
      max_concurrency: 3,
      delivery_harnesses,
    })
    const pkg = makeWorkPackage({
      id: 1,
      code: 'WP-ROUTING-LEGACY',
      initiative_id: 1,
      description: 'FAKE:LEGACY',
    })
    prepareWorktree(initiative, pkg)
    const server = await startMockHub({
      initiatives: [initiative],
      packages: [pkg],
      harnessStatus: { seats: { tech_leads: ['pi_agent'] } },
    })
    const worker = createWorker(server, temp.logPath)
    try {
      worker.start()
      await waitFor(
        () =>
          server.findPackage(1).status === 'IN_DEV' &&
          server.sessionList(1).length === 1 &&
          readLog(temp.logPath).some((entry) => entry.event === 'turn-done'),
        { message: `${name}: legacy routing snapshot must still claim and prompt` },
      )
      const claims = server.requests.filter(
        (item) => item.method === 'POST' && item.path.endsWith('/claim'),
      )
      assert.equal(claims.length, 1, name)
      assert.deepEqual(claims[0].body, { harness: 'pi_agent' }, name)
    } finally {
      await worker.stop()
      await server.close()
      temp.cleanup()
    }
  }
})
