/**
 * Fake `pi --mode rpc` child used by the worker tests.
 *
 * It speaks the real Pi RPC JSONL protocol on stdin/stdout, loads the real
 * pi-hub-bridge extension (index.js) into a tiny in-process ExtensionAPI
 * emulation, invokes the registered hub_* tools against the loopback mock hub,
 * invokes the extension `turn_end` handlers with real Pi-shaped usage records,
 * and exits on stdin EOF or ctx.shutdown() exactly like Pi's documented
 * lifecycle. No real LLM or ~/.pi directory is involved.
 */
import { appendFileSync } from 'node:fs'
import { JsonlDecoder } from '../../lib/rpc-client.js'
import piHubBridge from '../../index.js'

const argv = process.argv.slice(2)
function argValue(flag) {
  const index = argv.indexOf(flag)
  return index === -1 ? null : (argv[index + 1] ?? null)
}
const sessionId = argValue('--session-id')
const modelId = argValue('--model') ?? 'model-a'
const thinking = argValue('--thinking')
const logPath = process.env.FAKE_PI_LOG

function log(entry) {
  if (!logPath) return
  appendFileSync(
    logPath,
    `${JSON.stringify({ ...entry, pid: process.pid, at: Date.now() })}\n`,
    'utf8',
  )
}

log({
  event: 'start',
  argv,
  cwd: process.cwd(),
  sessionId,
  modelId,
  thinking,
  workPackageId: process.env.AGENT_HUB_WORK_PACKAGE_ID ?? null,
  baseUrl: process.env.AGENT_HUB_BASE_URL ?? null,
})

const tools = new Map()
const commands = new Map()
const handlers = new Map()
const fakePi = {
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
    return () => {
      const current = handlers.get(name)
      if (!current) return
      const index = current.indexOf(handler)
      if (index !== -1) current.splice(index, 1)
    }
  },
}

try {
  piHubBridge(fakePi)
} catch (error) {
  log({ event: 'extension-load-error', error: String(error?.stack ?? error) })
  process.exit(2)
}

log({
  event: 'extension-loaded',
  tools: [...tools.keys()],
  commands: [...commands.keys()],
  handlers: [...handlers.keys()],
})

let busy = false
let stdinEnded = false
let shutdownRequested = false
let turnIndex = 0
let timestamp = 1000
let toolSeq = 0
const queue = []

function write(record) {
  process.stdout.write(`${JSON.stringify(record)}\n`)
}
function emit(record) {
  write(record)
}

const ctx = {
  mode: 'rpc',
  hasUI: true,
  cwd: process.cwd(),
  model: { provider: 'fake', id: modelId },
  sessionManager: {
    getSessionId: () => sessionId,
    getSessionFile: () => null,
  },
  ui: {
    notify(text) {
      log({ event: 'notify', sessionId, text })
    },
  },
  signal: undefined,
  shutdown() {
    shutdownRequested = true
    log({ event: 'shutdown-requested', sessionId })
  },
}

async function callTool(name, params = {}) {
  const tool = tools.get(name)
  if (!tool) throw new Error(`fake-pi: tool ${name} is not registered`)
  log({ event: 'tool-call', sessionId, name, params })
  const result = await tool.execute(`call-${++toolSeq}`, params, undefined, undefined, ctx)
  log({ event: 'tool-result', sessionId, name, ok: true })
  return result
}

const USAGE = {
  initial: { input: 100, output: 20, cacheRead: 30, cacheWrite: 10 },
  rotation: { input: 40, output: 5, cacheRead: 6, cacheWrite: 4 },
  successor: { input: 8, output: 2, cacheRead: 1, cacheWrite: 0 },
}

function withTotal(usage) {
  return {
    ...usage,
    totalTokens: usage.input + usage.output + usage.cacheRead + usage.cacheWrite,
    cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
  }
}

