import test from 'node:test'
import assert from 'node:assert/strict'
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
  DEFAULT_CONFIG,
  loadWorkerConfig,
  normalizeConfig,
  normalizeEffort,
  normalizeModel,
  normalizePermissionMode,
} from '../lib/config.js'
import {
  ClaudeProcess,
  JsonlDecoder,
  buildClaudeArgs,
  buildMcpConfig,
  claudeMcpArgs,
  modelFromInitEvent,
  resolveClaudeLaunch,
  resultUsageFromEvent,
  sessionIdFromEvent,
  writeMcpConfigFile,
} from '../lib/claude-runner.js'
import {
  UNATTENDED_SYSTEM_PROMPT,
  buildRotationText,
  buildTaskText,
  latestDecisionDirective,
} from '../lib/messages.js'
import { SseParser, buildEventsUrl } from '../lib/sse.js'
import {
  ClaudeUsageFolder,
  ClaudeUsageReporter,
  bucketsOfClaudeUsage,
  formatModel,
} from '../lib/usage.js'
import { ClaudeSessionStore } from '../worker.mjs'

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
    '{"type":"assistant","text":"中文\\u2028实际行分隔符\u2028和\u2029以及😀"}',
    'utf8',
  )
  // Split inside the multi-byte Chinese character and inside the emoji.
  decoder.feed(line1.subarray(0, 16))
  decoder.feed(line1.subarray(16, line1.length - 2))
  decoder.feed(line1.subarray(line1.length - 2))
  decoder.feed(Buffer.from('\r\n'))
  decoder.feed(Buffer.from('not-json\n'))
  decoder.feed(Buffer.from('{"type":"b"}')) // no trailing LF, flushed by end()
  decoder.end()

  assert.equal(errors.length, 1)
  assert.match(errors[0].line, /not-json/)
  assert.equal(records.length, 2)
  assert.equal(records[0].type, 'assistant')
  assert.ok(records[0].text.includes('中文'))
  assert.ok(records[0].text.includes('\u2028'))
  assert.ok(records[0].text.includes('\u2029'))
  assert.ok(records[0].text.includes('😀'))
  assert.deepEqual(records[1], { type: 'b' })
})

test('JsonlDecoder does not treat U+2028/U+2029 as line separators', () => {
  const records = []
  const decoder = new JsonlDecoder((record) => records.push(record))
  decoder.feed(Buffer.from('{"type":"x","text":"a\u2028b\u2029c"}\n', 'utf8'))
  decoder.end()
  assert.deepEqual(records, [{ type: 'x', text: 'a\u2028b\u2029c' }])
})

