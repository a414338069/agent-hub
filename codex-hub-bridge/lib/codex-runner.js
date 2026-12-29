import { spawn, spawnSync } from 'node:child_process'
import { existsSync } from 'node:fs'
import { dirname, join } from 'node:path'

/**
 * Strict LF-delimited JSONL decoder. CRLF is tolerated by stripping one
 * trailing CR from each line; U+2028 / U+2029 never terminate a record.
 * Chunks are buffered as raw bytes until LF, so a multi-byte UTF-8 sequence
 * split across chunk boundaries is decoded only after it is complete.
 */
export class JsonlDecoder {
  constructor(onRecord, { onError } = {}) {
    this.onRecord = onRecord
    this.onError = onError
    this.buffer = Buffer.alloc(0)
  }

  feed(chunk) {
    if (chunk === undefined || chunk === null) return
    const incoming = Buffer.isBuffer(chunk)
      ? chunk
      : typeof chunk === 'string'
        ? Buffer.from(chunk, 'utf8')
        : Buffer.from(chunk)
    this.buffer = this.buffer.length === 0 ? incoming : Buffer.concat([this.buffer, incoming])
    let start = 0
    while (true) {
      const index = this.buffer.indexOf(0x0a, start)
      if (index === -1) break
      let end = index
      if (end > start && this.buffer[end - 1] === 0x0d) end -= 1
      const line = this.buffer.subarray(start, end)
      start = index + 1
      this.#emitLine(line)
    }
    if (start > 0) {
      this.buffer = start >= this.buffer.length ? Buffer.alloc(0) : this.buffer.subarray(start)
    }
  }

  end() {
    let line = this.buffer
    this.buffer = Buffer.alloc(0)
    if (line.length > 0 && line[line.length - 1] === 0x0d) {
      line = line.subarray(0, line.length - 1)
    }
    if (line.length > 0) this.#emitLine(line)
  }

  #emitLine(bytes) {
    let text = bytes.toString('utf8')
    if (text.charCodeAt(0) === 0xfeff) text = text.slice(1)
    if (text.trim() === '') return
    try {
      this.onRecord(JSON.parse(text))
    } catch (error) {
      this.onError?.(error, text)
    }
  }
}

export function tomlString(value) {
  return JSON.stringify(String(value))
}

export function codexMcpArgs({ workPackageId, sessionId, hubUrl }) {
  return [
    'mcp',
    '--role',
    'lead',
    '--work-package-id',
    String(workPackageId),
    '--session-id',
    String(sessionId),
    '--url',
    String(hubUrl),
  ]
}

/**
 * Build the `-c` overrides that isolate this delivery run without touching the
 * user's CODEX_HOME/config.toml. `--ignore-user-config` is intentionally never
 * emitted: the user's configured model/provider must stay in effect.
 */
export function buildCodexConfigArgs({
  sandboxMode = 'workspace-write',
  agentHubCommand = 'agent-hub',
  workPackageId,
  sessionId,
  hubUrl,
  model,
  effort,
}) {
  const mcpArgs = codexMcpArgs({ workPackageId, sessionId, hubUrl })
  const args = [
    '-c',
    `approval_policy=${tomlString('never')}`,
    '-c',
    `sandbox_mode=${tomlString(sandboxMode)}`,
    '-c',
    `mcp_servers.agent-hub.command=${tomlString(agentHubCommand)}`,
    '-c',
    `mcp_servers.agent-hub.args=[${mcpArgs.map(tomlString).join(',')}]`,
  ]
  if (model) args.push('-m', String(model))
  if (effort) args.push('--effort', String(effort))
  return args
}

export function buildExecArgs(options) {
  if (!options?.worktreePath) throw new TypeError('worktreePath is required')
  return [
    'exec',
    '--json',
    '--skip-git-repo-check',
    '--cd',
    String(options.worktreePath),
    ...buildCodexConfigArgs(options),
    '-',
  ]
}

export function buildResumeArgs(options) {
  if (!options?.threadId) throw new TypeError('threadId is required for codex exec resume')
  return [
    'exec',
    'resume',
    String(options.threadId),
    '--json',
    '--skip-git-repo-check',
    ...buildCodexConfigArgs(options),
    '-',
  ]
}

export function threadIdFromEvent(event) {
  if (event?.type !== 'thread.started') return null
  const raw = event.thread_id ?? event.threadId
  if (typeof raw !== 'string') return null
  const trimmed = raw.trim()
  return trimmed === '' ? null : trimmed
}

export function usageFromEvent(event) {
  if (event?.type !== 'turn.completed') return null
  const usage = event.usage ?? event.turn?.usage
  return usage && typeof usage === 'object' ? usage : null
}

function splitPathList(raw) {
  return String(raw ?? '')
    .split(process.platform === 'win32' ? ';' : ':')
    .map((item) => item.trim().replace(/^"|"$/g, ''))
    .filter((item) => item !== '')
}

