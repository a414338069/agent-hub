import test from 'node:test'
import assert from 'node:assert/strict'
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync, mkdirSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  DEFAULT_CONFIG,
  loadWorkerConfig,
  normalizeConfig,
  normalizeEffort,
  normalizeModel,
  normalizeSandboxMode,
} from '../lib/config.js'
import {
  JsonlDecoder,
  buildCodexConfigArgs,
  buildExecArgs,
  buildResumeArgs,
  resolveCodexLaunch,
  threadIdFromEvent,
  usageFromEvent,
} from '../lib/codex-runner.js'
import {
  buildRotationText,
  buildTaskText,
  latestDecisionDirective,
  UNATTENDED_SYSTEM_PROMPT,
} from '../lib/messages.js'
import { SseParser, buildEventsUrl } from '../lib/sse.js'
import {
  CodexUsageReporter,
  UsageFolder,
  bucketsOfCodexUsage,
  formatModel,
} from '../lib/usage.js'
import { ThreadStateStore } from '../worker.mjs'

function silentLogger() {
  return { debug() {}, warn() {}, error() {}, log() {} }
}

test('JsonlDecoder splits strictly on LF, tolerates CRLF, and preserves UTF-8/U+2028/U+2029', () => {
  const records = []
  const errors = []
  const decoder = new JsonlDecoder((record) => records.push(record), {
    onError: (error, line) => errors.push({ error, line }),
  })
  const line1 = Buffer.from(
    '{"type":"item","text":"中文\\u2028实际行分隔符\u2028和\u2029以及😀"}',
    'utf8',
  )
  // Split inside the multi-byte Chinese character and inside the emoji.
  decoder.feed(line1.subarray(0, 14))
  decoder.feed(line1.subarray(14, line1.length - 2))
  decoder.feed(line1.subarray(line1.length - 2))
  decoder.feed(Buffer.from('\r\n'))
  decoder.feed(Buffer.from('not-json\n'))
  decoder.feed(Buffer.from('{"type":"b"}')) // no trailing LF, flushed by end()
  decoder.end()

  assert.equal(errors.length, 1)
  assert.match(errors[0].line, /not-json/)
  assert.equal(records.length, 2)
  assert.equal(records[0].type, 'item')
  assert.ok(records[0].text.includes('中文'))
  assert.ok(records[0].text.includes('\u2028'))
  assert.ok(records[0].text.includes('\u2029'))
  assert.ok(records[0].text.includes('😀'))
  assert.deepEqual(records[1], { type: 'b' })
})

test('JsonlDecoder does not treat U+2028/U+2029 as line separators', () => {
  const records = []
  const decoder = new JsonlDecoder((record) => records.push(record))
  // A single JSON string containing literal U+2028/U+2029 must decode as one
  // record, with no LF terminator until the end of the whole object.
  decoder.feed(Buffer.from('{"type":"x","text":"a\u2028b\u2029c"}\n', 'utf8'))
  decoder.end()
  assert.deepEqual(records, [{ type: 'x', text: 'a\u2028b\u2029c' }])
})

