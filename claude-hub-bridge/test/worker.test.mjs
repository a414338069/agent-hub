import test from 'node:test'
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  ClaudeBridgeWorker,
  claimedByClaude,
  initiativeAllowsHarness,
  isClaudeSessionHarness,
} from '../worker.mjs'
import {
  makeInitiative,
  makeTimelineEvent,
  makeWorkPackage,
  startMockHub,
  tempBranchFor,
  worktreePathFor,
} from './support/mock-hub.mjs'

const FAKE_CLAUDE = fileURLToPath(new URL('./fixtures/fake-claude.mjs', import.meta.url))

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
  const dir = mkdtempSync(join(tmpdir(), 'claude-hub-bridge-test-'))
  return {
    dir,
    stateDir: join(dir, 'state'),
    mcpTempDir: join(dir, 'tmp'),
    claudeStateDir: join(dir, 'fake-claude-state'),
    logPath: join(dir, 'fake-claude.log'),
    agentHubCommand: join(dir, 'fake bin', 'agent-hub.exe'),
    cleanup() {
      killFakeClaudeChildren(this.logPath)
      rmSync(dir, { recursive: true, force: true })
    },
  }
}

function collectFiles(root) {
  const files = []
  const walk = (path) => {
    let entries
    try {
      entries = readdirSync(path, { withFileTypes: true })
    } catch {
      return
    }
    for (const entry of entries) {
      const child = join(path, entry.name)
      if (entry.isDirectory()) walk(child)
      else if (entry.isFile()) files.push(child)
    }
  }
  walk(root)
  return files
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

function killFakeClaudeChildren(logPath) {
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
  return new ClaudeBridgeWorker({
    config: {
      baseUrl: server.url,
      claudeCommand: process.execPath,
      claudeCommandArgs: [FAKE_CLAUDE],
      stateDir: temp.stateDir,
      tempDir: temp.mcpTempDir,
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
        FAKE_CLAUDE_LOG: temp.logPath,
        FAKE_CLAUDE_STATE_DIR: temp.claudeStateDir,
      },
      ...runtimeOverrides,
    },
  })
}

function optionValue(argv, flag) {
  const index = argv.indexOf(flag)
  return index >= 0 && index + 1 < argv.length ? argv[index + 1] : null
}

function assertClaudeArgvPrefix(argv, mcpConfigPath) {
  assert.deepEqual(argv.slice(0, 7), [
    '-p',
    '--output-format',
    'stream-json',
    '--verbose',
    '--strict-mcp-config',
    '--mcp-config',
    mcpConfigPath,
  ])
  assert.equal(argv[7], '--permission-mode')
  assert.ok(argv[9] === '--disallowedTools')
  assert.equal(argv[10], 'AskUserQuestion')
  assert.equal(argv[11], '--append-system-prompt')
  assert.ok(argv[12].includes('hub_get_context'))
  assert.ok(argv[12].includes('禁止调用 AskUserQuestion'))
}

function assertRestrictedMcpConfig(start, { workPackageId, sessionId, hubUrl, agentHubCommand }) {
  assert.equal(start.mcpConfigText.endsWith('\n'), true)
  const parsed = JSON.parse(start.mcpConfigText)
  assert.deepEqual(parsed, {
    mcpServers: {
      'agent-hub': {
        command: agentHubCommand,
        args: [
          'mcp',
          '--role',
          'lead',
          '--work-package-id',
          String(workPackageId),
          '--session-id',
          sessionId,
          '--url',
          hubUrl,
        ],
      },
    },
  })
  assert.deepEqual(Object.keys(parsed.mcpServers), ['agent-hub'])
}

async function waitMcpCleanup(temp, start, message = 'temporary MCP config cleaned') {
  await waitFor(
    () => {
      if (start?.mcpConfigPath && existsSync(start.mcpConfigPath)) return false
      return collectFiles(temp.mcpTempDir).length === 0
    },
    { message },
  )
}

test('claimedByClaude/isClaudeSessionHarness helpers accept own attribution only', () => {
  assert.equal(claimedByClaude({ claimed_harness: null }), true)
  assert.equal(claimedByClaude({ claimed_harness: '' }), true)
  assert.equal(claimedByClaude({ claimed_harness: 'claude_code' }), true)
  assert.equal(claimedByClaude({ claimed_harness: ' CLAUDE_CODE ' }), true)
  assert.equal(claimedByClaude({ claimed_harness: 'dsh_desktop' }), false)
  assert.equal(claimedByClaude({ claimed_harness: 'pi_agent' }), false)
  assert.equal(claimedByClaude({ claimed_harness: 'codex_cli' }), false)
  assert.equal(isClaudeSessionHarness('claude'), true)
  assert.equal(isClaudeSessionHarness('claude_code'), true)
  assert.equal(isClaudeSessionHarness('claude_bridge'), true)
  assert.equal(isClaudeSessionHarness(null), true)
  assert.equal(isClaudeSessionHarness('pi'), false)
  assert.equal(isClaudeSessionHarness('dsh'), false)
  assert.equal(isClaudeSessionHarness('codex'), false)
})