test('config normalization maps Claude model/effort/permission mode/command options', () => {
  assert.equal(normalizeModel('  claude-opus-4-1 '), 'claude-opus-4-1')
  assert.equal(normalizeModel({ model: 'claude-sonnet-4-5' }), 'claude-sonnet-4-5')
  assert.equal(normalizeModel('  '), null)
  assert.throws(() => normalizeModel({ model: '' }), /model\.model/)
  assert.equal(normalizeEffort(' HIGH '), 'HIGH')
  assert.equal(normalizeEffort(''), null)
  assert.throws(() => normalizeEffort('high effort'), /whitespace/)
  assert.equal(normalizePermissionMode(null), 'bypassPermissions')
  assert.equal(normalizePermissionMode(undefined), 'bypassPermissions')
  assert.equal(normalizePermissionMode('acceptEdits'), 'acceptEdits')
  assert.equal(normalizePermissionMode('auto'), 'auto')
  assert.equal(normalizePermissionMode('dontAsk'), 'dontAsk')
  assert.throws(() => normalizePermissionMode('accept edits'), /whitespace/)

  const worker = loadWorkerConfig(
    {
      AGENT_HUB_BASE_URL: 'http://127.0.0.1:9999/',
      AGENT_HUB_CLAUDE_MODEL: 'claude-opus-4-1',
      AGENT_HUB_CLAUDE_EFFORT: 'medium',
      AGENT_HUB_CLAUDE_PERMISSION_MODE: 'acceptEdits',
      AGENT_HUB_CLAUDE_CMD: '/custom/claude',
      AGENT_HUB_CLAUDE_CMD_ARGS: '["--wrapper", "fake"]',
      AGENT_HUB_CLI_PATH: '/custom/agent-hub',
      AGENT_HUB_CLAUDE_STATE_DIR: '/tmp/claude-state',
      AGENT_HUB_CLAUDE_TEMP_DIR: '/tmp/claude-tmp',
      AGENT_HUB_HANDOFF_TOKEN_THRESHOLD: '1234',
      AGENT_HUB_GATE_ECHO_MS: '0',
    },
    ['--effort', 'high', '--permission-mode', 'dontAsk'],
  )
  assert.equal(worker.baseUrl, 'http://127.0.0.1:9999')
  assert.equal(worker.model, 'claude-opus-4-1')
  assert.equal(worker.effort, 'high')
  assert.equal(worker.permissionMode, 'dontAsk')
  assert.equal(worker.claudeCommand, '/custom/claude')
  assert.deepEqual(worker.claudeCommandArgs, ['--wrapper', 'fake'])
  assert.equal(worker.agentHubCommand, '/custom/agent-hub')
  assert.equal(worker.stateDir, '/tmp/claude-state')
  assert.equal(worker.tempDir, '/tmp/claude-tmp')
  assert.equal(worker.handoffTokenThreshold, 1234)
  assert.equal(worker.gateEchoWindowMs, 0)

  // Generic runner environment variables are accepted as fallbacks.
  const generic = loadWorkerConfig({
    AGENT_HUB_URL: 'http://127.0.0.1:7788',
    AGENT_HUB_MODEL: 'runner-model',
    AGENT_HUB_THINKING_EFFORT: 'low',
    AGENT_HUB_PERMISSION_MODE: 'auto',
  })
  assert.equal(generic.model, 'runner-model')
  assert.equal(generic.effort, 'low')
  assert.equal(generic.permissionMode, 'auto')
  assert.equal(generic.agentHubCommand, DEFAULT_CONFIG.agentHubCommand)
  assert.equal(generic.stateDir, DEFAULT_CONFIG.stateDir)
  assert.equal(generic.tempDir, DEFAULT_CONFIG.tempDir)
  assert.equal(DEFAULT_CONFIG.permissionMode, 'bypassPermissions')

  assert.throws(() => loadWorkerConfig({}, ['--bogus']), /unknown worker option/)
  assert.deepEqual(loadWorkerConfig({}, ['--help']), { help: true })
  assert.throws(
    () => loadWorkerConfig({ AGENT_HUB_CLAUDE_CMD_ARGS: 'not-json' }),
    /JSON string array/,
  )
  assert.throws(() => normalizeConfig({ baseUrl: 'ftp://example' }), /http or https/)
  assert.throws(
    () => loadWorkerConfig({ AGENT_HUB_HANDOFF_TOKEN_THRESHOLD: 'not-a-number' }),
    /must be an integer/,
  )
})