test('config normalization maps Codex model/effort/sandbox/command options', () => {
  assert.equal(normalizeModel('  gpt-5-codex '), 'gpt-5-codex')
  assert.equal(normalizeModel({ model: 'o4-mini' }), 'o4-mini')
  assert.equal(normalizeModel('  '), null)
  assert.throws(() => normalizeModel({ model: '' }), /model\.model/)
  assert.equal(normalizeEffort(' HIGH '), 'HIGH')
  assert.equal(normalizeEffort(''), null)
  assert.throws(() => normalizeEffort('high effort'), /whitespace/)
  assert.equal(normalizeSandboxMode(null), 'workspace-write')
  assert.equal(normalizeSandboxMode('read-only'), 'read-only')
  assert.throws(() => normalizeSandboxMode('workspace write'), /whitespace/)

  const worker = loadWorkerConfig(
    {
      AGENT_HUB_BASE_URL: 'http://127.0.0.1:9999/',
      AGENT_HUB_CODEX_MODEL: 'gpt-5-codex',
      AGENT_HUB_CODEX_EFFORT: 'medium',
      AGENT_HUB_CODEX_SANDBOX_MODE: 'read-only',
      AGENT_HUB_CODEX_CMD: '/custom/codex',
      AGENT_HUB_CODEX_CMD_ARGS: '["--wrapper", "fake"]',
      AGENT_HUB_CLI_PATH: '/custom/agent-hub',
      AGENT_HUB_CODEX_STATE_DIR: '/tmp/codex-state',
      AGENT_HUB_HANDOFF_TOKEN_THRESHOLD: '1234',
      AGENT_HUB_GATE_ECHO_MS: '0',
    },
    ['--effort', 'high', '--sandbox', 'workspace-write'],
  )
  assert.equal(worker.baseUrl, 'http://127.0.0.1:9999')
  assert.equal(worker.model, 'gpt-5-codex')
  assert.equal(worker.effort, 'high')
  assert.equal(worker.sandboxMode, 'workspace-write')
  assert.equal(worker.codexCommand, '/custom/codex')
  assert.deepEqual(worker.codexCommandArgs, ['--wrapper', 'fake'])
  assert.equal(worker.agentHubCommand, '/custom/agent-hub')
  assert.equal(worker.stateDir, '/tmp/codex-state')
  assert.equal(worker.handoffTokenThreshold, 1234)
  assert.equal(worker.gateEchoWindowMs, 0)

  // Generic runner environment variables are accepted as fallbacks.
  const generic = loadWorkerConfig({
    AGENT_HUB_URL: 'http://127.0.0.1:7788',
    AGENT_HUB_MODEL: 'runner-model',
    AGENT_HUB_THINKING_EFFORT: 'low',
    AGENT_HUB_PERMISSION_MODE: 'danger-full-access',
  })
  assert.equal(generic.model, 'runner-model')
  assert.equal(generic.effort, 'low')
  assert.equal(generic.sandboxMode, 'danger-full-access')
  assert.equal(generic.agentHubCommand, DEFAULT_CONFIG.agentHubCommand)
  assert.equal(generic.stateDir, DEFAULT_CONFIG.stateDir)

  assert.throws(() => loadWorkerConfig({}, ['--bogus']), /unknown worker option/)
  assert.deepEqual(loadWorkerConfig({}, ['--help']), { help: true })
  assert.throws(
    () => loadWorkerConfig({ AGENT_HUB_CODEX_CMD_ARGS: 'not-json' }),
    /JSON string array/,
  )
  assert.throws(() => normalizeConfig({ baseUrl: 'ftp://example' }), /http or https/)
})

