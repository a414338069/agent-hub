#!/usr/bin/env node
import {
  appendFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  writeFileSync,
} from 'node:fs'
import { join } from 'node:path'

const logPath = process.env.FAKE_CLAUDE_LOG
const argv = process.argv.slice(2)

function log(entry) {
  if (!logPath) return
  const record = { pid: process.pid, at: Date.now(), ...entry }
  appendFileSync(logPath, `${JSON.stringify(record)}\n`)
}

function optionValue(name) {
  const index = argv.indexOf(name)
  if (index < 0 || index + 1 >= argv.length) return null
  return argv[index + 1]
}

function writeJsonLine(stream, value, { ending = '\n', splitUtf8 = false } = {}) {
  const text = `${JSON.stringify(value)}${ending}`
  if (!splitUtf8) {
    stream.write(text)
    return Promise.resolve()
  }
  const buffer = Buffer.from(text, 'utf8')
  // Split inside a multi-byte UTF-8 character so the bridge's JSONL decoder
  // must buffer raw bytes until the LF boundary before decoding the line.
  const marker = Buffer.from('中文', 'utf8')
  let splitAt = Math.floor(buffer.length / 2)
  for (let index = 0; index <= buffer.length - marker.length; index += 1) {
    if (buffer.subarray(index, index + marker.length).equals(marker)) {
      splitAt = Math.min(buffer.length - 1, index + 1)
      break
    }
  }
  return new Promise((resolve) => {
    stream.write(buffer.subarray(0, splitAt))
    setTimeout(() => {
      stream.write(buffer.subarray(splitAt))
      resolve()
    }, 5)
  })
}

function delay(ms) {
  return new Promise((resolve) => setTimeout(resolve, Math.max(0, ms)))
}

function sanitize(value) {
  return String(value).replace(/[^A-Za-z0-9._-]/g, '_')
}

const mcpConfigPath = optionValue('--mcp-config')
const permissionMode = optionValue('--permission-mode')
const modelArg = optionValue('--model')
const effortArg = optionValue('--effort')
const disallowedTools = optionValue('--disallowedTools')
const systemPrompt = optionValue('--append-system-prompt')
const resumeIndex = argv.indexOf('--resume')
const resume = resumeIndex >= 0
const resumedSessionId = resume ? (argv[resumeIndex + 1] ?? null) : null

let mcpConfigText = null
let mcpConfig = null
if (mcpConfigPath && existsSync(mcpConfigPath)) {
  try {
    mcpConfigText = readFileSync(mcpConfigPath, 'utf8')
    mcpConfig = JSON.parse(mcpConfigText)
  } catch {
    mcpConfig = null
  }
}

function argAfter(args, flag) {
  if (!Array.isArray(args)) return null
  const index = args.indexOf(flag)
  if (index < 0 || index + 1 >= args.length) return null
  return args[index + 1]
}

const hubSessionId = argAfter(mcpConfig?.mcpServers?.['agent-hub']?.args, '--session-id')

function readStdin() {
  return new Promise((resolve) => {
    const chunks = []
    process.stdin.on('data', (chunk) => chunks.push(chunk))
    process.stdin.on('end', () => resolve(Buffer.concat(chunks).toString('utf8')))
    process.stdin.on('error', () => resolve(Buffer.concat(chunks).toString('utf8')))
    process.stdin.resume()
  })
}

const startedAt = Date.now()
const prompt = await readStdin()
const stdinEndedAt = Date.now()

const model = modelArg || process.env.FAKE_CLAUDE_MODEL || 'claude-sonnet-4-5-20250929'
const sessionId = resume
  ? (resumedSessionId || process.env.FAKE_CLAUDE_SESSION_ID || `fake-claude-session-${process.pid}`)
  : (process.env.FAKE_CLAUDE_SESSION_ID || `fake-claude-session-${process.pid}`)