test('claiming requires claude_code in seats.tech_leads with legacy fallback and harness attribution', async () => {
  const scenarios = [
    {
      name: 'listed with dsh_desktop',
      harnessStatus: { seats: { tech_leads: ['dsh_desktop', 'claude_code'] } },
      expectClaim: true,
    },
    {
      name: 'excluded from tech_leads',
      harnessStatus: { seats: { tech_leads: ['dsh_desktop', 'pi_agent', 'codex_cli'] } },
      expectClaim: false,
    },
    {
      name: 'empty tech_leads',
      harnessStatus: { seats: { tech_leads: [] } },
      expectClaim: false,
    },
    {
      name: 'legacy single tech_lead=claude_code',
      harnessStatus: { seats: { tech_lead: 'claude_code' } },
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
    const initiative = makeInitiative({ id: 1, code: 'REQ-CLAUDE', max_concurrency: 3 })
    const pkg = makeWorkPackage({
      id: 1,
      code: 'WP-CLAIM',
      initiative_id: 1,
      description: '普通工作包',
      scope: 'claude-hub-bridge/**',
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
          server.sessionList(1)[0].token_used === 160 &&
          readLog(temp.logPath).some((entry) => entry.event === 'start'),
        { message: `${scenario.name}: claimed and first turn completed` },
      )
      const start = readLog(temp.logPath).find((entry) => entry.event === 'start')
      await waitMcpCleanup(temp, start)
      assert.equal(server.sseConnections.at(-1).url.includes('client=claude_bridge'), true)
      const claim = server.requests.find((item) => item.path === '/api/work-packages/1/claim')
      assert.deepEqual(claim.body, { harness: 'claude_code' }, scenario.name)
      assert.equal(server.findPackage(1).claimed_harness, 'claude_code', scenario.name)
      const session = server.sessionList(1)[0]
      assert.equal(session.seat, 'lead', scenario.name)
      assert.equal(session.status, 'ACTIVE', scenario.name)
      assert.equal(session.harness, 'claude', scenario.name)
      assert.equal(start.resume, false, scenario.name)
      assert.equal(start.cwd, server.findPackage(1).worktree_path, scenario.name)
      assert.equal(start.stdinEnded, true, scenario.name)
      assert.ok(start.stdinMs < 5_000, `${scenario.name}: stdin must not wait for a timeout`)
      assert.equal(start.env.AGENT_HUB_SESSION_ID, session.session_id, scenario.name)
      assert.equal(start.strictMcpConfig, true, scenario.name)
      assertClaudeArgvPrefix(start.argv, start.mcpConfigPath)
      assert.equal(start.argv.includes('--resume'), false, scenario.name)
      assert.equal(start.permissionMode, 'bypassPermissions', scenario.name)
      assertRestrictedMcpConfig(start, {
        workPackageId: 1,
        sessionId: session.session_id,
        hubUrl: server.url,
        agentHubCommand: temp.agentHubCommand,
      })
      assert.ok(
        start.mcpConfigPath.startsWith(temp.mcpTempDir),
        `${scenario.name}: MCP config must live in temp dir, got ${start.mcpConfigPath}`,
      )
      assert.ok(
        !start.mcpConfigPath.startsWith(server.findPackage(1).worktree_path),
        `${scenario.name}: MCP config must never be written inside the worktree`,
      )
      assert.ok(start.prompt.includes('[WP-CLAIM]'), scenario.name)
      assert.ok(start.prompt.includes('改动边界：claude-hub-bridge/**'), scenario.name)
      assert.ok(start.prompt.includes('禁止触碰：不要越界'), scenario.name)
      assert.ok(start.prompt.includes('验收命令：node --test'), scenario.name)
      assert.ok(start.prompt.includes('hub_get_context'), scenario.name)
      assert.ok(start.prompt.includes('禁止调用 AskUserQuestion'), scenario.name)
    } finally {
      await worker.stop()
      await server.close()
      temp.cleanup()
    }
  }
})

test('first run: strict MCP isolation, stdin closed immediately, assistant usage ignored, exact 4-bucket usage', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({ id: 1, code: 'REQ-CLAUDE', max_concurrency: 3 })
  const pkg = makeWorkPackage({
    id: 1,
    code: 'WP-EXEC',
    initiative_id: 1,
    description: 'FAKE:EXEC 实现首次执行',
    scope: 'claude-hub-bridge/**',
    non_goals: '不访问真实 ~/.claude',
    verify_cmd: 'node --test claude-hub-bridge/test/*.test.mjs',
  })
  const worktree = prepareWorktree(initiative, pkg)
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [pkg],
    harnessStatus: { seats: { tech_leads: ['dsh_desktop', 'claude_code'] } },
  })
  const worker = createWorker(server, temp, {
    model: 'claude-opus-4-1',
    effort: 'high',
  })
  try {
    worker.start()
    await waitFor(
      () =>
        server.usageRows.size === 1 &&
        server.sessionList(1)[0]?.token_used === 160 &&
        readLog(temp.logPath).some((entry) => entry.event === 'start'),
      { message: 'first claude run usage and token_used' },
    )
    const session = server.sessionList(1)[0]
    const start = readLog(temp.logPath).find((entry) => entry.event === 'start')
    await waitMcpCleanup(temp, start)
    assert.equal(start.resume, false)
    assert.equal(start.sessionId, `fake-claude-session-${start.pid}`)
    assert.equal(start.cwd, worktree)
    assert.equal(start.stdinEnded, true)
    assert.ok(start.stdinMs < 5_000, `stdin closure waited too long: ${start.stdinMs}ms`)
    assertClaudeArgvPrefix(start.argv, start.mcpConfigPath)
    assert.equal(start.argv[8], 'bypassPermissions')
    const modelIndex = start.argv.indexOf('--model')
    assert.ok(modelIndex > 0)
    assert.equal(start.argv[modelIndex + 1], 'claude-opus-4-1')
    const effortIndex = start.argv.indexOf('--effort')
    assert.ok(effortIndex > 0)
    assert.equal(start.argv[effortIndex + 1], 'high')
    assert.equal(start.argv.includes('--resume'), false)
    assert.ok(start.prompt.includes('[WP-EXEC]'))
    assert.ok(start.prompt.includes('FAKE:EXEC 实现首次执行'))
    assert.ok(start.prompt.includes('hub_get_context'))
    assert.ok(start.prompt.includes('禁止调用 AskUserQuestion'))
    assert.ok(start.systemPrompt.includes('Claude Code 托管交付模式'))
    assert.ok(start.systemPrompt.includes('hub_submit'))
    assert.deepEqual(Object.keys(start.mcpConfig.mcpServers), ['agent-hub'])
    assertRestrictedMcpConfig(start, {
      workPackageId: 1,
      sessionId: session.session_id,
      hubUrl: server.url,
      agentHubCommand: temp.agentHubCommand,
    })

    const rows = [...server.usageRows.values()]
    assert.equal(rows.length, 1)
    const row = rows[0]
    assert.equal(row.work_package_id, 1)
    assert.equal(row.initiative_id, 1)
    assert.equal(row.seat, 'lead')
    assert.equal(row.harness, 'claude_code')
    assert.equal(row.session_id, session.session_id)
    assert.equal(row.model, 'claude-opus-4-1')
    assert.equal(row.input_tokens, 100, 'inputTokens is already non-cached')
    assert.equal(row.output_tokens, 20, 'thinkingTokens is already included in outputTokens')
    assert.equal(row.cache_read_tokens, 30)
    assert.equal(row.cache_write_tokens, 10)
    assert.equal(row.context_peak_tokens, 140, 'input + cache read + cache write')
    assert.equal(row.turns_count, 1)
    assert.equal(row.source, 'exact_events')
    assert.equal(session.token_used, 160)
    assert.ok(row.input_tokens !== 999999, 'assistant.message.usage must be ignored')

    const report = server.requests.find(
      (item) => item.method === 'POST' && item.path === '/api/usage/report',
    )
    assert.equal(report.body.harness, 'claude_code')
    assert.equal(report.body.seat, 'lead')
    assert.equal(report.body.source, 'exact_events')
    assert.equal(report.body.session_id, session.session_id)
    const update = server.requests.find(
      (item) =>
        item.method === 'POST' &&
        item.path === '/api/work-packages/1/sessions' &&
        item.body?.action === 'update_usage',
    )
    assert.equal(update.body.session_id, session.session_id)
    assert.equal(update.body.token_used, 160)

    const status = worker.getStatus()
    assert.equal(status.sessions.length, 1)
    assert.equal(status.sessions[0].sessionId, session.session_id)
    assert.equal(status.sessions[0].claudeSessionId, start.sessionId)
    assert.equal(status.sessions[0].totalTokens, 160)
    const stateFile = join(temp.stateDir, 'sessions.json')
    await waitFor(() => existsSync(stateFile), { message: 'claude session metadata file' })
    const saved = JSON.parse(readFileSync(stateFile, 'utf8'))
    assert.equal(saved[session.session_id].claudeSessionId, start.sessionId)
    assert.equal(existsSync(start.mcpConfigPath), false, 'temporary MCP config must be removed')
    assert.equal(collectFiles(temp.mcpTempDir).length, 0, 'no temporary MCP files may remain')
    assert.equal(collectFiles(worktree).length, 0, 'the bridge must never write into the worktree')
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('resume continuations: decision top, review_rejected/gate_failed/merge_conflict and cumulative 4 buckets', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({ id: 1, code: 'REQ-CLAUDE', max_concurrency: 3 })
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
    harnessStatus: { seats: { tech_leads: ['claude_code'] } },
  })
  const worker = createWorker(server, temp)
  try {
    worker.start()
    await waitFor(
      () =>
        server.sessionList(1).length === 1 &&
        server.sessionList(1)[0].token_used === 160 &&
        readLog(temp.logPath).filter((entry) => entry.event === 'start').length === 1,
      { message: 'initial turn' },
    )
    const session = server.sessionList(1)[0]
    const sessionId = session.session_id
    const firstStart = readLog(temp.logPath).find((entry) => entry.event === 'start')
    const claudeSessionId = firstStart.sessionId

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
      245,
    )
    let starts = readLog(temp.logPath).filter((entry) => entry.event === 'start')
    assert.equal(starts[1].resume, true)
    assert.equal(starts[1].resumedSessionId, claudeSessionId)
    assert.ok(
      starts[1].prompt.startsWith('【最新裁决指令（必须优先执行）】\n裁决意见：按裁决方案 B 执行'),
      'latest decision directive must be rendered at the very top',
    )
    assert.ok(starts[1].prompt.includes('裁决单 DEC-007'))
    assert.ok(starts[1].prompt.includes('[WP-CONT]'))
    let row = [...server.usageRows.values()][0]
    assert.equal(row.input_tokens, 150)
    assert.equal(row.output_tokens, 30)
    assert.equal(row.cache_read_tokens, 50)
    assert.equal(row.cache_write_tokens, 15)
    assert.equal(row.turns_count, 2)
    assert.equal(row.harness, 'claude_code')

    await emitAndWait(
      {
        event_type: 'review_rejected',
        payload: { comment: '请补充边界测试' },
      },
      3,
      3,
      330,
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
      415,
    )
    starts = readLog(temp.logPath).filter((entry) => entry.event === 'start')
    assert.ok(starts[3].prompt.includes('[merge_conflict]'))
    assert.ok(starts[3].prompt.includes('集成分支冲突'))

    // Wait until the previous one-shot run has fully exited: a gate_failed
    // frame arriving while claude is still busy is the hub_submit echo and is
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
      500,
    )
    starts = readLog(temp.logPath).filter((entry) => entry.event === 'start')
    assert.ok(starts[4].prompt.includes('[gate_failed]'))
    assert.ok(starts[4].prompt.includes('外部门禁失败'))

    for (const start of starts.slice(1)) {
      assert.equal(start.resume, true)
      assert.equal(start.resumedSessionId, claudeSessionId)
      assert.equal(start.cwd, worktree)
      assertClaudeArgvPrefix(start.argv, start.mcpConfigPath)
      assert.equal(start.argv.at(-2), '--resume')
      assert.equal(start.argv.at(-1), claudeSessionId)
      assert.equal(start.strictMcpConfig, true)
      assertRestrictedMcpConfig(start, {
        workPackageId: 1,
        sessionId,
        hubUrl: server.url,
        agentHubCommand: temp.agentHubCommand,
      })
    }
    await waitMcpCleanup(temp, starts.at(-1))

    assert.equal(server.sessionList(1).length, 1, 'continuations reuse the same hub session')
    assert.equal(server.sessionList(1)[0].harness, 'claude')
    assert.equal(server.usageRows.size, 1, 'cumulative report upserts one ledger row per model')
    row = [...server.usageRows.values()][0]
    assert.equal(row.input_tokens, 300, 'resume snapshots replace, never add')
    assert.equal(row.output_tokens, 60)
    assert.equal(row.cache_read_tokens, 110)
    assert.equal(row.cache_write_tokens, 30)
    assert.equal(row.context_peak_tokens, 440)
    assert.equal(row.turns_count, 5)
    assert.equal(server.sessionList(1)[0].token_used, 500)
    const usageReports = server.requests.filter(
      (item) => item.method === 'POST' && item.path === '/api/usage/report',
    )
    assert.ok(usageReports.length >= 5)
    assert.equal(usageReports.at(-1).body.turns_count, 5)
    assert.equal(usageReports.at(-1).body.input_tokens, 300)
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('result.usage fallback accumulates per invocation when modelUsage is missing', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({ id: 1, code: 'REQ-CLAUDE-FALLBACK', max_concurrency: 3 })
  const pkg = makeWorkPackage({
    id: 1,
    code: 'WP-FALLBACK',
    initiative_id: 1,
    description: 'FAKE:NO_MODEL_USAGE 代理下缺少 modelUsage',
  })
  prepareWorktree(initiative, pkg)
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [pkg],
    harnessStatus: { seats: { tech_leads: ['claude_code'] } },
  })
  const worker = createWorker(server, temp)
  try {
    worker.start()
    await waitFor(
      () =>
        [...server.usageRows.values()].some(
          (row) => row.turns_count === 1 && server.sessionList(1)[0]?.token_used === 160,
        ),
      { message: 'fallback usage first result' },
    )
    let row = [...server.usageRows.values()][0]
    assert.equal(row.model, 'claude-sonnet-4-5-20250929')
    assert.equal(row.input_tokens, 100)
    assert.equal(row.output_tokens, 20, 'thinking_tokens must not be added again')
    assert.equal(row.cache_read_tokens, 30)
    assert.equal(row.cache_write_tokens, 10)
    assert.equal(row.context_peak_tokens, 140)
    assert.equal(row.turns_count, 1)
    assert.equal(row.harness, 'claude_code')
    assert.equal(row.source, 'exact_events')

    server.emit({
      initiative_id: 1,
      work_package_id: 1,
      actor: 'system',
      event_type: 'review_rejected',
      payload: { comment: '继续补测试' },
    })
    await waitFor(
      () =>
        [...server.usageRows.values()].some(
          (item) => item.turns_count === 2 && server.sessionList(1)[0]?.token_used === 245,
        ),
      { message: 'fallback usage accumulated across resume' },
    )
    row = [...server.usageRows.values()][0]
    assert.equal(row.input_tokens, 150)
    assert.equal(row.output_tokens, 30)
    assert.equal(row.cache_read_tokens, 50)
    assert.equal(row.cache_write_tokens, 15)
    assert.equal(row.context_peak_tokens, 140, 'peak of prompt contexts 140 and 75')
    assert.equal(row.turns_count, 2)
    const starts = readLog(temp.logPath).filter((entry) => entry.event === 'start')
    assert.equal(starts.length, 2)
    assert.equal(starts[1].resume, true)
    await waitMcpCleanup(temp, starts.at(-1))
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('recovery of an existing active Claude session resumes the stored session id and delivers pending gate_failed', async () => {
  const temp = setupTemp()
  mkdirSync(temp.stateDir, { recursive: true })
  writeFileSync(
    join(temp.stateDir, 'sessions.json'),
    JSON.stringify({ 'claude-recover-1': { claudeSessionId: 'claude-cli-recover-old' } }),
  )
  const initiative = makeInitiative({ id: 1, code: 'REQ-CLAUDE-RECOVER', max_concurrency: 3 })
  const pkg = makeWorkPackage({
    id: 1,
    code: 'WP-RECOVER',
    initiative_id: 1,
    status: 'IN_DEV',
    claimed_harness: 'claude_code',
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
        harness: 'claude',
        session_id: 'claude-recover-1',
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
    harnessStatus: { seats: { tech_leads: ['claude_code'] } },
  })
  const worker = createWorker(server, temp)
  try {
    worker.start()
    await waitFor(
      () =>
        server.sessionList(1)[0]?.token_used === 210 &&
        readLog(temp.logPath).some((entry) => entry.event === 'start'),
      { message: 'recovered session resumed and usage folded onto baseline' },
    )
    const start = readLog(temp.logPath).find((entry) => entry.event === 'start')
    assert.equal(start.resume, true)
    assert.equal(start.resumedSessionId, 'claude-cli-recover-old')
    assert.equal(start.argv.at(-2), '--resume')
    assert.equal(start.argv.at(-1), 'claude-cli-recover-old')
    assert.equal(start.env.AGENT_HUB_SESSION_ID, 'claude-recover-1')
    assert.ok(start.prompt.includes('[gate_failed]'))
    assert.ok(start.prompt.includes('上次门禁失败'))
    const row = [...server.usageRows.values()][0]
    assert.equal(row.input_tokens, 100)
    assert.equal(row.output_tokens, 20)
    assert.equal(row.cache_read_tokens, 30)
    assert.equal(row.cache_write_tokens, 10)
    assert.equal(row.turns_count, 1)
    assert.equal(row.harness, 'claude_code')
    assert.equal(server.sessionList(1)[0].token_used, 210)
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
    assert.equal(update.body.session_id, 'claude-recover-1')
    assert.equal(update.body.token_used, 210)
    await waitMcpCleanup(temp, start)
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('waterline rotation: rotation prompt -> hub_save_handoff -> new Claude session injects latest handoff', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({ id: 1, code: 'REQ-CLAUDE-ROTATE', max_concurrency: 3 })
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
    harnessStatus: { seats: { tech_leads: ['claude_code'] } },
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
          sessions[1].token_used === 160
        )
      },
      { timeout: 20_000, message: 'rotation relay with successor Claude session' },
    )
    const sessions = server.sessionList(1)
    assert.equal(sessions.length, 2)
    assert.notEqual(sessions[0].session_id, sessions[1].session_id)
    assert.equal(sessions[0].harness, 'claude')
    assert.equal(sessions[1].harness, 'claude')

    const starts = readLog(temp.logPath).filter((entry) => entry.event === 'start')
    assert.equal(starts.length, 3)
    assert.equal(starts[0].resume, false)
    assert.equal(starts[1].resume, true)
    assert.equal(starts[1].resumedSessionId, starts[0].sessionId)
    assert.equal(starts[1].prompt.includes('[Agent Hub 水位轮转]'), true)
    assert.ok(starts[1].prompt.includes('totalTokens=160'))
    assert.ok(starts[1].prompt.includes('hub_save_handoff'))
    assert.equal(starts[2].resume, false, 'successor starts a brand new Claude session')
    assert.equal(starts[2].argv.includes('--resume'), false)
    assert.equal(starts[2].env.AGENT_HUB_SESSION_ID, sessions[1].session_id)
    assert.equal(starts[2].cwd, worktree)
    assertClaudeArgvPrefix(starts[2].argv, starts[2].mcpConfigPath)
    assert.notEqual(starts[2].sessionId, starts[0].sessionId)
    assert.ok(starts[2].prompt.includes('最新接力单'))
    assert.ok(starts[2].prompt.includes(`轮转交接由 ${sessions[0].session_id} 完成`))
    assert.ok(starts[2].prompt.includes('请新会话继续跑测试并提交'))
    assert.ok(starts[2].prompt.includes('已改文件：src/a.js'))
    assertRestrictedMcpConfig(starts[2], {
      workPackageId: 1,
      sessionId: sessions[1].session_id,
      hubUrl: server.url,
      agentHubCommand: temp.agentHubCommand,
    })

    const log = readLog(temp.logPath)
    const handoffLog = log.find((entry) => entry.event === 'handoff')
    assert.ok(handoffLog, 'fake claude saved a handoff during rotation')
    assert.equal(handoffLog.status, 200)
    const handoffRequest = server.requests.find(
      (item) => item.method === 'POST' && item.path === '/api/work-packages/1/handoffs',
    )
    assert.ok(handoffRequest)
    assert.equal(handoffRequest.body.source_session_id, sessions[0].session_id)

    const rows = [...server.usageRows.values()]
    const firstRow = rows.find((row) => row.session_id === sessions[0].session_id)
    assert.equal(firstRow.harness, 'claude_code')
    assert.equal(firstRow.input_tokens, 120)
    assert.equal(firstRow.output_tokens, 24)
    assert.equal(firstRow.cache_read_tokens, 35)
    assert.equal(firstRow.cache_write_tokens, 12)
    assert.equal(firstRow.context_peak_tokens, 167)
    assert.equal(firstRow.turns_count, 2)
    assert.equal(firstRow.source, 'exact_events')
    assert.equal(sessions[0].token_used, 191)
    const secondRow = rows.find((row) => row.session_id === sessions[1].session_id)
    assert.equal(secondRow.input_tokens, 100)
    assert.equal(secondRow.output_tokens, 20)
    assert.equal(secondRow.cache_read_tokens, 30)
    assert.equal(secondRow.cache_write_tokens, 10)
    assert.equal(secondRow.context_peak_tokens, 140)
    assert.equal(secondRow.turns_count, 1)
    assert.equal(secondRow.harness, 'claude_code')

    const update = server.requests.find(
      (item) =>
        item.method === 'POST' &&
        item.path === '/api/work-packages/1/sessions' &&
        item.body?.action === 'update_usage' &&
        item.body?.session_id === sessions[0].session_id &&
        item.body?.token_used === 191,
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

    const saved = JSON.parse(readFileSync(join(temp.stateDir, 'sessions.json'), 'utf8'))
    assert.equal(saved[sessions[0].session_id], undefined, 'rotated session metadata is cleaned')
    assert.equal(saved[sessions[1].session_id].claudeSessionId, starts[2].sessionId)
    await waitMcpCleanup(temp, starts.at(-1), 'rotation leaves no temporary MCP files')
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('DONE and CANCELLED gracefully stop live claude children, clean temp MCP files and session records', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({ id: 1, code: 'REQ-CLAUDE-CLOSE', max_concurrency: 3 })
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
    harnessStatus: { seats: { tech_leads: ['claude_code'] } },
  })
  const worker = createWorker(server, temp, { shutdownGraceMs: 300 })
  try {
    worker.start()
    await waitFor(
      () =>
        server.sessionList(1).length === 1 &&
        server.sessionList(2).length === 1 &&
        readLog(temp.logPath).filter((entry) => entry.event === 'holding').length >= 2,
      { message: 'both held claude children running' },
    )
    await waitFor(
      () => server.sessionList(1)[0].token_used === 160 && server.sessionList(2)[0].token_used === 160,
      { message: 'held turns reported usage before termination' },
    )
    const starts = readLog(temp.logPath).filter((entry) => entry.event === 'start')
    assert.equal(starts.length, 2)
    for (const start of starts) {
      assert.equal(
        existsSync(start.mcpConfigPath),
        true,
        'temporary MCP config must exist while the child is running',
      )
      assert.equal(start.stdinEnded, true)
    }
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
        message: `claude child ${pid} reclaimed after terminal state`,
      })
    }
    await waitMcpCleanup(temp, null, 'terminal packages clean temporary MCP files')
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