test('first exec and resume arguments follow the Codex CLI 0.180.0 contract', () => {
  const agentHubCommand = 'C:\\Program Files\\Agent Hub\\agent-hub.exe'
  const common = {
    sandboxMode: 'workspace-write',
    agentHubCommand,
    workPackageId: 37,
    sessionId: 'codex-37-session',
    hubUrl: 'http://127.0.0.1:7788',
    worktreePath: 'C:\\worktrees\\WP-037',
    model: 'gpt-5-codex',
    effort: 'high',
  }
  const execArgs = buildExecArgs(common)
  assert.deepEqual(execArgs.slice(0, 5), [
    'exec',
    '--json',
    '--skip-git-repo-check',
    '--cd',
    'C:\\worktrees\\WP-037',
  ])
  assert.equal(execArgs.at(-1), '-')
  assert.equal(execArgs.includes('--ignore-user-config'), false)
  const pairs = []
  for (let index = 5; index < execArgs.length - 1; index += 1) {
    if (execArgs[index] === '-c') {
      pairs.push(execArgs[index + 1])
      index += 1
    } else {
      pairs.push(`${execArgs[index]} ${execArgs[index + 1]}`)
      index += 1
    }
  }
  assert.deepEqual(pairs, [
    'approval_policy="never"',
    'sandbox_mode="workspace-write"',
    'mcp_servers.agent-hub.command="C:\\\\Program Files\\\\Agent Hub\\\\agent-hub.exe"',
    'mcp_servers.agent-hub.args=["mcp","--role","lead","--work-package-id","37","--session-id","codex-37-session","--url","http://127.0.0.1:7788"]',
    '-m gpt-5-codex',
    '--effort high',
  ])

  // Optional model/effort are omitted when unset, sandbox defaults to workspace-write.
  const minimal = buildCodexConfigArgs({
    workPackageId: 7,
    sessionId: 'sid',
    hubUrl: 'http://127.0.0.1:1',
    agentHubCommand: 'agent-hub',
  })
  assert.deepEqual(minimal, [
    '-c',
    'approval_policy="never"',
    '-c',
    'sandbox_mode="workspace-write"',
    '-c',
    'mcp_servers.agent-hub.command="agent-hub"',
    '-c',
    'mcp_servers.agent-hub.args=["mcp","--role","lead","--work-package-id","7","--session-id","sid","--url","http://127.0.0.1:1"]',
  ])

  const resumeArgs = buildResumeArgs({ ...common, threadId: 'thread-123' })
  assert.deepEqual(resumeArgs.slice(0, 5), [
    'exec',
    'resume',
    'thread-123',
    '--json',
    '--skip-git-repo-check',
  ])
  assert.equal(resumeArgs.includes('--cd'), false)
  assert.equal(resumeArgs.includes('--ignore-user-config'), false)
  assert.equal(resumeArgs.at(-1), '-')
  assert.ok(resumeArgs.includes('approval_policy="never"'))
  assert.ok(resumeArgs.includes('-m'))
  assert.ok(resumeArgs.includes('--effort'))
  assert.throws(() => buildResumeArgs({ ...common, threadId: null }), /threadId is required/)
  assert.equal(threadIdFromEvent({ type: 'thread.started', thread_id: 't-1' }), 't-1')
  assert.equal(threadIdFromEvent({ type: 'turn.started' }), null)
  assert.deepEqual(usageFromEvent({ type: 'turn.completed', usage: { input_tokens: 1 } }), {
    input_tokens: 1,
  })
  assert.equal(usageFromEvent({ type: 'turn.started' }), null)
})