const hold = prompt.includes('FAKE:HOLD')
const rotation = prompt.includes('[Agent Hub 水位轮转]')
const noModelUsage = prompt.includes('FAKE:NO_MODEL_USAGE')

log({
  event: 'start',
  argv,
  cwd: process.cwd(),
  resume,
  resumedSessionId,
  sessionId,
  model,
  prompt,
  stdinEnded: true,
  stdinMs: stdinEndedAt - startedAt,
  mcpConfigPath,
  mcpConfig,
  mcpConfigText,
  permissionMode,
  effort: effortArg,
  disallowedTools,
  strictMcpConfig: argv.includes('--strict-mcp-config'),
  systemPrompt,
  env: {
    AGENT_HUB_BASE_URL: process.env.AGENT_HUB_BASE_URL ?? null,
    AGENT_HUB_WORK_PACKAGE_ID: process.env.AGENT_HUB_WORK_PACKAGE_ID ?? null,
    AGENT_HUB_INITIATIVE_ID: process.env.AGENT_HUB_INITIATIVE_ID ?? null,
    AGENT_HUB_SESSION_ID: process.env.AGENT_HUB_SESSION_ID ?? null,
    AGENT_HUB_WORKTREE_PATH: process.env.AGENT_HUB_WORKTREE_PATH ?? null,
    AGENT_HUB_MANAGED_BY_HUB: process.env.AGENT_HUB_MANAGED_BY_HUB ?? null,
  },
})

function incrementFor(isResume, promptText) {
  if (isResume && promptText.includes('[Agent Hub 水位轮转]')) {
    return {
      inputTokens: 20,
      outputTokens: 4,
      cacheReadInputTokens: 5,
      cacheCreationInputTokens: 2,
    }
  }
  if (isResume) {
    return {
      inputTokens: 50,
      outputTokens: 10,
      cacheReadInputTokens: 20,
      cacheCreationInputTokens: 5,
    }
  }
  return {
    inputTokens: 100,
    outputTokens: 20,
    cacheReadInputTokens: 30,
    cacheCreationInputTokens: 10,
  }
}

function accumulateModelUsage() {
  const key = hubSessionId || sessionId
  const stateDir = process.env.FAKE_CLAUDE_STATE_DIR
  const file = stateDir ? join(stateDir, `${sanitize(key)}.json`) : null
  let state = { models: {} }
  let hasState = false
  if (file && existsSync(file)) {
    try {
      const parsed = JSON.parse(readFileSync(file, 'utf8'))
      if (parsed && typeof parsed === 'object' && parsed.models) {
        state = parsed
        hasState = true
      }
    } catch {
      state = { models: {} }
    }
  }
  // A resumed CLI session normally has prior state; if this fake has never
  // seen the Hub session (for example after a worker restart), start from the
  // first-invocation increment so the emitted modelUsage stays a plausible
  // cumulative snapshot.
  const effectiveResume = resume && hasState
  if (!effectiveResume) state = { models: {} }
  const current = state.models[model] ?? {
    inputTokens: 0,
    outputTokens: 0,
    cacheReadInputTokens: 0,
    cacheCreationInputTokens: 0,
  }
  const increment = incrementFor(effectiveResume, prompt)
  current.inputTokens += increment.inputTokens
  current.outputTokens += increment.outputTokens
  current.cacheReadInputTokens += increment.cacheReadInputTokens
  current.cacheCreationInputTokens += increment.cacheCreationInputTokens
  state.models[model] = current
  if (file) {
    mkdirSync(stateDir, { recursive: true })
    writeFileSync(file, `${JSON.stringify(state)}\n`, 'utf8')
  }
  return current
}

const usageIncrement = incrementFor(resume, prompt)
const resultUsage = noModelUsage
  ? {
      input_tokens: usageIncrement.inputTokens,
      output_tokens: usageIncrement.outputTokens,
      cache_read_input_tokens: usageIncrement.cacheReadInputTokens,
      cache_creation_input_tokens: usageIncrement.cacheCreationInputTokens,
      thinking_tokens: 7,
    }
  : {
      input_tokens: 7,
      output_tokens: 7,
      cache_read_input_tokens: 7,
      cache_creation_input_tokens: 7,
    }