test('buildClaudeArgs follows the Claude Code 2.1.358 contract', () => {
  const args = buildClaudeArgs({
    mcpConfigPath: 'C:\\temp\\agent-hub-claude-bridge-1\\mcp-wp37.json',
    permissionMode: 'bypassPermissions',
    model: 'claude-opus-4-1',
    effort: 'high',
    resumeSessionId: 'claude-cli-session-1',
  })
  assert.deepEqual(
    args.slice(0, 13),
    [
      '-p',
      '--output-format',
      'stream-json',
      '--verbose',
      '--strict-mcp-config',
      '--mcp-config',
      'C:\\temp\\agent-hub-claude-bridge-1\\mcp-wp37.json',
      '--permission-mode',
      'bypassPermissions',
      '--disallowedTools',
      'AskUserQuestion',
      '--append-system-prompt',
      UNATTENDED_SYSTEM_PROMPT,
    ],
  )
  assert.equal(args[args.indexOf('--append-system-prompt') + 1], UNATTENDED_SYSTEM_PROMPT)
  assert.equal(args[args.indexOf('--model') + 1], 'claude-opus-4-1')
  assert.equal(args[args.indexOf('--effort') + 1], 'high')
  assert.equal(args[args.indexOf('--resume') + 1], 'claude-cli-session-1')
  assert.ok(args.indexOf('--strict-mcp-config') < args.indexOf('--mcp-config'))
  assert.ok(args.indexOf('--mcp-config') < args.indexOf('--permission-mode'))
  assert.ok(args.indexOf('--permission-mode') < args.indexOf('--disallowedTools'))
  assert.ok(args.indexOf('--disallowedTools') < args.indexOf('--append-system-prompt'))
  assert.ok(args.indexOf('--append-system-prompt') < args.indexOf('--model'))
  assert.ok(args.indexOf('--model') < args.indexOf('--effort'))
  assert.ok(args.indexOf('--effort') < args.indexOf('--resume'))

  // Minimal invocation: no model, no effort, no resume; default permission mode.
  const minimal = buildClaudeArgs({ mcpConfigPath: '/tmp/mcp.json' })
  assert.equal(minimal.includes('--model'), false)
  assert.equal(minimal.includes('--effort'), false)
  assert.equal(minimal.includes('--resume'), false)
  assert.equal(minimal[minimal.indexOf('--permission-mode') + 1], 'bypassPermissions')
  assert.equal(minimal.includes('--strict-mcp-config'), true)
  assert.equal(minimal.includes('--verbose'), true)
  assert.equal(minimal.includes('-p'), true)

  for (const mode of ['acceptEdits', 'auto', 'dontAsk', 'bypassPermissions']) {
    const withMode = buildClaudeArgs({ mcpConfigPath: '/tmp/mcp.json', permissionMode: mode })
    assert.equal(withMode[withMode.indexOf('--permission-mode') + 1], mode)
  }
  assert.throws(() => buildClaudeArgs({}), /mcpConfigPath is required/)
  assert.ok(UNATTENDED_SYSTEM_PROMPT.includes('hub_get_context'))
  assert.ok(UNATTENDED_SYSTEM_PROMPT.includes('禁止调用 AskUserQuestion'))
  assert.ok(UNATTENDED_SYSTEM_PROMPT.includes('hub_submit'))
  assert.ok(UNATTENDED_SYSTEM_PROMPT.includes('hub_save_handoff'))
  assert.ok(UNATTENDED_SYSTEM_PROMPT.includes('hub_escalate'))
})