test('packages claimed by another harness or with a non-Claude active lead session are skipped', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({ id: 1, code: 'REQ-CLAUDE-FOREIGN', max_concurrency: 4 })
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
    description: '不应由 Claude 恢复',
  })
  const ownNull = makeWorkPackage({
    id: 3,
    code: 'WP-OWN-NULL',
    initiative_id: 1,
    claimed_harness: null,
  })
  const ownClaude = makeWorkPackage({
    id: 4,
    code: 'WP-OWN-CLAUDE',
    initiative_id: 1,
    claimed_harness: 'claude_code',
  })
  const foreignSession = makeWorkPackage({
    id: 5,
    code: 'WP-FOREIGN-SESSION',
    initiative_id: 1,
    status: 'IN_DEV',
    claimed_harness: null,
    description: '已有非 Claude ACTIVE 会话',
  })
  prepareWorktree(initiative, readyForeign)
  const foreignDevPath = prepareWorktree(initiative, inDevForeign)
  inDevForeign.worktree_path = foreignDevPath
  inDevForeign.branch_name = tempBranchFor(initiative, inDevForeign)
  prepareWorktree(initiative, ownNull)
  prepareWorktree(initiative, ownClaude)
  const foreignSessionPath = prepareWorktree(initiative, foreignSession)
  foreignSession.worktree_path = foreignSessionPath
  foreignSession.branch_name = tempBranchFor(initiative, foreignSession)
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [readyForeign, inDevForeign, ownNull, ownClaude, foreignSession],
    sessions: [
      {
        work_package_id: 5,
        seq: 1,
        harness: 'dsh',
        session_id: 'dsh-active-1',
        seat: 'lead',
        status: 'ACTIVE',
        token_used: 10,
        rounds_in_session: 0,
        started_at: 500,
        ended_at: null,
      },
    ],
    harnessStatus: { seats: { tech_leads: ['claude_code', 'dsh_desktop'] } },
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
    for (const claim of claims) assert.deepEqual(claim.body, { harness: 'claude_code' })
    assert.equal(server.findPackage(1).status, 'READY_FOR_DEV')
    assert.equal(server.findPackage(1).claimed_harness, 'dsh_desktop')
    assert.equal(server.findPackage(2).status, 'IN_DEV')
    assert.equal(server.sessionList(1).length, 0)
    assert.equal(server.sessionList(2).length, 0)
    assert.equal(server.sessionList(5).length, 1, 'non-Claude active session stays untouched')
    assert.equal(server.sessionList(5)[0].session_id, 'dsh-active-1')
    assert.equal(server.sessionList(5)[0].token_used, 10)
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
  const initiative = makeInitiative({ id: 1, code: 'REQ-CLAUDE-SSE', max_concurrency: 3 })
  const server = await startMockHub({
    initiatives: [initiative],
    packages: [],
    harnessStatus: { seats: { tech_leads: ['claude_code'] } },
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
        server.sessionList(1)[0]?.token_used === 160,
      { timeout: 20_000, message: 'reconnect reconcile claims newly ready package' },
    )
    const second = server.sseConnections[1]
    assert.ok(second.url.includes('client=claude_bridge'))
    assert.equal(second.headers['last-event-id'], '1')
    assert.equal(server.sessionList(1).length, 1)
    const claim = server.requests.find((item) => item.path === '/api/work-packages/1/claim')
    assert.deepEqual(claim.body, { harness: 'claude_code' })
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test(
  'Windows auto-locates claude.cmd on PATH and preserves exact arguments through the cmd fallback',
  { skip: process.platform !== 'win32', timeout: 20_000 },
  async () => {
    const temp = setupTemp()
    const binDir = join(temp.dir, 'npm-bin')
    mkdirSync(binDir, { recursive: true })
    const fakeCmd = join(binDir, 'claude.cmd')
    const stagedFakeClaude = join(binDir, 'fake-claude.mjs')
    writeFileSync(stagedFakeClaude, readFileSync(FAKE_CLAUDE, 'utf8'), 'utf8')
    writeFileSync(
      fakeCmd,
      `@echo off\r\n"${process.execPath}" "${stagedFakeClaude}" %*\r\n`,
      'utf8',
    )
    const initiative = makeInitiative({ id: 1, code: 'REQ-CLAUDE-WINCMD', max_concurrency: 3 })
    const pkg = makeWorkPackage({
      id: 1,
      code: 'WP-WINCMD',
      initiative_id: 1,
      description: 'Windows claude.cmd fallback',
    })
    const worktree = prepareWorktree(initiative, pkg)
    const server = await startMockHub({
      initiatives: [initiative],
      packages: [pkg],
      harnessStatus: { seats: { tech_leads: ['claude_code'] } },
    })
    const worker = createWorker(
      server,
      temp,
      { claudeCommand: null, claudeCommandArgs: [] },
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
          server.sessionList(1)[0]?.token_used === 160 &&
          readLog(temp.logPath).some((entry) => entry.event === 'start'),
        { message: 'worker spawned auto-located claude.cmd wrapper' },
      )
      const session = server.sessionList(1)[0]
      const start = readLog(temp.logPath).find((entry) => entry.event === 'start')
      await waitMcpCleanup(temp, start)
      assert.equal(start.resume, false)
      assert.equal(start.cwd.toLowerCase(), worktree.toLowerCase())
      assert.equal(start.stdinEnded, true)
      assertClaudeArgvPrefix(start.argv, start.mcpConfigPath)
      assertRestrictedMcpConfig(start, {
        workPackageId: 1,
        sessionId: session.session_id,
        hubUrl: server.url,
        agentHubCommand: temp.agentHubCommand,
      })
      assert.ok(start.prompt.includes('[WP-WINCMD]'))
      assert.equal(server.usageRows.size, 1)
    } finally {
      await worker.stop()
      await server.close()
      temp.cleanup()
    }
  },
)