const modelUsageEntry = noModelUsage ? null : accumulateModelUsage()

await writeJsonLine(process.stdout, {
  type: 'system',
  subtype: 'init',
  session_id: sessionId,
  cwd: process.cwd(),
  model,
  permissionMode,
  tools: [
    'mcp__agent-hub__hub_get_context',
    'mcp__agent-hub__hub_submit',
    'mcp__agent-hub__hub_save_handoff',
    'mcp__agent-hub__hub_escalate',
  ],
  mcp_servers: [{ name: 'agent-hub', status: 'connected' }],
})

// Exercise CRLF tolerance, split UTF-8 bytes and U+2028/U+2029 inside a JSON
// string, plus a deliberately bogus assistant.message.usage that the bridge
// must ignore (proxies can report all-zero usage on assistant events).
await writeJsonLine(
  process.stdout,
  {
    type: 'assistant',
    session_id: sessionId,
    message: {
      id: 'msg_fake_1',
      type: 'message',
      role: 'assistant',
      model,
      content: [{ type: 'text', text: '中文\u2028行\u2029分隔' }],
      usage: {
        input_tokens: 999999,
        output_tokens: 999999,
        cache_read_input_tokens: 999999,
        cache_creation_input_tokens: 999999,
        thinking_tokens: 999999,
      },
    },
  },
  { ending: '\r\n', splitUtf8: true },
)

const result = {
  type: 'result',
  subtype: 'success',
  is_error: false,
  duration_ms: 5,
  duration_api_ms: 3,
  num_turns: 1,
  session_id: sessionId,
  result: `fake claude result for ${prompt.slice(0, 40)}`,
  usage: resultUsage,
}
if (modelUsageEntry) {
  result.modelUsage = {
    [model]: {
      ...modelUsageEntry,
      webSearchRequests: 0,
      costUSD: 0.0123,
      contextWindow: 200000,
      maxOutputTokens: 32000,
      thinkingTokens: 1234,
    },
  }
}
await writeJsonLine(process.stdout, result)

if (hold) {
  log({ event: 'holding' })
  process.on('SIGTERM', () => {
    log({ event: 'signal', signal: 'SIGTERM' })
    process.exit(0)
  })
  process.on('SIGINT', () => {
    log({ event: 'signal', signal: 'SIGINT' })
    process.exit(0)
  })
  setInterval(() => {}, 1000)
} else if (rotation) {
  // Give the bridge time to fold this result's usage before the handoff
  // rotates the session; then save a handoff like the real delivery seat.
  await delay(150)
  const baseUrl = process.env.AGENT_HUB_BASE_URL
  const workPackageId = process.env.AGENT_HUB_WORK_PACKAGE_ID
  const sessionIdForHub = process.env.AGENT_HUB_SESSION_ID
  if (baseUrl && workPackageId && sessionIdForHub) {
    const body = {
      source_session_id: sessionIdForHub,
      progress_summary: `轮转交接由 ${sessionIdForHub} 完成`,
      changed_files: ['src/a.js'],
      key_decisions: '保持零依赖',
      remaining_risks: '尚未跑全量测试',
      next_actions: '请新会话继续跑测试并提交',
    }
    try {
      const response = await fetch(`${baseUrl}/api/work-packages/${workPackageId}/handoffs`, {
        method: 'POST',
        headers: { 'content-type': 'application/json', accept: 'application/json' },
        body: JSON.stringify(body),
      })
      const text = await response.text()
      log({
        event: 'handoff',
        status: response.status,
        body,
        response: text,
      })
    } catch (error) {
      log({ event: 'handoff-error', error: error?.message ?? String(error) })
    }
  }
  await delay(120)
  process.exitCode = 0
} else {
  await delay(5)
  process.exitCode = 0
}