function quoteWindowsArg(value) {
  const text = String(value)
  if (text === '') return '""'
  if (!/[\s"]/.test(text)) return text
  let result = '"'
  let backslashes = 0
  for (let index = 0; index < text.length; index += 1) {
    const char = text[index]
    if (char === '\\') {
      backslashes += 1
      continue
    }
    if (char === '"') {
      result += `${'\\'.repeat(backslashes * 2 + 1)}"`
      backslashes = 0
      continue
    }
    result += `${'\\'.repeat(backslashes)}${char}`
    backslashes = 0
  }
  result += `${'\\'.repeat(backslashes * 2)}"`
  return result
}

function buildCmdWrapper(cmdPath, args, env = process.env) {
  const comspec = env.ComSpec || env.COMSPEC || 'cmd.exe'
  const quotedPath = `"${String(cmdPath).replace(/"/g, '""')}"`
  const inner = [quotedPath, ...args.map(quoteWindowsArg)].join(' ').trim()
  return {
    command: comspec,
    prefixArgs: ['/d', '/s', '/c', `"${inner}"`],
    windowsVerbatimArguments: true,
    via: 'cmd-wrapper',
  }
}

function resolveCmdShim(cmdPath, { exists, execPath }) {
  const dir = dirname(cmdPath)
  const siblingExe = join(dir, 'codex.exe')
  if (exists(siblingExe)) {
    return { command: siblingExe, prefixArgs: [], via: 'exe' }
  }
  const candidates = [
    join(dir, 'node_modules', '@openai', 'codex', 'bin', 'codex.js'),
    join(dir, 'node_modules', '@openai', 'codex', 'bin', 'codex.mjs'),
    join(dir, 'node_modules', '@openai', 'codex', 'bin', 'codex.cjs'),
  ]
  for (const candidate of candidates) {
    if (exists(candidate)) {
      return { command: execPath, prefixArgs: [candidate], via: 'node-shim' }
    }
  }
  return null
}

function resolveFound(candidate, args, context, platform) {
  if (platform === 'win32' && /\.(cmd|bat)$/i.test(candidate)) {
    const shim = resolveCmdShim(candidate, context)
    if (shim) {
      return {
        command: shim.command,
        prefixArgs: [...shim.prefixArgs, ...args],
        via: shim.via,
      }
    }
    return buildCmdWrapper(candidate, args, context.env)
  }
  if (/\.(js|mjs|cjs)$/i.test(candidate)) {
    return { command: context.execPath, prefixArgs: [candidate, ...args], via: 'node' }
  }
  return { command: candidate, prefixArgs: [...args], via: 'direct' }
}

function findOnPath(raw, args, context, platform) {
  const dirs = splitPathList(context.env.PATH ?? context.env.Path ?? '')
  const names =
    platform === 'win32' && !/\.[a-z0-9]+$/i.test(raw)
      ? [`${raw}.exe`, `${raw}.cmd`, `${raw}.bat`, raw]
      : [raw]
  for (const dir of dirs) {
    for (const name of names) {
      const candidate = join(dir, name)
      if (context.exists(candidate)) {
        return resolveFound(candidate, args, context, platform)
      }
    }
  }
  return null
}

/**
 * Resolve how to launch the Codex CLI. On Windows a real `codex.exe` is
 * preferred; an npm `codex.cmd` shim is resolved to its `@openai/codex`
 * JavaScript entry and run with Node, because Node 24 cannot spawn `.cmd`
 * directly with shell:false. AGENT_HUB_CODEX_CMD overrides auto-detection.
 */
export function resolveCodexLaunch(config = {}, options = {}) {
  const platform = options.platform ?? process.platform
  const env = options.env ?? process.env
  const exists = options.exists ?? existsSync
  const execPath = options.execPath ?? process.execPath
  const context = { env, exists, execPath }
  const extraArgs = Array.isArray(config.codexCommandArgs) ? [...config.codexCommandArgs] : []
  const commandArgs = [
    ...extraArgs,
    ...(Array.isArray(options.args) ? options.args.map((item) => String(item)) : []),
  ]
  const explicit =
    typeof config.codexCommand === 'string' && config.codexCommand.trim() !== ''
      ? config.codexCommand.trim()
      : null
  if (explicit) {
    if (platform === 'win32') {
      if (!/[\\/]/.test(explicit) && !/\.[a-z0-9]+$/i.test(explicit)) {
        const found = findOnPath(explicit, commandArgs, context, platform)
        if (found) return found
      }
      if (/\.[a-z0-9]+$/i.test(explicit) && !exists(explicit) && !/[\\/]/.test(explicit)) {
        const found = findOnPath(explicit, commandArgs, context, platform)
        if (found) return found
      }
      return resolveFound(explicit, commandArgs, context, platform)
    }
    return resolveFound(explicit, commandArgs, context, platform)
  }
  const found = findOnPath('codex', commandArgs, context, platform)
  if (found) return found
  if (platform === 'win32') {
    return buildCmdWrapper('codex', commandArgs, env)
  }
  return { command: 'codex', prefixArgs: [...commandArgs], via: 'direct' }
}

function delay(ms) {
  return new Promise((resolve) => setTimeout(resolve, Math.max(0, ms)))
}

/**
 * One `codex exec` / `codex exec resume` run. The prompt is written to stdin
 * and the write end is closed immediately so the CLI never waits for more
 * input. Stdout is decoded as strict LF JSONL; stderr is kept as a bounded
 * tail for diagnostics.
 */
export class CodexProcess {
  constructor({
    command,
    args,
    cwd,
    env,
    spawnImpl = spawn,
    logger = console,
    windowsVerbatimArguments = false,
    graceMs = 5_000,
    onEvent,
    onStderr,
    onExit,
    onMalformed,
  }) {
    this.command = command
    this.args = [...args]
    this.cwd = cwd
    this.env = env
    this.spawnImpl = spawnImpl
    this.logger = logger
    this.windowsVerbatimArguments = windowsVerbatimArguments
    this.graceMs = graceMs
    this.onEvent = onEvent
    this.onStderr = onStderr
    this.onExit = onExit
    this.onMalformed = onMalformed
    this.child = null
    this.pid = null
    this.started = false
    this.exited = false
    this.exitInfo = null
    this.lastStderr = []
    this._stopPromise = null
    this._resolveExit = null
    this.exitedPromise = new Promise((resolve) => {
      this._resolveExit = resolve
    })
  }

  start(prompt = '') {
    if (this.started) throw new Error('CodexProcess can only be started once')
    this.started = true
    try {
      const options = {
        cwd: this.cwd,
        env: this.env,
        stdio: ['pipe', 'pipe', 'pipe'],
        windowsHide: true,
      }
      if (this.windowsVerbatimArguments) options.windowsVerbatimArguments = true
      this.child = this.spawnImpl(this.command, this.args, options)
    } catch (error) {
      this.#settle({ code: null, signal: null, error })
      return
    }
    this.pid = this.child.pid ?? null
    const decoder = new JsonlDecoder((record) => this.onEvent?.(record), {
      onError: (error, line) => {
        this.logger?.debug?.(`codex-hub-bridge: malformed JSONL line ignored: ${error.message}`)
        this.onMalformed?.(error, line)
      },
    })
    this.child.stdout?.on('data', (chunk) => decoder.feed(chunk))
    this.child.stdout?.on('end', () => decoder.end())
    this.child.stderr?.setEncoding?.('utf8')
    this.child.stderr?.on('data', (chunk) => {
      for (const rawLine of String(chunk).split(/\r?\n/)) {
        const line = rawLine.trimEnd()
        if (line === '') continue
        this.lastStderr.push(line)
        if (this.lastStderr.length > 50) this.lastStderr.shift()
        this.onStderr?.(line)
      }
    })
    this.child.on('error', (error) => {
      decoder.end()
      this.#settle({ code: null, signal: null, error })
    })
    this.child.on('close', (code, signal) => {
      decoder.end()
      this.#settle({ code, signal, error: null })
    })
    const stdin = this.child.stdin
    if (stdin) {
      stdin.on('error', (error) => {
        if (error?.code !== 'EPIPE') {
          this.logger?.debug?.(`codex-hub-bridge: stdin error: ${error?.message ?? error}`)
        }
      })
      try {
        stdin.end(prompt ?? '', 'utf8')
      } catch (error) {
        this.logger?.debug?.(`codex-hub-bridge: stdin write failed: ${error?.message ?? error}`)
      }
    }
  }

  #settle(info) {
    if (this.exited) return
    this.exited = true
    this.exitInfo = info
    this._resolveExit?.(info)
    try {
      this.onExit?.(info)
    } catch (error) {
      this.logger?.warn?.(`codex-hub-bridge: exit handler failed: ${error?.message ?? error}`)
    }
  }

  async stop({ graceMs = this.graceMs } = {}) {
    if (this._stopPromise) return this._stopPromise
    if (this.exited || !this.child) return this.exitInfo
    this._stopPromise = (async () => {
      const child = this.child
      if (process.platform === 'win32') {
        if (child.pid) {
          try {
            spawnSync('taskkill', ['/PID', String(child.pid), '/T', '/F'], {
              stdio: 'ignore',
              windowsHide: true,
              timeout: 5_000,
            })
          } catch {
            // Fall back to Node's process kill below.
          }
        }
        if (!this.exited) {
          try {
            child.kill()
          } catch {
            // Already gone.
          }
        }
        await Promise.race([this.exitedPromise, delay(Math.max(graceMs, 500))])
      } else {
        try {
          child.kill('SIGTERM')
        } catch {
          // Already gone.
        }
        const exited = await Promise.race([
          this.exitedPromise.then(() => true),
          delay(graceMs).then(() => false),
        ])
        if (!exited && !this.exited) {
          try {
            child.kill('SIGKILL')
          } catch {
            // Already gone.
          }
          await Promise.race([this.exitedPromise, delay(1_000)])
        }
      }
      return this.exitInfo
    })()
    return this._stopPromise
  }
}