test(
  'Windows resolves an npm claude.cmd shim to node_modules/@anthropic-ai/claude-code/cli.js',
  { skip: process.platform !== 'win32', timeout: 20_000 },
  async () => {
    const temp = setupTemp()
    const prefixDir = join(temp.dir, 'npm-prefix')
    const packageDir = join(prefixDir, 'node_modules', '@anthropic-ai', 'claude-code')
    mkdirSync(packageDir, { recursive: true })
    writeFileSync(join(prefixDir, 'claude.cmd'), '@echo off\r\n', 'utf8')
    writeFileSync(
      join(packageDir, 'package.json'),
      JSON.stringify({ name: '@anthropic-ai/claude-code', type: 'module' }),
      'utf8',
    )
    writeFileSync(join(packageDir, 'cli.js'), readFileSync(FAKE_CLAUDE, 'utf8'), 'utf8')
    const initiative = makeInitiative({ id: 1, code: 'REQ-CLAUDE-WINSHIM', max_concurrency: 3 })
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
      harnessStatus: { seats: { tech_leads: ['claude_code'] } },
    })
    const worker = createWorker(
      server,
      temp,
      { claudeCommand: null, claudeCommandArgs: [] },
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
          server.sessionList(1)[0]?.token_used === 160 &&
          readLog(temp.logPath).some((entry) => entry.event === 'start'),
        { message: 'worker spawned npm claude shim via node' },
      )
      const start = readLog(temp.logPath).find((entry) => entry.event === 'start')
      await waitMcpCleanup(temp, start)
      assert.equal(start.resume, false)
      assertClaudeArgvPrefix(start.argv, start.mcpConfigPath)
      assert.equal(server.usageRows.size, 1)
    } finally {
      await worker.stop()
      await server.close()
      temp.cleanup()
    }
  },
)