async function finishTurn(buckets) {
  const message = {
    role: 'assistant',
    provider: 'fake',
    model: modelId,
    content: [{ type: 'text', text: 'done' }],
    usage: withTotal(buckets),
    stopReason: 'stop',
    timestamp: ++timestamp,
  }
  emit({ type: 'message_end', message })
  const event = {
    turnIndex: ++turnIndex,
    timestamp,
    message,
    toolResults: [],
    entries: [],
    outcome: 'completed',
    continue: false,
  }
  for (const handler of handlers.get('turn_end') ?? []) {
    await handler(event, ctx)
  }
  emit({ type: 'turn_end', message, toolResults: [] })
}

function pump() {
  if (busy) return
  const job = queue.shift()
  if (!job) {
    if (stdinEnded && !shutdownRequested) {
      log({ event: 'exit-idle', sessionId })
      process.exit(0)
    }
    return
  }
  void processJob(job)
}

async function processJob(job) {
  busy = true
  emit({ type: 'agent_start' })
  emit({ type: 'turn_start' })
  let failed = false
  try {
    const text = String(job.message ?? '')
    const rotation = text.includes('[Agent Hub 水位轮转]')
    log({ event: 'prompt-start', sessionId, rotation, text })
    await callTool('hub_get_context', {})
    if (rotation) {
      await callTool('hub_save_handoff', {
        progress_summary: `轮转交接由 ${sessionId} 完成`,
        changed_files: ['src/a.js'],
        key_decisions: '零依赖',
        remaining_risks: '无',
        next_actions: '请新会话继续跑测试并提交',
      })
      await finishTurn(USAGE.rotation)
    } else if (text.includes('以下是必须遵守的最新接力单')) {
      await finishTurn(USAGE.successor)
    } else if (text.includes('FAKE:SUBMIT')) {
      await callTool('hub_submit', { summary: `fake submit from ${sessionId}` })
      await finishTurn(USAGE.initial)
    } else {
      await finishTurn(USAGE.initial)
    }
  } catch (error) {
    failed = true
    log({ event: 'job-error', sessionId, error: String(error?.stack ?? error) })
  }
  emit({ type: 'agent_end', messages: [] })
  emit({ type: 'agent_settled', aborted: failed })
  log({ event: 'turn-done', sessionId, turnIndex, failed })
  busy = false
  if (shutdownRequested) {
    log({ event: 'exit-after-shutdown', sessionId })
    process.exit(failed ? 1 : 0)
  }
  if (stdinEnded) {
    log({ event: 'exit-after-stdin-end', sessionId })
    process.exit(failed ? 1 : 0)
  }
  setImmediate(pump)
}

const decoder = new JsonlDecoder(
  (record) => {
    if (!record || typeof record !== 'object') return
    if (record.type === 'prompt') {
      const disposition = busy || queue.length > 0 ? 'queued' : 'started'
      write({
        id: record.id,
        type: 'response',
        command: 'prompt',
        success: true,
        data: { disposition },
      })
      log({
        event: 'prompt-received',
        sessionId,
        disposition,
        text: String(record.message ?? ''),
      })
      queue.push({ message: record.message })
      setImmediate(pump)
      return
    }
    if (record.type === 'get_state') {
      write({
        id: record.id,
        type: 'response',
        command: 'get_state',
        success: true,
        data: { sessionId, isStreaming: busy },
      })
      return
    }
    if (record.type === 'extension_ui_response') return
    if (record.id !== undefined) {
      write({
        id: record.id,
        type: 'response',
        command: record.type,
        success: false,
        error: `unsupported fake command: ${record.type}`,
      })
    }
  },
  {
    onError: (error, line) => {
      log({ event: 'malformed-line', sessionId, error: String(error), line })
    },
  },
)

process.stdin.on('data', (chunk) => decoder.feed(chunk))
process.stdin.on('end', () => {
  decoder.end()
  stdinEnded = true
  log({ event: 'stdin-end', sessionId })
  if (!busy) {
    log({ event: 'exit-on-end', sessionId })
    process.exit(0)
  }
})