test('resolveCodexLaunch locates codex.exe / codex.cmd shims and honors AGENT_HUB_CODEX_CMD override', () => {
  const root = mkdtempSync(join(tmpdir(), 'codex-hub-bridge-launch-'))
  try {
    const dir = join(root, 'npm')
    mkdirSync(join(dir, 'node_modules', '@openai', 'codex', 'bin'), { recursive: true })
    writeFileSync(join(dir, 'codex.cmd'), '@echo off\r\n')
    writeFileSync(join(dir, 'node_modules', '@openai', 'codex', 'bin', 'codex.js'), '')
    const env = { PATH: dir, Path: dir, ComSpec: 'C:\\Windows\\System32\\cmd.exe' }
    const exists = (path) => existsSync(path)

    // A codex.cmd npm shim resolves to node + @openai/codex/bin/codex.js.
    const shim = resolveCodexLaunch(
      { codexCommand: null, codexCommandArgs: [] },
      { platform: 'win32', env, exists, execPath: 'C:\\node\\node.exe' },
    )
    assert.equal(shim.command, 'C:\\node\\node.exe')
    assert.deepEqual(shim.prefixArgs, [join(dir, 'node_modules', '@openai', 'codex', 'bin', 'codex.js')])
    assert.equal(shim.via, 'node-shim')

    // A real codex.exe on PATH wins over codex.cmd.
    writeFileSync(join(dir, 'codex.exe'), '')
    const exe = resolveCodexLaunch(
      { codexCommand: null, codexCommandArgs: [] },
      { platform: 'win32', env, exists, execPath: 'C:\\node\\node.exe' },
    )
    assert.equal(exe.command, join(dir, 'codex.exe'))
    assert.deepEqual(exe.prefixArgs, [])
    assert.equal(exe.via, 'direct')

    // Without a resolvable shim, fall back to cmd.exe /d /s /c with verbatim args.
    const bareDir = join(root, 'bare')
    mkdirSync(bareDir)
    writeFileSync(join(bareDir, 'codex.cmd'), '@echo off\r\n')
    const wrapped = resolveCodexLaunch(
      { codexCommand: join(bareDir, 'codex.cmd'), codexCommandArgs: ['--flag'] },
      { platform: 'win32', env: { ...env, PATH: bareDir }, exists, execPath: 'C:\\node\\node.exe' },
    )
    assert.equal(wrapped.command, 'C:\\Windows\\System32\\cmd.exe')
    assert.equal(wrapped.windowsVerbatimArguments, true)
    assert.deepEqual(wrapped.prefixArgs.slice(0, 3), ['/d', '/s', '/c'])
    assert.ok(wrapped.prefixArgs[3].startsWith('""'))
    assert.ok(wrapped.prefixArgs[3].includes('codex.cmd'))
    assert.ok(wrapped.prefixArgs[3].includes('--flag'))

    // Explicit override runs directly (or through node for a .js entry).
    const explicit = resolveCodexLaunch(
      { codexCommand: '/opt/custom/codex', codexCommandArgs: ['--x'] },
      { platform: 'linux', env: { PATH: '' }, exists: () => false, execPath: '/usr/bin/node' },
    )
    assert.deepEqual(explicit, {
      command: '/opt/custom/codex',
      prefixArgs: ['--x'],
      via: 'direct',
    })
    const explicitNode = resolveCodexLaunch(
      { codexCommand: '/opt/codex.js', codexCommandArgs: [] },
      { platform: 'linux', env: { PATH: '' }, exists: () => true, execPath: '/usr/bin/node' },
    )
    assert.deepEqual(explicitNode, {
      command: '/usr/bin/node',
      prefixArgs: ['/opt/codex.js'],
      via: 'node',
    })

    // Non-Windows PATH lookup finds the plain executable.
    const linuxBin = join(root, 'bin')
    mkdirSync(linuxBin)
    writeFileSync(join(linuxBin, 'codex'), '')
    const linux = resolveCodexLaunch(
      { codexCommand: null, codexCommandArgs: [] },
      { platform: 'linux', env: { PATH: linuxBin }, exists, execPath: '/usr/bin/node' },
    )
    assert.equal(linux.command, join(linuxBin, 'codex'))
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('task text puts the latest decision directive at the very top and includes feedback', () => {
  const workPackage = {
    id: 37,
    code: 'WP-037',
    title: '测试工作包',
    status: 'IN_DEV',
    initiative_id: 9,
    worktree_path: '/tmp/worktree',
    branch_name: 'hub-wp/REQ-1/WP-037',
    description: '实现功能',
    scope: 'codex-hub-bridge/**',
    non_goals: '不要越界',
    verify_cmd: 'node --test',
  }
  const events = [
    { event_type: 'review_rejected', payload: { comment: '旧意见' } },
    {
      event_type: 'decision_resolved',
      payload: { comment: '按方案 B 执行', code: 'DEC-001', action: 'resume', status: 'IN_DEV' },
    },
  ]
  assert.deepEqual(latestDecisionDirective(events), {
    comment: '按方案 B 执行',
    code: 'DEC-001',
    action: 'resume',
    status: 'IN_DEV',
  })
  const text = buildTaskText({ workPackage, events })
  assert.ok(text.startsWith('【最新裁决指令（必须优先执行）】\n裁决意见：按方案 B 执行'))
  assert.ok(text.includes('裁决单 DEC-001'))
  assert.ok(text.includes('[review_rejected]'))
  assert.ok(text.includes('[decision_resolved]'))
  assert.ok(text.includes('禁止调用 ask_user_question'))
  assert.ok(UNATTENDED_SYSTEM_PROMPT.includes('hub_get_context'))

  const rotation = buildRotationText({
    workPackage: { code: 'WP-037' },
    tokenUsed: 400000,
    rounds: 3,
    threshold: '400000 tokens / 3 rounds',
  })
  assert.ok(rotation.startsWith('[Agent Hub 水位轮转] [WP-037]'))
  assert.ok(rotation.includes('hub_save_handoff'))
  assert.ok(rotation.includes('totalTokens=400000'))
})

test('Codex usage folds non-cached input, output, cache read and cache write without double counting reasoning', () => {
  const usageA = {
    input_tokens: 100,
    cached_input_tokens: 30,
    cache_write_input_tokens: 10,
    output_tokens: 20,
    reasoning_output_tokens: 7,
  }
  assert.deepEqual(bucketsOfCodexUsage(usageA), {
    inputTokens: 70,
    outputTokens: 20,
    cacheReadTokens: 30,
    cacheWriteTokens: 10,
    contextTokens: 100,
  })
  // Cached tokens can exceed input in malformed fixtures; non-cached clamps at 0.
  assert.equal(
    bucketsOfCodexUsage({ input_tokens: 5, cached_input_tokens: 9 }).inputTokens,
    0,
  )

  const folder = new UsageFolder()
  folder.add({ key: 'turn-1', turn: 'turn-1', model: 'gpt-5-codex', usage: usageA })
  folder.add({
    key: 'turn-2',
    turn: 'turn-2',
    model: 'gpt-5-codex',
    usage: {
      input_tokens: 50,
      cached_input_tokens: 20,
      cache_write_input_tokens: 5,
      output_tokens: 10,
      reasoning_output_tokens: 3,
    },
  })
  // Re-adding the same turn key replaces, never double counts.
  folder.add({
    key: 'turn-2',
    turn: 'turn-2',
    model: 'gpt-5-codex',
    usage: {
      input_tokens: 50,
      cached_input_tokens: 20,
      cache_write_input_tokens: 5,
      output_tokens: 10,
      reasoning_output_tokens: 3,
    },
  })
  assert.equal(folder.totalTokens(), 100 + 30 + 50 + 15)
  assert.deepEqual(folder.rows(), [
    {
      model: 'gpt-5-codex',
      input_tokens: 100,
      output_tokens: 30,
      cache_read_tokens: 50,
      cache_write_tokens: 15,
      context_peak_tokens: 100,
      turns_count: 2,
    },
  ])
  assert.equal(formatModel('openai', 'gpt-5-codex'), 'openai/gpt-5-codex')
  assert.equal(formatModel(null, 'gpt-5-codex'), 'gpt-5-codex')
})

test('CodexUsageReporter posts cumulative exact_events rows and syncs session token_used', async () => {
  const calls = []
  const client = {
    async post(path, body) {
      calls.push({ path, body })
      if (path === '/api/usage/report') return { ...body }
      if (path.endsWith('/sessions')) return { ok: true }
      throw new Error(`unexpected ${path}`)
    },
  }
  const reporter = new CodexUsageReporter({ client, logger: silentLogger() })
  await reporter.record({
    workPackageId: 37,
    initiativeId: 9,
    sessionId: 'codex-session-1',
    model: 'gpt-5-codex',
    usage: {
      input_tokens: 100,
      cached_input_tokens: 30,
      cache_write_input_tokens: 10,
      output_tokens: 20,
      reasoning_output_tokens: 7,
    },
    turnKey: 't1',
  })
  await reporter.record({
    workPackageId: 37,
    initiativeId: 9,
    sessionId: 'codex-session-1',
    model: 'gpt-5-codex',
    usage: {
      input_tokens: 50,
      cached_input_tokens: 20,
      cache_write_input_tokens: 5,
      output_tokens: 10,
      reasoning_output_tokens: 3,
    },
    turnKey: 't2',
  })
  // A repeat of the same cumulative report remains idempotent on the hub
  // (the payload is a cumulative upsert, not an increment).
  await reporter.report({ workPackageId: 37, initiativeId: 9, sessionId: 'codex-session-1' })
  const reports = calls.filter((call) => call.path === '/api/usage/report').map((call) => call.body)
  assert.equal(reports.length, 3)
  const last = reports.at(-1)
  assert.equal(last.harness, 'codex_cli')
  assert.equal(last.seat, 'lead')
  assert.equal(last.source, 'exact_events')
  assert.equal(last.model, 'gpt-5-codex')
  assert.equal(last.input_tokens, 100)
  assert.equal(last.output_tokens, 30)
  assert.equal(last.cache_read_tokens, 50)
  assert.equal(last.cache_write_tokens, 15)
  assert.equal(last.context_peak_tokens, 100)
  assert.equal(last.turns_count, 2)
  assert.equal(reporter.totalTokens('codex-session-1'), 195)

  const synced = await reporter.syncSessionToken({
    workPackageId: 37,
    sessionId: 'codex-session-1',
    tokenUsed: 195,
  })
  assert.equal(synced, true)
  const sessionCall = calls.find((call) => call.path === '/api/work-packages/37/sessions')
  assert.deepEqual(sessionCall.body, {
    action: 'update_usage',
    session_id: 'codex-session-1',
    token_used: 195,
  })
})

test('SSE URL carries client=codex_bridge and parser handles chunked frames', () => {
  const url = new URL(buildEventsUrl('http://127.0.0.1:7788/proxy?token=abc', 'codex_bridge'))
  assert.equal(url.pathname, '/proxy/api/events')
  assert.equal(url.searchParams.get('client'), 'codex_bridge')
  assert.equal(url.searchParams.get('token'), 'abc')
  assert.equal(
    new URL(buildEventsUrl('http://127.0.0.1:7788')).searchParams.get('client'),
    'codex_bridge',
  )

  const events = []
  const parser = new SseParser((event) => events.push(event))
  parser.feed(': keep-alive\n\nid: 7\ndata: {"a":1}\n')
  parser.feed('data: line2\n\n')
  parser.end()
  assert.equal(events.length, 1)
  assert.equal(events[0].id, '7')
  assert.equal(events[0].data, '{"a":1}\nline2')
})

test('ThreadStateStore persists thread ids by session and tolerates corrupt state', () => {
  const dir = mkdtempSync(join(tmpdir(), 'codex-hub-bridge-thread-store-'))
  try {
    const store = new ThreadStateStore(dir, silentLogger())
    assert.equal(store.get('s1'), null)
    store.set('s1', 'thread-1')
    store.set('s2', 'thread-2')
    const reloaded = new ThreadStateStore(dir, silentLogger())
    assert.equal(reloaded.get('s1'), 'thread-1')
    assert.equal(reloaded.get('s2'), 'thread-2')
    reloaded.delete('s1')
    const afterDelete = new ThreadStateStore(dir, silentLogger())
    assert.equal(afterDelete.get('s1'), null)
    assert.equal(afterDelete.get('s2'), 'thread-2')

    writeFileSync(join(dir, 'threads.json'), '{not-json')
    const corrupt = new ThreadStateStore(dir, silentLogger())
    assert.equal(corrupt.get('s2'), null)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('package metadata is zero-dependency and ships no node_modules', () => {
  const root = fileURLToPath(new URL('..', import.meta.url))
  assert.equal(existsSync(join(root, 'node_modules')), false)
  const pkg = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'))
  assert.equal(pkg.name, 'codex-hub-bridge')
  assert.equal(pkg.type, 'module')
  assert.equal(pkg.private, true)
  assert.ok(pkg.engines.node.includes('24'))
  assert.ok(!pkg.dependencies || Object.keys(pkg.dependencies).length === 0)
})