test('initiativeAllowsHarness admits missing/empty lists and only listed harnesses', () => {
  assert.equal(initiativeAllowsHarness({}, 'claude_code'), true)
  assert.equal(initiativeAllowsHarness({ delivery_harnesses: null }, 'claude_code'), true)
  assert.equal(initiativeAllowsHarness({ delivery_harnesses: [] }, 'claude_code'), true)
  assert.equal(
    initiativeAllowsHarness({ delivery_harnesses: ['dsh_desktop', 'pi_agent'] }, 'claude_code'),
    false,
  )
  assert.equal(
    initiativeAllowsHarness({ delivery_harnesses: ['dsh_desktop', 'claude_code'] }, 'claude_code'),
    true,
  )
  assert.equal(
    initiativeAllowsHarness({ delivery_harnesses: [' CLAUDE_CODE '] }, 'claude_code'),
    true,
  )
  assert.equal(
    initiativeAllowsHarness({ delivery_harnesses: ['codex_cli'] }, 'claude_code'),
    false,
  )
})

test('initiative delivery_harnesses pre-filters claims and initiative_routing_updated rebalances', async () => {
  const temp = setupTemp()
  const initiative = makeInitiative({
    id: 1,
    code: 'REQ-CLAUDE-ROUTING',
    max_concurrency: 3,
    delivery_harnesses: ['dsh_desktop', 'codex_cli'],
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
    harnessStatus: { seats: { tech_leads: ['claude_code', 'dsh_desktop'] } },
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
      'initiative routing snapshot excludes claude_code; no /claim may be issued',
    )
    assert.equal(server.findPackage(1).status, 'READY_FOR_DEV')
    assert.equal(readLog(temp.logPath).length, 0, 'no claude child may be spawned before routing allows it')

    server.findInitiative(1).delivery_harnesses = ['claude_code']
    server.emit({
      initiative_id: 1,
      work_package_id: null,
      event_type: 'initiative_routing_updated',
      actor: 'owner',
      payload: {
        code: initiative.code,
        delivery_harnesses: ['claude_code'],
        previous: { delivery_harnesses: ['dsh_desktop', 'codex_cli'] },
      },
    })
    await waitFor(
      () =>
        server.findPackage(1).status === 'IN_DEV' &&
        server.sessionList(1).length === 1 &&
        server.sessionList(1)[0].token_used === 160 &&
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
    assert.deepEqual(claims[0].body, { harness: 'claude_code' })
    assert.equal(server.findPackage(1).claimed_harness, 'claude_code')
    assert.equal(server.sseConnections.length, 1)
    const start = readLog(temp.logPath).find((entry) => entry.event === 'start')
    await waitMcpCleanup(temp, start)
  } finally {
    await worker.stop()
    await server.close()
    temp.cleanup()
  }
})

test('missing or empty initiative delivery_harnesses keeps backward-compatible Claude claims', async () => {
  for (const delivery_harnesses of [undefined, [], null]) {
    const name = delivery_harnesses === undefined ? 'missing' : JSON.stringify(delivery_harnesses)
    const temp = setupTemp()
    const initiative = makeInitiative({
      id: 1,
      code: 'REQ-CLAUDE-LEGACY',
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
      harnessStatus: { seats: { tech_leads: ['claude_code'] } },
    })
    const worker = createWorker(server, temp)
    try {
      worker.start()
      await waitFor(
        () =>
          server.findPackage(1).status === 'IN_DEV' &&
          server.sessionList(1).length === 1 &&
          server.sessionList(1)[0].token_used === 160 &&
          readLog(temp.logPath).some((entry) => entry.event === 'start'),
        { message: `${name}: legacy routing snapshot must still claim` },
      )
      const claims = server.requests.filter(
        (item) => item.method === 'POST' && item.path.endsWith('/claim'),
      )
      assert.equal(claims.length, 1, name)
      assert.deepEqual(claims[0].body, { harness: 'claude_code' }, name)
    } finally {
      await worker.stop()
      await server.close()
      temp.cleanup()
    }
  }
})
