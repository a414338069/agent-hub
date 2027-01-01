import test from 'node:test'
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  CodexBridgeWorker,
  claimedByCodex,
  initiativeAllowsHarness,
  isCodexSessionHarness,
} from '../worker.mjs'
import {
  makeInitiative,
  makeTimelineEvent,
  makeWorkPackage,
  startMockHub,
  tempBranchFor,
  worktreePathFor,
} from './support/mock-hub.mjs'

const FAKE_CODEX = fileURLToPath(new URL('./fixtures/fake-codex.mjs', import.meta.url))

function silentLogger() {
  return { debug() {}, warn() {}, error() {}, log() {} }
}

function delay(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

async function waitFor(predicate, { timeout = 15_000, interval = 20, message = 'condition' } = {}) {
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

function setupTemp() {
  const dir = mkdtempSync(join(tmpdir(), 'codex-hub-bridge-test-'))
  const stateDir = join(dir, 'state')
  const codexHome = join(dir, 'codex-home')
  mkdirSync(codexHome, { recursive: true })
  return {
    dir,
    stateDir,
    codexHome,
    logPath: join(dir, 'fake-codex.log'),
    agentHubCommand: join(dir, 'fake bin', 'agent-hub.exe'),
    cleanup() {
      killFakeCodexChildren(this.logPath)
      rmSync(dir, { recursive: true, force: true })
    },
  }
}

function readLog(logPath) {
  if (!existsSync(logPath)) return []
  return readFileSync(logPath, 'utf8')
    .split('\n')
    .filter((line) => line.trim() !== '')
    .map((line) => {
      try {
        return JSON.parse(line)
      } catch {
        return null
      }
    })
    .filter(Boolean)
}

function killFakeCodexChildren(logPath) {
  if (!logPath) return
  for (const entry of readLog(logPath)) {
    const pid = Number(entry?.pid)
    if (Number.isInteger(pid) && pid > 0 && pid !== process.pid) {
      try {
        process.kill(pid, 'SIGKILL')
      } catch {
        try {
          process.kill(pid)
        } catch {
          // Already gone.
        }
      }
    }
  }
}

function isProcessAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return false
  if (process.platform === 'win32') {
    try {
      const output = execFileSync(
        'tasklist',
        ['/FI', `PID eq ${pid}`, '/NH', '/FO', 'CSV'],
        { encoding: 'utf8', windowsHide: true, stdio: ['ignore', 'pipe', 'ignore'] },
      )
      return new RegExp(`"${pid}"`).test(output)
    } catch {
      // tasklist unavailable; fall through to signal 0.
    }
  }
  try {
    process.kill(pid, 0)
    return true
  } catch (error) {
    return error?.code === 'EPERM'
  }
}

function prepareWorktree(initiative, pkg) {
  const path = worktreePathFor(initiative, pkg)
  mkdirSync(path, { recursive: true })
  return path
}

function createWorker(server, temp, configOverrides = {}, runtimeOverrides = {}) {
  return new CodexBridgeWorker({
    config: {
      baseUrl: server.url,
      codexCommand: process.execPath,
      codexCommandArgs: [FAKE_CODEX],
      stateDir: temp.stateDir,
      agentHubCommand: temp.agentHubCommand,
      reconnectBaseDelayMs: 5,
      reconnectMaxDelayMs: 20,
      shutdownGraceMs: 500,
      rotationGraceMs: 1_000,
      gateEchoWindowMs: 0,
      ...configOverrides,
    },
    runtime: {
      logger: silentLogger(),
      childEnv: {
        FAKE_CODEX_LOG: temp.logPath,
        CODEX_HOME: temp.codexHome,
      },
      ...runtimeOverrides,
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

function configPairs(argv) {
  const pairs = []
  for (let index = 0; index < argv.length; index += 1) {
    if (argv[index] === '-c') {
      pairs.push(argv[index + 1])
      index += 1
    }
  }
  return pairs
}

test('claimedByCodex/isCodexSessionHarness helpers accept own attribution only', () => {
  assert.equal(claimedByCodex({ claimed_harness: null }), true)
  assert.equal(claimedByCodex({ claimed_harness: '' }), true)
  assert.equal(claimedByCodex({ claimed_harness: 'codex_cli' }), true)
  assert.equal(claimedByCodex({ claimed_harness: ' CODEX_CLI ' }), true)
  assert.equal(claimedByCodex({ claimed_harness: 'dsh_desktop' }), false)
  assert.equal(claimedByCodex({ claimed_harness: 'pi_agent' }), false)
  assert.equal(isCodexSessionHarness('codex'), true)
  assert.equal(isCodexSessionHarness(null), true)
  assert.equal(isCodexSessionHarness('pi'), false)
  assert.equal(isCodexSessionHarness('dsh'), false)
})

test('initiativeAllowsHarness admits missing/empty lists and only listed harnesses', () => {
  assert.equal(initiativeAllowsHarness({}, 'codex_cli'), true)
  assert.equal(initiativeAllowsHarness({ delivery_harnesses: null }, 'codex_cli'), true)
  assert.equal(initiativeAllowsHarness({ delivery_harnesses: [] }, 'codex_cli'), true)
  assert.equal(
    initiativeAllowsHarness({ delivery_harnesses: ['dsh_desktop', 'pi_agent'] }, 'codex_cli'),
    false,
  )
  assert.equal(
    initiativeAllowsHarness({ delivery_harnesses: ['dsh_desktop', 'codex_cli'] }, 'codex_cli'),
    true,
  )
  assert.equal(
    initiativeAllowsHarness({ delivery_harnesses: [' CODEX_CLI '] }, 'codex_cli'),
    true,
  )
  assert.equal(
    initiativeAllowsHarness({ delivery_harnesses: ['claude_code'] }, 'codex_cli'),
    false,
  )
})

test('claiming requires codex_cli in seats.tech_leads with legacy fallback and harness attribution', async () => {
  const scenarios = [
    {
      name: 'listed with dsh_desktop',
      harnessStatus: { seats: { tech_leads: ['dsh_desktop', 'codex_cli'] } },
      expectClaim: true,
    },
    {
      name: 'excluded from tech_leads',
      harnessStatus: { seats: { tech_leads: ['dsh_desktop', 'pi_agent'] } },
      expectClaim: false,
    },
    {
      name: 'empty tech_leads',
      harnessStatus: { seats: { tech_leads: [] } },
      expectClaim: false,
    },
    {
      name: 'legacy single tech_lead=codex_cli',
      harnessStatus: { seats: { tech_lead: 'codex_cli' } },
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
    const initiative = makeInitiative({ id: 1, code: 'REQ-CODEX', max_concurrency: 3 })
    const pkg = makeWorkPackage({
      id: 1,
      code: 'WP-CLAIM',
      initiative_id: 1,
      description: '普通工作包',
      scope: 'codex-hub-bridge/**',
      non_goals: '不要越界',
      verify_cmd: 'node --test',
    })
    prepareWorktree(initiative, pkg)
    const server = await startMockHub({
      initiatives: [initiative],
      packages: [pkg],
      harnessStatus: scenario.harnessStatus,
    })
    const worker = createWorker(server, temp)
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
          server.sessionList(1)[0].token_used === 130 &&
          readLog(temp.logPath).some((entry) => entry.event === 'start'),
        { message: `${scenario.name}: claimed and first turn completed` },
      )
      assert.equal(server.sseConnections.at(-1).url.includes('client=codex_bridge'), true)
      const claim = server.requests.find((item) => item.path === '/api/work-packages/1/claim')
      assert.deepEqual(claim.body, { harness: 'codex_cli' }, scenario.name)
      assert.equal(server.findPackage(1).claimed_harness, 'codex_cli', scenario.name)
      const session = server.sessionList(1)[0]
      assert.equal(session.seat, 'lead', scenario.name)
      assert.equal(session.status, 'ACTIVE', scenario.name)
      assert.equal(session.harness, 'codex', scenario.name)
      const start = readLog(temp.logPath).find((entry) => entry.event === 'start')
      assert.equal(start.resume, false, scenario.name)
      assert.equal(start.cwd, server.findPackage(1).worktree_path, scenario.name)
      assert.equal(start.stdinEnded, true, scenario.name)
      assert.equal(start.env.AGENT_HUB_SESSION_ID, session.session_id, scenario.name)
      assertSubsequence(
        start.argv,
        ['exec', '--json', '--skip-git-repo-check', '--cd', server.findPackage(1).worktree_path],
        scenario.name,
      )
      assert.equal(start.argv.at(-1), '-', scenario.name)
      assert.ok(start.prompt.includes('[WP-CLAIM]'), scenario.name)
      assert.ok(start.prompt.includes('改动边界：codex-hub-bridge/**'), scenario.name)
      assert.ok(start.prompt.includes('禁止触碰：不要越界'), scenario.name)
      assert.ok(start.prompt.includes('验收命令：node --test'), scenario.name)
      assert.ok(start.prompt.includes('hub_get_context'), scenario.name)
      assert.ok(start.prompt.includes('禁止调用 ask_user_question'), scenario.name)
    } finally {
      await worker.stop()
      await server.close()
      temp.cleanup()
    }
  }
})

test('first exec: -c isolation, preserved CODEX_HOME config, strict JSONL and exact 4-bucket usage', async () => {
  const temp = setupTemp()
  const userConfig = [
    'model = "user-configured-model"',
    'model_provider = "custom_gateway"',
    '',
    '[model_providers.custom_gateway]',
    'name = "Custom Gateway"',
    'base_url = "https://example.invalid/v1"',
    'env_key = "CUSTOM_KEY"',
    '',
  ].join('\n')
  const configPath = join(temp.codexHome, 'config.toml')
  writeFileSync(configPath, userConfig)
  const initiative = makeInitiative({ id: 1, code: 'REQ-CODEX', max_concurrency: 3 })
  const pkg = makeWorkPackage({
    id: 1,
    code: 'WP-EXEC',
    initiative_id: 1,
    description: 'FAKE:EXEC 实现首次执行',
    scope: 'codex-hub-bridge/**',
    non_goals: '不传 --ignore-user-config',
    verify_cmd: 'node --test codex-hub-bridge/test/*.test.mjs',
  })
  const worktree = prepareWorktree(initiative, pkg)
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [pkg],
    harnessStatus: { seats: { tech_leads: ['dsh_desktop', 'codex_cli'] } },
  })
  const worker = createWorker(server, temp, {
    model: 'gpt-5-codex',
    effort: 'high',
    sandboxMode: 'workspace-write',
  })
  try {
    worker.start()
    await waitFor(
      () =>
        server.usageRows.size === 1 &&
        server.sessionList(1)[0]?.token_used === 130 &&
        readLog(temp.logPath).some((entry) => entry.event === 'start'),
      { message: 'first codex exec usage and token_used' },
    )
    const session = server.sessionList(1)[0]
    const start = readLog(temp.logPath).find((entry) => entry.event === 'start')
    assert.equal(start.resume, false)
    assert.equal(start.threadId, `fake-thread-${start.pid}`)
    assert.equal(start.cwd, worktree)
    assert.equal(start.env.CODEX_HOME, temp.codexHome)
    assert.ok(start.configToml.includes('model = "user-configured-model"'))
    assert.ok(start.configToml.includes('base_url = "https://example.invalid/v1"'))
    assert.equal(readFileSync(configPath, 'utf8'), userConfig, 'user config.toml is untouched')

    const argv = start.argv
    assert.ok(!argv.includes('--ignore-user-config'), 'must never ignore user config')
    assert.deepEqual(argv.slice(0, 5), [
      'exec',
      '--json',
      '--skip-git-repo-check',
      '--cd',
      worktree,
    ])
    assert.equal(argv.at(-1), '-')
    assert.deepEqual(configPairs(argv), [
      'approval_policy="never"',
      'sandbox_mode="workspace-write"',
      `mcp_servers.agent-hub.command=${JSON.stringify(temp.agentHubCommand)}`,
      `mcp_servers.agent-hub.args=${JSON.stringify([
        'mcp',
        '--role',
        'lead',
        '--work-package-id',
        '1',
        '--session-id',
        session.session_id,
        '--url',
        server.url,
      ])}`,
    ])
    const modelIndex = argv.indexOf('-m')
    assert.ok(modelIndex > 0)
    assert.equal(argv[modelIndex + 1], 'gpt-5-codex')
    const effortIndex = argv.indexOf('--effort')
    assert.ok(effortIndex > 0)
    assert.equal(argv[effortIndex + 1], 'high')
    assert.ok(modelIndex < argv.length - 1 && effortIndex < argv.length - 1)

    assert.ok(start.prompt.includes('[WP-EXEC]'))
    assert.ok(start.prompt.includes('FAKE:EXEC 实现首次执行'))
    assert.ok(start.prompt.includes('hub_get_context'))
    assert.ok(start.prompt.includes('禁止调用 ask_user_question'))
    assert.equal(start.stdinEnded, true)

    const rows = [...server.usageRows.values()]
    assert.equal(rows.length, 1)
    const row = rows[0]
    assert.equal(row.work_package_id, 1)
    assert.equal(row.initiative_id, 1)
    assert.equal(row.seat, 'lead')
    assert.equal(row.harness, 'codex_cli')
    assert.equal(row.session_id, session.session_id)
    assert.equal(row.model, 'gpt-5-codex')
    assert.equal(row.input_tokens, 70, 'non_cached_input = 100 - 30')
    assert.equal(row.output_tokens, 20, 'reasoning_output_tokens is already included')
    assert.equal(row.cache_read_tokens, 30)
    assert.equal(row.cache_write_tokens, 10)
    assert.equal(row.context_peak_tokens, 100)
    assert.equal(row.turns_count, 1)
    assert.equal(row.source, 'exact_events')
    assert.equal(session.token_used, 130)

    const report = server.requests.find(
      (item) => item.method === 'POST' && item.path === '/api/usage/report',
    )
    assert.equal(report.body.harness, 'codex_cli')
    assert.equal(report.body.seat, 'lead')
    assert.equal(report.body.source, 'exact_events')
    assert.equal(report.body.session_id, session.session_id)

    const status = worker.getStatus()
    assert.equal(status.sessions.length, 1)
    assert.equal(status.sessions[0].sessionId, session.session_id)
    assert.equal(status.sessions[0].threadId, start.threadId)
    assert.equal(status.sessions[0].totalTokens, 130)
    const stateFile = join(temp.stateDir, 'threads.json')
    await waitFor(() => existsSync(stateFile), { message: 'thread metadata file' })
    const saved = JSON.parse(readFileSync(stateFile, 'utf8'))
    assert.equal(saved[session.session_id].threadId, start.threadId)
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('resume continuations: decision top, review_rejected/gate_failed/merge_conflict and cumulative 4 buckets', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({ id: 1, code: 'REQ-CODEX', max_concurrency: 3 })
  const pkg = makeWorkPackage({
    id: 1,
    code: 'WP-CONT',
    initiative_id: 1,
    description: '持续交付工作包',
  })
  const worktree = prepareWorktree(initiative, pkg)
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [pkg],
    harnessStatus: { seats: { tech_leads: ['codex_cli'] } },
  })
  const worker = createWorker(server, temp)
  try {
    worker.start()
    await waitFor(
      () =>
        server.sessionList(1).length === 1 &&
        server.sessionList(1)[0].token_used === 130 &&
        readLog(temp.logPath).filter((entry) => entry.event === 'start').length === 1,
      { message: 'initial turn' },
    )
    const session = server.sessionList(1)[0]
    const sessionId = session.session_id
    const threadId = readLog(temp.logPath).find((entry) => entry.event === 'start').threadId

    async function emitAndWait(event, expectedStarts, expectedTurns, expectedToken) {
      server.emit({
        initiative_id: 1,
        work_package_id: 1,
        actor: 'system',
        ...event,
      })
      await waitFor(
        () => {
          const starts = readLog(temp.logPath).filter((entry) => entry.event === 'start')
          const row = [...server.usageRows.values()].find((item) => item.session_id === sessionId)
          return (
            starts.length >= expectedStarts &&
            row?.turns_count === expectedTurns &&
            server.sessionList(1)[0]?.token_used === expectedToken
          )
        },
        { message: `${event.event_type} continuation #${expectedStarts}` },
      )
    }

    await emitAndWait(
      {
        event_type: 'decision_resolved',
        payload: {
          comment: '按裁决方案 B 执行',
          code: 'DEC-007',
          action: 'resume',
          status: 'IN_DEV',
        },
      },
      2,
      2,
      195,
    )
    let starts = readLog(temp.logPath).filter((entry) => entry.event === 'start')
    assert.equal(starts[1].resume, true)
    assert.ok(
      starts[1].prompt.startsWith('【最新裁决指令（必须优先执行）】\n裁决意见：按裁决方案 B 执行'),
      'latest decision directive must be rendered at the very top',
    )
    assert.ok(starts[1].prompt.includes('裁决单 DEC-007'))
    assert.ok(starts[1].prompt.includes('[WP-CONT]'))

    await emitAndWait(
      {
        event_type: 'review_rejected',
        payload: { comment: '请补充边界测试' },
      },
      3,
      3,
      260,
    )
    starts = readLog(temp.logPath).filter((entry) => entry.event === 'start')
    assert.ok(starts[2].prompt.includes('[review_rejected]'))
    assert.ok(starts[2].prompt.includes('请补充边界测试'))
    assert.ok(starts[2].prompt.includes('[decision_resolved]'))
    assert.equal(starts[2].prompt.startsWith('【最新裁决指令（必须优先执行）】'), false)

    await emitAndWait(
      {
        event_type: 'merge_conflict',
        payload: { detail: '集成分支冲突：src/a.js' },
      },
      4,
      4,
      325,
    )
    starts = readLog(temp.logPath).filter((entry) => entry.event === 'start')
    assert.ok(starts[3].prompt.includes('[merge_conflict]'))
    assert.ok(starts[3].prompt.includes('集成分支冲突'))

    // Wait until the previous one-shot run has fully exited: a gate_failed
    // frame arriving while codex is still busy is the hub_submit echo and is
    // intentionally suppressed.
    await waitFor(
      () => {
        const current = worker.getStatus().sessions.find((item) => item.sessionId === sessionId)
        return current && !current.running && !current.busy
      },
      { message: 'worker idle before external gate_failed' },
    )
    await emitAndWait(
      {
        event_type: 'gate_failed',
        payload: { summary: '外部门禁失败', to: 'IN_DEV' },
      },
      5,
      5,
      390,
    )
    starts = readLog(temp.logPath).filter((entry) => entry.event === 'start')
    assert.ok(starts[4].prompt.includes('[gate_failed]'))
    assert.ok(starts[4].prompt.includes('外部门禁失败'))

    for (const start of starts.slice(1)) {
      assert.equal(start.resume, true)
      assert.equal(start.threadId, threadId)
      assert.equal(start.cwd, worktree)
      assert.deepEqual(start.argv.slice(0, 3), ['exec', 'resume', threadId])
      assert.equal(start.argv.includes('--cd'), false)
      assert.equal(start.argv.includes('--ignore-user-config'), false)
      assert.equal(start.argv.at(-1), '-')
      assert.ok(
        configPairs(start.argv).includes(
          `mcp_servers.agent-hub.args=${JSON.stringify([
            'mcp',
            '--role',
            'lead',
            '--work-package-id',
            '1',
            '--session-id',
            sessionId,
            '--url',
            server.url,
          ])}`,
        ),
      )
    }

    assert.equal(server.sessionList(1).length, 1, 'continuations reuse the same hub session')
    assert.equal(server.sessionList(1)[0].harness, 'codex')
    assert.equal(server.usageRows.size, 1, 'cumulative report upserts one ledger row per model')
    const row = [...server.usageRows.values()][0]
    assert.equal(row.input_tokens, 190)
    assert.equal(row.output_tokens, 60)
    assert.equal(row.cache_read_tokens, 110)
    assert.equal(row.cache_write_tokens, 30)
    assert.equal(row.context_peak_tokens, 100)
    assert.equal(row.turns_count, 5)
    assert.equal(server.sessionList(1)[0].token_used, 390)
    const usageReports = server.requests.filter(
      (item) => item.method === 'POST' && item.path === '/api/usage/report',
    )
    assert.ok(usageReports.length >= 5)
    assert.equal(usageReports.at(-1).body.turns_count, 5)
    assert.equal(usageReports.at(-1).body.input_tokens, 190)
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('recovery of an existing active Codex session resumes the stored thread and delivers pending gate_failed', async () => {
  const temp = setupTemp()
  mkdirSync(temp.stateDir, { recursive: true })
  writeFileSync(
    join(temp.stateDir, 'threads.json'),
    JSON.stringify({ 'codex-recover-1': { threadId: 'thread-recover-old' } }),
  )
  const initiative = makeInitiative({ id: 1, code: 'REQ-CODEX-RECOVER', max_concurrency: 3 })
  const pkg = makeWorkPackage({
    id: 1,
    code: 'WP-RECOVER',
    initiative_id: 1,
    status: 'IN_DEV',
    claimed_harness: 'codex_cli',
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
        harness: 'codex',
        session_id: 'codex-recover-1',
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
    harnessStatus: { seats: { tech_leads: ['codex_cli'] } },
  })
  const worker = createWorker(server, temp)
  try {
    worker.start()
    await waitFor(
      () =>
        server.sessionList(1)[0]?.token_used === 115 &&
        readLog(temp.logPath).some((entry) => entry.event === 'start'),
      { message: 'recovered session resumed and usage folded onto baseline' },
    )
    const start = readLog(temp.logPath).find((entry) => entry.event === 'start')
    assert.equal(start.resume, true)
    assert.equal(start.threadId, 'thread-recover-old')
    assert.ok(start.prompt.includes('[gate_failed]'))
    assert.ok(start.prompt.includes('上次门禁失败'))
    const row = [...server.usageRows.values()][0]
    assert.equal(row.input_tokens, 30)
    assert.equal(row.output_tokens, 10)
    assert.equal(row.cache_read_tokens, 20)
    assert.equal(row.cache_write_tokens, 5)
    assert.equal(row.turns_count, 1)
    assert.equal(row.harness, 'codex_cli')
    assert.equal(server.sessionList(1)[0].token_used, 115)
    const register = server.requests.find(
      (item) =>
        item.method === 'POST' &&
        item.path === '/api/work-packages/1/sessions' &&
        item.body?.action === 'register',
    )
    assert.equal(register, undefined, 'recovered active session is not registered twice')
    const update = server.requests.find(
      (item) =>
        item.method === 'POST' &&
        item.path === '/api/work-packages/1/sessions' &&
        item.body?.action === 'update_usage',
    )
    assert.equal(update.body.session_id, 'codex-recover-1')
    assert.equal(update.body.token_used, 115)
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('waterline rotation: rotation prompt -> hub_save_handoff -> new thread injects latest handoff', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({ id: 1, code: 'REQ-CODEX-ROTATE', max_concurrency: 3 })
  const pkg = makeWorkPackage({
    id: 1,
    code: 'WP-ROTATE',
    initiative_id: 1,
    description: '需要水位接力',
  })
  const worktree = prepareWorktree(initiative, pkg)
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [pkg],
    harnessStatus: { seats: { tech_leads: ['codex_cli'] } },
    config: { handoff_token_threshold: 100, handoff_round_threshold: 3 },
  })
  const worker = createWorker(server, temp, { handoffTokenThreshold: 100 })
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
          rows.some((row) => row.session_id === sessions[1].session_id && row.turns_count === 1) &&
          sessions[1].token_used === 130
        )
      },
      { timeout: 20_000, message: 'rotation relay with successor thread' },
    )
    const sessions = server.sessionList(1)
    assert.equal(sessions.length, 2)
    assert.notEqual(sessions[0].session_id, sessions[1].session_id)
    assert.equal(sessions[0].harness, 'codex')
    assert.equal(sessions[1].harness, 'codex')

    const log = readLog(temp.logPath)
    const starts = log.filter((entry) => entry.event === 'start')
    assert.equal(starts.length, 3)
    assert.equal(starts[0].resume, false)
    assert.equal(starts[1].resume, true)
    assert.equal(starts[1].prompt.includes('[Agent Hub 水位轮转]'), true)
    assert.ok(starts[1].prompt.includes('totalTokens=130'))
    assert.ok(starts[1].prompt.includes('hub_save_handoff'))
    assert.equal(starts[2].resume, false, 'successor starts a brand new Codex thread')
    assert.equal(starts[2].env.AGENT_HUB_SESSION_ID, sessions[1].session_id)
    assert.equal(starts[2].cwd, worktree)
    assert.deepEqual(starts[2].argv.slice(0, 5), [
      'exec',
      '--json',
      '--skip-git-repo-check',
      '--cd',
      worktree,
    ])
    assert.notEqual(starts[2].threadId, starts[0].threadId)
    assert.ok(starts[2].prompt.includes('最新接力单'))
    assert.ok(starts[2].prompt.includes(`轮转交接由 ${sessions[0].session_id} 完成`))
    assert.ok(starts[2].prompt.includes('请新会话继续跑测试并提交'))
    assert.ok(starts[2].prompt.includes('已改文件：src/a.js'))

    const handoffLog = log.find((entry) => entry.event === 'handoff')
    assert.ok(handoffLog, 'fake codex saved a handoff during rotation')
    assert.equal(handoffLog.status, 200)
    const handoffRequest = server.requests.find(
      (item) => item.method === 'POST' && item.path === '/api/work-packages/1/handoffs',
    )
    assert.ok(handoffRequest)
    assert.equal(handoffRequest.body.source_session_id, sessions[0].session_id)

    const rows = [...server.usageRows.values()]
    const firstRow = rows.find((row) => row.session_id === sessions[0].session_id)
    assert.equal(firstRow.harness, 'codex_cli')
    assert.equal(firstRow.input_tokens, 85)
    assert.equal(firstRow.output_tokens, 24)
    assert.equal(firstRow.cache_read_tokens, 35)
    assert.equal(firstRow.cache_write_tokens, 12)
    assert.equal(firstRow.context_peak_tokens, 100)
    assert.equal(firstRow.turns_count, 2)
    assert.equal(firstRow.source, 'exact_events')
    assert.equal(sessions[0].token_used, 156)
    const secondRow = rows.find((row) => row.session_id === sessions[1].session_id)
    assert.equal(secondRow.input_tokens, 70)
    assert.equal(secondRow.output_tokens, 20)
    assert.equal(secondRow.cache_read_tokens, 30)
    assert.equal(secondRow.cache_write_tokens, 10)
    assert.equal(secondRow.turns_count, 1)
    assert.equal(secondRow.harness, 'codex_cli')

    const update = server.requests.find(
      (item) =>
        item.method === 'POST' &&
        item.path === '/api/work-packages/1/sessions' &&
        item.body?.action === 'update_usage' &&
        item.body?.session_id === sessions[0].session_id &&
        item.body?.token_used === 156,
    )
    assert.ok(update, 'first session waterline was updated before rotation')
    const registerSuccessor = server.requests.find(
      (item) =>
        item.method === 'POST' &&
        item.path === '/api/work-packages/1/sessions' &&
        item.body?.action === 'register' &&
        item.body?.session_id === sessions[1].session_id,
    )
    assert.ok(registerSuccessor)

    const saved = JSON.parse(readFileSync(join(temp.stateDir, 'threads.json'), 'utf8'))
    assert.equal(saved[sessions[0].session_id], undefined, 'rotated thread metadata is cleaned')
    assert.equal(saved[sessions[1].session_id].threadId, starts[2].threadId)
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('DONE and CANCELLED gracefully stop live codex children and clean session records', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({ id: 1, code: 'REQ-CODEX-CLOSE', max_concurrency: 3 })
  const pkgOne = makeWorkPackage({
    id: 1,
    code: 'WP-DONE',
    initiative_id: 1,
    description: 'FAKE:HOLD 将完成',
  })
  const pkgTwo = makeWorkPackage({
    id: 2,
    code: 'WP-CANCEL',
    initiative_id: 1,
    description: 'FAKE:HOLD 将取消',
  })
  prepareWorktree(initiative, pkgOne)
  prepareWorktree(initiative, pkgTwo)
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [pkgOne, pkgTwo],
    harnessStatus: { seats: { tech_leads: ['codex_cli'] } },
  })
  const worker = createWorker(server, temp, { shutdownGraceMs: 300 })
  try {
    worker.start()
    await waitFor(
      () =>
        server.sessionList(1).length === 1 &&
        server.sessionList(2).length === 1 &&
        readLog(temp.logPath).filter((entry) => entry.event === 'holding').length >= 2,
      { message: 'both held codex children running' },
    )
    await waitFor(() => server.sessionList(1)[0].token_used === 130 && server.sessionList(2)[0].token_used === 130, {
      message: 'held turns reported usage before termination',
    })
    const holding = readLog(temp.logPath).filter((entry) => entry.event === 'holding')
    const pids = [...new Set(holding.map((entry) => Number(entry.pid)))]
    assert.equal(pids.length, 2)
    for (const pid of pids) assert.equal(isProcessAlive(pid), true)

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
    await waitFor(() => worker.getStatus().sessions.length === 0, {
      message: 'terminal packages removed from worker records',
    })
    for (const pid of pids) {
      await waitFor(() => !isProcessAlive(pid), {
        timeout: 8_000,
        message: `codex child ${pid} reclaimed after terminal state`,
      })
    }
    await delay(120)
    assert.equal(server.sessionList(1).length, 1, 'no successor for DONE package')
    assert.equal(server.sessionList(2).length, 1, 'no successor for CANCELLED package')
    assert.equal(readLog(temp.logPath).filter((entry) => entry.event === 'start').length, 2)
    assert.equal(
      server.requests.some((item) => item.path.endsWith('/handoffs')),
      false,
      'terminal packages never save handoffs',
    )
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('packages claimed by another harness are skipped for claiming and IN_DEV recovery', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({ id: 1, code: 'REQ-CODEX-FOREIGN', max_concurrency: 3 })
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
    description: '不应由 Codex 恢复',
  })
  const ownNull = makeWorkPackage({
    id: 3,
    code: 'WP-OWN-NULL',
    initiative_id: 1,
    claimed_harness: null,
  })
  const ownCodex = makeWorkPackage({
    id: 4,
    code: 'WP-OWN-CODEX',
    initiative_id: 1,
    claimed_harness: 'codex_cli',
  })
  prepareWorktree(initiative, readyForeign)
  const foreignDevPath = prepareWorktree(initiative, inDevForeign)
  inDevForeign.worktree_path = foreignDevPath
  inDevForeign.branch_name = tempBranchFor(initiative, inDevForeign)
  prepareWorktree(initiative, ownNull)
  prepareWorktree(initiative, ownCodex)
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [readyForeign, inDevForeign, ownNull, ownCodex],
    harnessStatus: { seats: { tech_leads: ['codex_cli', 'dsh_desktop'] } },
  })
  const worker = createWorker(server, temp)
  try {
    worker.start()
    await waitFor(
      () =>
        server.sessionList(3).length === 1 &&
        server.sessionList(4).length === 1 &&
        readLog(temp.logPath).filter((entry) => entry.event === 'start').length === 2,
      { message: 'own packages claimed; foreign packages untouched' },
    )
    await delay(120)
    const claims = server.requests.filter(
      (item) => item.method === 'POST' && item.path.endsWith('/claim'),
    )
    assert.deepEqual(
      claims.map((item) => item.path).sort(),
      ['/api/work-packages/3/claim', '/api/work-packages/4/claim'],
    )
    assert.equal(server.findPackage(1).status, 'READY_FOR_DEV')
    assert.equal(server.findPackage(1).claimed_harness, 'dsh_desktop')
    assert.equal(server.findPackage(2).status, 'IN_DEV')
    assert.equal(server.sessionList(1).length, 0)
    assert.equal(server.sessionList(2).length, 0)
    const startPackages = readLog(temp.logPath)
      .filter((entry) => entry.event === 'start')
      .map((entry) => entry.env.AGENT_HUB_WORK_PACKAGE_ID)
      .sort()
    assert.deepEqual(startPackages, ['3', '4'])
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('SSE reconnects with Last-Event-ID and performs a full reconcile', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({ id: 1, code: 'REQ-CODEX-SSE', max_concurrency: 3 })
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [],
    harnessStatus: { seats: { tech_leads: ['codex_cli'] } },
  })
  const worker = createWorker(server, temp, { reconnectBaseDelayMs: 5, reconnectMaxDelayMs: 20 })
  try {
    worker.start()
    await waitFor(() => server.sseConnections.length >= 1 && server.sseClients.length >= 1, {
      message: 'initial SSE connection',
    })
    server.emit({
      initiative_id: 1,
      work_package_id: null,
      event_type: 'noop',
      actor: 'system',
      payload: {},
    })
    await waitFor(() => worker.sse?.cursor >= 1, {
      message: 'worker processed event id 1 and advanced cursor',
    })

    const pkg = makeWorkPackage({
      id: 1,
      code: 'WP-RECONNECT',
      initiative_id: 1,
      description: '重连对账发现的新工作包',
    })
    prepareWorktree(initiative, pkg)
    server.packages.push(pkg)

    const response = server.sseClients[0].res
    response.destroy()
    await waitFor(
      () =>
        server.sseConnections.length >= 2 &&
        server.findPackage(1).status === 'IN_DEV' &&
        readLog(temp.logPath).some((entry) => entry.event === 'start') &&
        server.sessionList(1)[0]?.token_used === 130,
      { timeout: 20_000, message: 'reconnect reconcile claims newly ready package' },
    )
    const second = server.sseConnections[1]
    assert.ok(second.url.includes('client=codex_bridge'))
    assert.equal(second.headers['last-event-id'], '1')
    assert.equal(server.sessionList(1).length, 1)
    const claim = server.requests.find((item) => item.path === '/api/work-packages/1/claim')
    assert.deepEqual(claim.body, { harness: 'codex_cli' })
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test(
  'Windows auto-locates codex.cmd on PATH and preserves exact -c arguments through the cmd fallback',
  { skip: process.platform !== 'win32', timeout: 20_000 },
  async () => {
    const temp = setupTemp()
    const binDir = join(temp.dir, 'npm-bin')
    mkdirSync(binDir, { recursive: true })
    const fakeCmd = join(binDir, 'codex.cmd')
    const stagedFakeCodex = join(binDir, 'fake-codex.mjs')
    writeFileSync(stagedFakeCodex, readFileSync(FAKE_CODEX, 'utf8'), 'utf8')
    writeFileSync(
      fakeCmd,
      `@echo off\r\n"${process.execPath}" "${stagedFakeCodex}" %*\r\n`,
      'utf8',
    )
    const initiative = makeInitiative({ id: 1, code: 'REQ-CODEX-WINCMD', max_concurrency: 3 })
    const pkg = makeWorkPackage({
      id: 1,
      code: 'WP-WINCMD',
      initiative_id: 1,
      description: 'Windows codex.cmd fallback',
    })
    const worktree = prepareWorktree(initiative, pkg)
    const server = await startMockHub({
      initiatives: [initiative],
      packages: [pkg],
      harnessStatus: { seats: { tech_leads: ['codex_cli'] } },
    })
    const worker = createWorker(
      server,
      temp,
      { codexCommand: null, codexCommandArgs: [] },
      {
        platform: 'win32',
        env: {
          ...process.env,
          PATH: `${binDir};${process.env.PATH ?? process.env.Path ?? ''}`,
        },
        exists: existsSync,
        execPath: process.execPath,
      },
    )
    try {
      worker.start()
      await waitFor(
        () =>
          server.sessionList(1)[0]?.token_used === 130 &&
          readLog(temp.logPath).some((entry) => entry.event === 'start'),
        { message: 'worker spawned auto-located codex.cmd wrapper' },
      )
      const session = server.sessionList(1)[0]
      const start = readLog(temp.logPath).find((entry) => entry.event === 'start')
      assert.equal(start.resume, false)
      assert.equal(start.cwd.toLowerCase(), worktree.toLowerCase())
      assert.equal(start.stdinEnded, true)
      assert.deepEqual(start.argv.slice(0, 5), [
        'exec',
        '--json',
        '--skip-git-repo-check',
        '--cd',
        worktree,
      ])
      assert.equal(start.argv.at(-1), '-')
      assert.deepEqual(configPairs(start.argv), [
        'approval_policy="never"',
        'sandbox_mode="workspace-write"',
        `mcp_servers.agent-hub.command=${JSON.stringify(temp.agentHubCommand)}`,
        `mcp_servers.agent-hub.args=${JSON.stringify([
          'mcp',
          '--role',
          'lead',
          '--work-package-id',
          '1',
          '--session-id',
          session.session_id,
          '--url',
          server.url,
        ])}`,
      ])
      assert.ok(start.prompt.includes('[WP-WINCMD]'))
    } finally {
      await worker.stop()
      await server.close()
      temp.cleanup()
    }
  },
)

test(
  'Windows resolves an npm codex.cmd shim to node_modules/@openai/codex/bin/codex.js',
  { skip: process.platform !== 'win32', timeout: 20_000 },
  async () => {
    const temp = setupTemp()
    const prefixDir = join(temp.dir, 'npm-prefix')
    const packageDir = join(prefixDir, 'node_modules', '@openai', 'codex')
    mkdirSync(join(packageDir, 'bin'), { recursive: true })
    writeFileSync(join(prefixDir, 'codex.cmd'), '@echo off\r\n', 'utf8')
    writeFileSync(
      join(packageDir, 'package.json'),
      JSON.stringify({ name: '@openai/codex', type: 'module' }),
      'utf8',
    )
    writeFileSync(
      join(packageDir, 'bin', 'codex.js'),
      readFileSync(FAKE_CODEX, 'utf8'),
      'utf8',
    )
    const initiative = makeInitiative({ id: 1, code: 'REQ-CODEX-WINSHIM', max_concurrency: 3 })
    const pkg = makeWorkPackage({
      id: 1,
      code: 'WP-WINSHIM',
      initiative_id: 1,
      description: 'Windows npm shim resolution',
    })
    prepareWorktree(initiative, pkg)
    const server = await startMockHub({
      initiatives: [initiative],
      packages: [pkg],
      harnessStatus: { seats: { tech_leads: ['codex_cli'] } },
    })
    const worker = createWorker(
      server,
      temp,
      { codexCommand: null, codexCommandArgs: [] },
      {
        platform: 'win32',
        env: { ...process.env, PATH: prefixDir, Path: prefixDir },
        exists: existsSync,
        execPath: process.execPath,
      },
    )
    try {
      worker.start()
      await waitFor(
        () =>
          server.sessionList(1)[0]?.token_used === 130 &&
          readLog(temp.logPath).some((entry) => entry.event === 'start'),
        { message: 'worker spawned npm codex shim via node' },
      )
      const start = readLog(temp.logPath).find((entry) => entry.event === 'start')
      assert.equal(start.resume, false)
      assert.equal(start.argv.at(-1), '-')
      assert.equal(start.argv.includes('--ignore-user-config'), false)
      assert.equal(server.usageRows.size, 1)
    } finally {
      await worker.stop()
      await server.close()
      temp.cleanup()
    }
  },
)

test('initiative delivery_harnesses pre-filters claims and initiative_routing_updated rebalances', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({
    id: 1,
    code: 'REQ-CODEX-ROUTING',
    max_concurrency: 3,
    delivery_harnesses: ['dsh_desktop', 'pi_agent'],
  })
  const pkg = makeWorkPackage({
    id: 1,
    code: 'WP-ROUTING',
    initiative_id: 1,
    description: 'routing prefilter',
  })
  prepareWorktree(initiative, pkg)
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [pkg],
    harnessStatus: { seats: { tech_leads: ['codex_cli', 'dsh_desktop'] } },
  })
  const worker = createWorker(server, temp)
  try {
    worker.start()
    await waitFor(
      () =>
        server.sseClients.length >= 1 &&
        server.requests.some(
          (item) => item.method === 'GET' && item.path === '/api/harness/status',
        ),
      { message: 'initial reconcile and SSE connection' },
    )
    await delay(120)
    assert.equal(
      server.requests.filter((item) => item.method === 'POST' && item.path.endsWith('/claim'))
        .length,
      0,
      'initiative routing snapshot excludes codex_cli; no /claim may be issued',
    )
    assert.equal(server.findPackage(1).status, 'READY_FOR_DEV')
    assert.equal(readLog(temp.logPath).length, 0, 'no codex child may be spawned before routing allows it')

    server.findInitiative(1).delivery_harnesses = ['codex_cli']
    server.emit({
      initiative_id: 1,
      work_package_id: null,
      event_type: 'initiative_routing_updated',
      actor: 'owner',
      payload: {
        code: initiative.code,
        delivery_harnesses: ['codex_cli'],
        previous: { delivery_harnesses: ['dsh_desktop', 'pi_agent'] },
      },
    })
    await waitFor(
      () =>
        server.findPackage(1).status === 'IN_DEV' &&
        server.sessionList(1).length === 1 &&
        server.sessionList(1)[0].token_used === 130 &&
        readLog(temp.logPath).some((entry) => entry.event === 'start'),
      { message: 'initiative_routing_updated must reconcile and claim for the newly allowed harness' },
    )
    const claims = server.requests.filter(
      (item) => item.method === 'POST' && item.path.endsWith('/claim'),
    )
    assert.deepEqual(
      claims.map((item) => item.path),
      ['/api/work-packages/1/claim'],
    )
    assert.deepEqual(claims[0].body, { harness: 'codex_cli' })
    assert.equal(server.findPackage(1).claimed_harness, 'codex_cli')
    assert.equal(server.sseConnections.length, 1)
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('missing or empty initiative delivery_harnesses keeps backward-compatible Codex claims', async () => {
  for (const delivery_harnesses of [undefined, [], null]) {
    const name = delivery_harnesses === undefined ? 'missing' : JSON.stringify(delivery_harnesses)
    const temp = setupTemp()
    const initiative = makeInitiative({
      id: 1,
      code: 'REQ-CODEX-LEGACY',
      max_concurrency: 3,
      delivery_harnesses,
    })
    const pkg = makeWorkPackage({
      id: 1,
      code: 'WP-ROUTING-LEGACY',
      initiative_id: 1,
      description: 'legacy routing snapshot',
    })
    prepareWorktree(initiative, pkg)
    const server = await startMockHub({
      initiatives: [initiative],
      packages: [pkg],
      harnessStatus: { seats: { tech_leads: ['codex_cli'] } },
    })
    const worker = createWorker(server, temp)
    try {
      worker.start()
      await waitFor(
        () =>
          server.findPackage(1).status === 'IN_DEV' &&
          server.sessionList(1).length === 1 &&
          server.sessionList(1)[0].token_used === 130 &&
          readLog(temp.logPath).some((entry) => entry.event === 'start'),
        { message: `${name}: legacy routing snapshot must still claim` },
      )
      const claims = server.requests.filter(
        (item) => item.method === 'POST' && item.path.endsWith('/claim'),
      )
      assert.equal(claims.length, 1, name)
      assert.deepEqual(claims[0].body, { harness: 'codex_cli' }, name)
    } finally {
      await worker.stop()
      await server.close()
      temp.cleanup()
    }
  }
})