test('restricted MCP config contains only agent-hub hard-bound to one package and session', () => {
  const args = claudeMcpArgs({
    workPackageId: 37,
    sessionId: 'claude-37-session',
    hubUrl: 'http://127.0.0.1:7788',
  })
  assert.deepEqual(args, [
    'mcp',
    '--role',
    'lead',
    '--work-package-id',
    '37',
    '--session-id',
    'claude-37-session',
    '--url',
    'http://127.0.0.1:7788',
  ])
  const config = buildMcpConfig({
    agentHubCommand: 'C:\\Program Files\\Agent Hub\\agent-hub.exe',
    workPackageId: 37,
    sessionId: 'claude-37-session',
    hubUrl: 'http://127.0.0.1:7788',
  })
  assert.deepEqual(config, {
    mcpServers: {
      'agent-hub': {
        command: 'C:\\Program Files\\Agent Hub\\agent-hub.exe',
        args,
      },
    },
  })
  assert.deepEqual(Object.keys(config.mcpServers), ['agent-hub'])
  assert.throws(
    () => buildMcpConfig({ workPackageId: null, sessionId: 's', hubUrl: 'http://x' }),
    /workPackageId is required/,
  )
  assert.throws(
    () => buildMcpConfig({ workPackageId: 1, sessionId: '', hubUrl: 'http://x' }),
    /sessionId is required/,
  )

  const dir = mkdtempSync(join(tmpdir(), 'claude-hub-bridge-mcp-'))
  try {
    const file = join(dir, 'nested', 'mcp-wp37.json')
    writeMcpConfigFile(file, {
      agentHubCommand: 'agent-hub',
      workPackageId: 37,
      sessionId: 'claude-37-session',
      hubUrl: 'http://127.0.0.1:7788',
    })
    const text = readFileSync(file, 'utf8')
    const parsed = JSON.parse(text)
    assert.deepEqual(parsed, configWithDefaultCommand())
    assert.ok(text.endsWith('\n'))
    rmSync(file, { force: true })
    assert.equal(existsSync(file), false)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

function configWithDefaultCommand() {
  return {
    mcpServers: {
      'agent-hub': {
        command: 'agent-hub',
        args: [
          'mcp',
          '--role',
          'lead',
          '--work-package-id',
          '37',
          '--session-id',
          'claude-37-session',
          '--url',
          'http://127.0.0.1:7788',
        ],
      },
    },
  }
}

test('event extractors read system/init and result.modelUsage only', () => {
  assert.equal(
    sessionIdFromEvent({ type: 'system', subtype: 'init', session_id: ' cli-123 ' }),
    'cli-123',
  )
  assert.equal(sessionIdFromEvent({ type: 'system', subtype: 'init', session_id: 'x' }), 'x')
  assert.equal(sessionIdFromEvent({ type: 'system', subtype: 'hook_started', session_id: 'x' }), null)
  assert.equal(sessionIdFromEvent({ type: 'assistant', session_id: 'x' }), null)
  assert.equal(modelFromInitEvent({ type: 'system', subtype: 'init', model: 'claude-sonnet-4-5' }), 'claude-sonnet-4-5')
  assert.equal(modelFromInitEvent({ type: 'assistant', model: 'x' }), null)

  assert.equal(resultUsageFromEvent({ type: 'assistant', message: { usage: { input_tokens: 999 } } }), null)
  assert.equal(resultUsageFromEvent({ type: 'result', subtype: 'success' }).modelUsage, null)
  const flat = resultUsageFromEvent({
    type: 'result',
    modelUsage: { 'claude-sonnet-4-5': { inputTokens: 1 } },
    usage: { input_tokens: 2 },
  })
  assert.deepEqual(flat.modelUsage, { 'claude-sonnet-4-5': { inputTokens: 1 } })
  assert.deepEqual(flat.usage, { input_tokens: 2 })
  const nested = resultUsageFromEvent({
    type: 'result',
    result: {
      modelUsage: { 'claude-opus-4-1': { inputTokens: 3 } },
      usage: { input_tokens: 4 },
    },
  })
  assert.deepEqual(nested.modelUsage, { 'claude-opus-4-1': { inputTokens: 3 } })
  assert.deepEqual(nested.usage, { input_tokens: 4 })
})

test('resolveClaudeLaunch locates claude.exe / claude.cmd shims and honors AGENT_HUB_CLAUDE_CMD override', () => {
  const root = mkdtempSync(join(tmpdir(), 'claude-hub-bridge-launch-'))
  try {
    const dir = join(root, 'npm')
    mkdirSync(join(dir, 'node_modules', '@anthropic-ai', 'claude-code'), { recursive: true })
    writeFileSync(join(dir, 'claude.cmd'), '@echo off\r\n')
    writeFileSync(join(dir, 'node_modules', '@anthropic-ai', 'claude-code', 'cli.js'), '')
    const env = { PATH: dir, Path: dir, ComSpec: 'C:\\Windows\\System32\\cmd.exe' }
    const exists = (path) => existsSync(path)

    // A claude.cmd npm shim resolves to node + @anthropic-ai/claude-code/cli.js.
    const shim = resolveClaudeLaunch(
      { claudeCommand: null, claudeCommandArgs: [] },
      { platform: 'win32', env, exists, execPath: 'C:\\node\\node.exe' },
    )
    assert.equal(shim.command, 'C:\\node\\node.exe')
    assert.deepEqual(shim.prefixArgs, [
      join(dir, 'node_modules', '@anthropic-ai', 'claude-code', 'cli.js'),
    ])
    assert.equal(shim.via, 'node-shim')

    // A real claude.exe on PATH wins over claude.cmd.
    writeFileSync(join(dir, 'claude.exe'), '')
    const exe = resolveClaudeLaunch(
      { claudeCommand: null, claudeCommandArgs: [] },
      { platform: 'win32', env, exists, execPath: 'C:\\node\\node.exe' },
    )
    assert.equal(exe.command, join(dir, 'claude.exe'))
    assert.deepEqual(exe.prefixArgs, [])
    assert.equal(exe.via, 'direct')

    // Without a resolvable shim, fall back to cmd.exe /d /s /c with verbatim args.
    const bareDir = join(root, 'bare')
    mkdirSync(bareDir)
    writeFileSync(join(bareDir, 'claude.cmd'), '@echo off\r\n')
    const wrapped = resolveClaudeLaunch(
      { claudeCommand: join(bareDir, 'claude.cmd'), claudeCommandArgs: ['--flag'] },
      { platform: 'win32', env: { ...env, PATH: bareDir }, exists, execPath: 'C:\\node\\node.exe' },
    )
    assert.equal(wrapped.command, 'C:\\Windows\\System32\\cmd.exe')
    assert.equal(wrapped.windowsVerbatimArguments, true)
    assert.deepEqual(wrapped.prefixArgs.slice(0, 3), ['/d', '/s', '/c'])
    assert.ok(wrapped.prefixArgs[3].startsWith('""'))
    assert.ok(wrapped.prefixArgs[3].includes('claude.cmd'))
    assert.ok(wrapped.prefixArgs[3].includes('--flag'))

    // An explicit AGENT_HUB_CLAUDE_CMD override runs directly (or via node for .js).
    const explicit = resolveClaudeLaunch(
      { claudeCommand: '/opt/custom/claude', claudeCommandArgs: ['--x'] },
      { platform: 'linux', env: { PATH: '' }, exists: () => false, execPath: '/usr/bin/node' },
    )
    assert.deepEqual(explicit, {
      command: '/opt/custom/claude',
      prefixArgs: ['--x'],
      via: 'direct',
    })
    const explicitNode = resolveClaudeLaunch(
      { claudeCommand: '/opt/claude-code/cli.js', claudeCommandArgs: [] },
      { platform: 'linux', env: { PATH: '' }, exists: () => true, execPath: '/usr/bin/node' },
    )
    assert.deepEqual(explicitNode, {
      command: '/usr/bin/node',
      prefixArgs: ['/opt/claude-code/cli.js'],
      via: 'node',
    })

    // Non-Windows PATH lookup finds the plain executable.
    const linuxBin = join(root, 'bin')
    mkdirSync(linuxBin)
    writeFileSync(join(linuxBin, 'claude'), '')
    const linux = resolveClaudeLaunch(
      { claudeCommand: null, claudeCommandArgs: [] },
      { platform: 'linux', env: { PATH: linuxBin }, exists, execPath: '/usr/bin/node' },
    )
    assert.equal(linux.command, join(linuxBin, 'claude'))
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('ClaudeProcess ends stdin immediately after writing the prompt', async () => {
  assert.ok(ClaudeProcess.prototype.start.toString().includes("stdin.end(prompt ?? '', 'utf8')"))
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
    scope: 'claude-hub-bridge/**',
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
  assert.ok(text.includes('禁止调用 AskUserQuestion'))
  assert.ok(text.includes('改动边界：claude-hub-bridge/**'))

  const rotation = buildRotationText({
    workPackage: { code: 'WP-037' },
    tokenUsed: 400000,
    rounds: 3,
    threshold: '400000 tokens / 3 rounds',
  })
  assert.ok(rotation.startsWith('[Agent Hub 水位轮转] [WP-037]'))
  assert.ok(rotation.includes('hub_save_handoff'))
  assert.ok(rotation.includes('totalTokens=400000'))
  assert.ok(rotation.includes('当前 Claude 会话会在交接完成后结束'))
})

test('Claude usage folds exact 4 buckets without subtracting cache or double counting thinking', () => {
  const usage = {
    inputTokens: 100,
    outputTokens: 20,
    cacheReadInputTokens: 30,
    cacheCreationInputTokens: 10,
    thinkingTokens: 7,
  }
  assert.deepEqual(bucketsOfClaudeUsage(usage), {
    inputTokens: 100,
    outputTokens: 20,
    cacheReadTokens: 30,
    cacheWriteTokens: 10,
    contextTokens: 140,
  })
  assert.deepEqual(
    bucketsOfClaudeUsage({
      input_tokens: 5,
      output_tokens: 3,
      cache_read_input_tokens: 7,
      cache_creation_input_tokens: 2,
    }),
    {
      inputTokens: 5,
      outputTokens: 3,
      cacheReadTokens: 7,
      cacheWriteTokens: 2,
      contextTokens: 14,
    },
  )

  // Exact mode: result.modelUsage is cumulative across --resume, so each
  // snapshot replaces the previous per-model totals instead of adding.
  const folder = new ClaudeUsageFolder()
  folder.addExact({
    'claude-sonnet-4-5': {
      inputTokens: 100,
      outputTokens: 20,
      cacheReadInputTokens: 30,
      cacheCreationInputTokens: 10,
      thinkingTokens: 999,
    },
  })
  folder.addExact({
    'claude-sonnet-4-5': {
      inputTokens: 150,
      outputTokens: 30,
      cacheReadInputTokens: 50,
      cacheCreationInputTokens: 15,
      thinkingTokens: 1234,
    },
  })
  // Re-adding the same cumulative snapshot stays idempotent.
  folder.addExact({
    'claude-sonnet-4-5': {
      inputTokens: 150,
      outputTokens: 30,
      cacheReadInputTokens: 50,
      cacheCreationInputTokens: 15,
    },
  })
  assert.equal(folder.mode, 'exact')
  assert.equal(folder.totalTokens(), 150 + 30 + 50 + 15)
  assert.deepEqual(folder.rows(), [
    {
      model: 'claude-sonnet-4-5',
      input_tokens: 150,
      output_tokens: 30,
      cache_read_tokens: 50,
      cache_write_tokens: 15,
      context_peak_tokens: 215,
      turns_count: 3,
    },
  ])
  // Fallback samples arriving after exact snapshots are ignored.
  folder.addFallback({ key: 'x', model: 'claude-sonnet-4-5', usage: { inputTokens: 5 } })
  assert.equal(folder.totalTokens(), 245)

  // Fallback mode accumulates result.usage per invocation until exact appears.
  const fallback = new ClaudeUsageFolder()
  fallback.addFallback({
    key: 'k1',
    model: 'claude-sonnet-4-5',
    usage: { input_tokens: 100, output_tokens: 20, cache_read_input_tokens: 30, cache_creation_input_tokens: 10 },
  })
  fallback.addFallback({
    key: 'k2',
    model: 'claude-sonnet-4-5',
    usage: { input_tokens: 50, output_tokens: 10, cache_read_input_tokens: 20, cache_creation_input_tokens: 5 },
  })
  // Re-adding the same turn key replaces that turn.
  fallback.addFallback({
    key: 'k2',
    model: 'claude-sonnet-4-5',
    usage: { input_tokens: 50, output_tokens: 10, cache_read_input_tokens: 20, cache_creation_input_tokens: 5 },
  })
  assert.equal(fallback.mode, 'fallback')
  assert.equal(fallback.totalTokens(), 100 + 20 + 30 + 10 + 50 + 10 + 20 + 5)
  assert.deepEqual(fallback.rows(), [
    {
      model: 'claude-sonnet-4-5',
      input_tokens: 150,
      output_tokens: 30,
      cache_read_tokens: 50,
      cache_write_tokens: 15,
      context_peak_tokens: 140,
      turns_count: 2,
    },
  ])
  // An exact snapshot supersedes accumulated fallback samples.
  fallback.addExact({
    'claude-sonnet-4-5': { inputTokens: 120, outputTokens: 24, cacheReadInputTokens: 35, cacheCreationInputTokens: 12 },
  })
  assert.equal(fallback.mode, 'exact')
  assert.equal(fallback.totalTokens(), 120 + 24 + 35 + 12)
  assert.equal(fallback.rows()[0].turns_count, 1)
  assert.equal(formatModel(null, 'claude-sonnet-4-5'), 'claude-sonnet-4-5')
})

test('ClaudeUsageReporter posts cumulative exact_events rows and syncs session token_used', async () => {
  const calls = []
  const client = {
    async post(path, body) {
      calls.push({ path, body })
      if (path === '/api/usage/report') return { ...body }
      if (path.endsWith('/sessions')) return { ok: true }
      throw new Error(`unexpected ${path}`)
    },
  }
  const reporter = new ClaudeUsageReporter({ client, logger: silentLogger() })
  reporter.folder('claude-session-1').addExact({
    'claude-sonnet-4-5': {
      inputTokens: 100,
      outputTokens: 20,
      cacheReadInputTokens: 30,
      cacheCreationInputTokens: 10,
    },
  })
  await reporter.report({ workPackageId: 37, initiativeId: 9, sessionId: 'claude-session-1' })
  reporter.folder('claude-session-1').addExact({
    'claude-sonnet-4-5': {
      inputTokens: 150,
      outputTokens: 30,
      cacheReadInputTokens: 50,
      cacheCreationInputTokens: 15,
    },
  })
  await reporter.report({ workPackageId: 37, initiativeId: 9, sessionId: 'claude-session-1' })
  // A repeat of the same cumulative report remains idempotent on the hub.
  await reporter.report({ workPackageId: 37, initiativeId: 9, sessionId: 'claude-session-1' })
  const reports = calls.filter((call) => call.path === '/api/usage/report').map((call) => call.body)
  assert.equal(reports.length, 3)
  const last = reports.at(-1)
  assert.equal(last.harness, 'claude_code')
  assert.equal(last.seat, 'lead')
  assert.equal(last.source, 'exact_events')
  assert.equal(last.model, 'claude-sonnet-4-5')
  assert.equal(last.input_tokens, 150)
  assert.equal(last.output_tokens, 30)
  assert.equal(last.cache_read_tokens, 50)
  assert.equal(last.cache_write_tokens, 15)
  assert.equal(last.context_peak_tokens, 215)
  assert.equal(last.turns_count, 2)
  assert.equal(reporter.totalTokens('claude-session-1'), 245)

  const synced = await reporter.syncSessionToken({
    workPackageId: 37,
    sessionId: 'claude-session-1',
    tokenUsed: 245,
  })
  assert.equal(synced, true)
  const sessionCall = calls.find((call) => call.path === '/api/work-packages/37/sessions')
  assert.deepEqual(sessionCall.body, {
    action: 'update_usage',
    session_id: 'claude-session-1',
    token_used: 245,
  })
})

test('SSE URL carries client=claude_bridge and parser handles chunked frames', () => {
  const url = new URL(buildEventsUrl('http://127.0.0.1:7788/proxy?token=abc', 'claude_bridge'))
  assert.equal(url.pathname, '/proxy/api/events')
  assert.equal(url.searchParams.get('client'), 'claude_bridge')
  assert.equal(url.searchParams.get('token'), 'abc')
  assert.equal(
    new URL(buildEventsUrl('http://127.0.0.1:7788')).searchParams.get('client'),
    'claude_bridge',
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

test('ClaudeSessionStore persists Claude session ids by Hub session and tolerates corrupt state', () => {
  const dir = mkdtempSync(join(tmpdir(), 'claude-hub-bridge-session-store-'))
  try {
    const store = new ClaudeSessionStore(dir, silentLogger())
    assert.equal(store.get('s1'), null)
    store.set('s1', 'cli-session-1')
    store.set('s2', 'cli-session-2')
    const reloaded = new ClaudeSessionStore(dir, silentLogger())
    assert.equal(reloaded.get('s1'), 'cli-session-1')
    assert.equal(reloaded.get('s2'), 'cli-session-2')
    const persisted = JSON.parse(readFileSync(join(dir, 'sessions.json'), 'utf8'))
    assert.equal(persisted.s1.claudeSessionId, 'cli-session-1')
    reloaded.delete('s1')
    const afterDelete = new ClaudeSessionStore(dir, silentLogger())
    assert.equal(afterDelete.get('s1'), null)
    assert.equal(afterDelete.get('s2'), 'cli-session-2')

    writeFileSync(join(dir, 'sessions.json'), '{not-json')
    const corrupt = new ClaudeSessionStore(dir, silentLogger())
    assert.equal(corrupt.get('s2'), null)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('package metadata is zero-dependency and ships no node_modules', () => {
  const root = fileURLToPath(new URL('..', import.meta.url))
  assert.equal(existsSync(join(root, 'node_modules')), false)
  const pkg = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'))
  assert.equal(pkg.name, 'claude-hub-bridge')
  assert.equal(pkg.type, 'module')
  assert.equal(pkg.private, true)
  assert.ok(pkg.engines.node.includes('24'))
  assert.ok(!pkg.dependencies || Object.keys(pkg.dependencies).length === 0)
})
