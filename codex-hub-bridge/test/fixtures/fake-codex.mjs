#!/usr/bin/env node
import { appendFileSync, existsSync, readFileSync } from 'node:fs'
import { join } from 'node:path'

const logPath = process.env.FAKE_CODEX_LOG
const argv = process.argv.slice(2)

function log(entry) {
  if (!logPath) return
  const record = { pid: process.pid, at: Date.now(), ...entry }
  appendFileSync(logPath, `${JSON.stringify(record)}\n`)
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
  return new Promise((resolve) => setTimeout(resolve, ms))
}

function usageFor(prompt, resume) {
  if (resume && prompt.includes('[Agent Hub 水位轮转]')) {
    return {
      input_tokens: 20,
      cached_input_tokens: 5,
      cache_write_input_tokens: 2,
      output_tokens: 4,
      reasoning_output_tokens: 1,
    }
  }
  if (resume) {
    return {
      input_tokens: 50,
      cached_input_tokens: 20,
      cache_write_input_tokens: 5,
      output_tokens: 10,
      reasoning_output_tokens: 3,
    }
  }
  return {
    input_tokens: 100,
    cached_input_tokens: 30,
    cache_write_input_tokens: 10,
    output_tokens: 20,
    reasoning_output_tokens: 7,
  }
}

function readStdin() {
  return new Promise((resolve) => {
    const chunks = []
    process.stdin.on('data', (chunk) => chunks.push(chunk))
    process.stdin.on('end', () => resolve(Buffer.concat(chunks).toString('utf8')))
    process.stdin.on('error', () => resolve(Buffer.concat(chunks).toString('utf8')))
    process.stdin.resume()
  })
}

const resume = argv[0] === 'exec' && argv[1] === 'resume'
const resumedThreadId = resume ? argv[2] : null
const threadId = resume
  ? resumedThreadId
  : process.env.FAKE_CODEX_THREAD_ID || `fake-thread-${process.pid}`

const prompt = await readStdin()
const codexHome = process.env.CODEX_HOME ?? null
let configToml = null
if (codexHome) {
  const configPath = join(codexHome, 'config.toml')
  if (existsSync(configPath)) {
    try {
      configToml = readFileSync(configPath, 'utf8')
    } catch {
      configToml = null
    }
  }
}

log({
  event: 'start',
  argv,
  cwd: process.cwd(),
  resume,
  threadId,
  prompt,
  stdinEnded: true,
  env: {
    CODEX_HOME: codexHome,
    AGENT_HUB_BASE_URL: process.env.AGENT_HUB_BASE_URL ?? null,
    AGENT_HUB_WORK_PACKAGE_ID: process.env.AGENT_HUB_WORK_PACKAGE_ID ?? null,
    AGENT_HUB_INITIATIVE_ID: process.env.AGENT_HUB_INITIATIVE_ID ?? null,
    AGENT_HUB_SESSION_ID: process.env.AGENT_HUB_SESSION_ID ?? null,
    AGENT_HUB_WORKTREE_PATH: process.env.AGENT_HUB_WORKTREE_PATH ?? null,
    AGENT_HUB_MANAGED_BY_HUB: process.env.AGENT_HUB_MANAGED_BY_HUB ?? null,
  },
  configToml,
})

const hold = prompt.includes('FAKE:HOLD')
const rotation = prompt.includes('[Agent Hub 水位轮转]')

if (!resume) {
  await writeJsonLine(process.stdout, { type: 'thread.started', thread_id: threadId })
}
// Exercise CRLF tolerance, split UTF-8 bytes and U+2028/U+2029 inside a JSON
// string. The bridge ignores item events but must decode the following
// turn.completed record correctly.
await writeJsonLine(
  process.stdout,
  {
    type: 'item.completed',
    item: {
      id: 'item-1',
      type: 'agent_message',
      text: `中文\u2028行\u2029分隔 ${'x'}`,
    },
  },
  { ending: '\r\n', splitUtf8: true },
)
await writeJsonLine(process.stdout, {
  type: 'turn.completed',
  usage: usageFor(prompt, resume),
})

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
  // Give the bridge time to fold this turn's usage before the handoff rotates
  // the session; then save a handoff like the real delivery seat would.
  await delay(150)
  const baseUrl = process.env.AGENT_HUB_BASE_URL
  const workPackageId = process.env.AGENT_HUB_WORK_PACKAGE_ID
  const sessionId = process.env.AGENT_HUB_SESSION_ID
  if (baseUrl && workPackageId && sessionId) {
    const body = {
      source_session_id: sessionId,
      progress_summary: `轮转交接由 ${sessionId} 完成`,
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
