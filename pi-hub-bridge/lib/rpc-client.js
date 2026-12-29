import { spawn as nodeSpawn } from 'node:child_process'

/**
 * Strict LF-framed JSONL decoder. Records are split only on byte 0x0A; an
 * optional preceding CR is stripped to accept CRLF. U+2028 / U+2029 inside
 * JSON strings are data and never record boundaries (unlike Node readline).
 */
export class JsonlDecoder {
  constructor(onRecord, { onError } = {}) {
    if (typeof onRecord !== 'function') throw new TypeError('onRecord must be a function')
    this.onRecord = onRecord
    this.onError = onError
    this.buffer = Buffer.alloc(0)
  }

  feed(chunk) {
    if (chunk === undefined || chunk === null) return
    const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk)
    if (buf.length === 0) return
    this.buffer = this.buffer.length === 0 ? buf : Buffer.concat([this.buffer, buf])
    let start = 0
    while (true) {
      const newline = this.buffer.indexOf(0x0a, start)
      if (newline === -1) break
      let end = newline
      if (end > start && this.buffer[end - 1] === 0x0d) end -= 1
      const line = this.buffer.subarray(start, end)
      start = newline + 1
      if (line.length > 0) this.#emit(line)
    }
    if (start >= this.buffer.length) {
      this.buffer = Buffer.alloc(0)
    } else {
      this.buffer = Buffer.from(this.buffer.subarray(start))
    }
  }

  end() {
    if (this.buffer.length === 0) return
    let line = this.buffer
    if (line.length > 0 && line[line.length - 1] === 0x0d) {
      line = line.subarray(0, line.length - 1)
    }
    this.buffer = Buffer.alloc(0)
    if (line.length > 0) this.#emit(line)
  }

  #emit(line) {
    const text = line.toString('utf8')
    if (text.trim() === '') return
    let record
    try {
      record = JSON.parse(text)
    } catch (error) {
      this.onError?.(error, text)
      return
    }
    this.onRecord(record)
  }
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

/**
 * Pi RPC subprocess client. It owns one `pi --mode rpc` child, correlates
 * command responses by id, and streams session events to listeners. Closing
 * stdin requests an orderly Pi shutdown; signals are only escalation.
 */
export class RpcClient {
  constructor({
    command = 'pi',
    args = [],
    cwd,
    env = process.env,
    logger = console,
    spawnImpl = nodeSpawn,
    rpcTimeoutMs = 30_000,
    shutdownGraceMs = 5_000,
  }) {
    this.command = command
    this.args = [...args]
    this.cwd = cwd
    this.env = env
    this.logger = logger
    this.spawnImpl = spawnImpl
    this.rpcTimeoutMs = rpcTimeoutMs
    this.shutdownGraceMs = shutdownGraceMs
    this.child = null
    this.decoder = null
    this.listeners = new Set()
    this.pending = new Map()
    this.nextId = 1
    this.stderrLines = []
    this.exited = true
    this.exitInfo = null
    this.exitPromise = Promise.resolve(null)
    this.resolveExit = null
    this.writeChain = Promise.resolve()
  }

  get pid() {
    return this.child?.pid ?? null
  }

  get isRunning() {
    return Boolean(this.child) && !this.exited
  }

  onEvent(listener) {
    if (typeof listener !== 'function') throw new TypeError('listener must be a function')
    this.listeners.add(listener)
    return () => this.listeners.delete(listener)
  }

  start() {
    if (this.child) return this
    this.exited = false
    this.exitInfo = null
    this.exitPromise = new Promise((resolve) => {
      this.resolveExit = resolve
    })
    const child = this.spawnImpl(this.command, this.args, {
      cwd: this.cwd,
      env: this.env,
      stdio: ['pipe', 'pipe', 'pipe'],
      windowsHide: true,
    })
    this.child = child
    this.decoder = new JsonlDecoder((record) => this.#onRecord(record), {
      onError: (error, line) => {
        this.logger?.warn?.(
          `pi-hub-bridge: ignoring malformed RPC line (${error?.message ?? error}): ${line.slice(0, 200)}`,
        )
      },
    })
    child.stdout?.on('data', (chunk) => this.decoder.feed(chunk))
    child.stdout?.on('end', () => this.decoder?.end())
    child.stderr?.setEncoding?.('utf8')
    child.stderr?.on('data', (text) => {
      for (const raw of String(text).split(/\r?\n/)) {
        const line = raw.trim()
        if (line === '') continue
        this.stderrLines.push(line)
        if (this.stderrLines.length > 80) this.stderrLines.shift()
        this.logger?.debug?.(`pi-hub-bridge: pi stderr: ${line}`)
      }
    })
    child.stdin?.on('error', () => {
      // EPIPE during shutdown is expected; pending commands reject on exit.
    })
    child.on('error', (error) => {
      this.#onExit(null, null, error)
    })
    child.on('exit', (code, signal) => {
      this.decoder?.end()
      this.#onExit(code, signal, null)
    })
    return this
  }

  #onExit(code, signal, error) {
    if (this.exited) return
    this.exited = true
    this.child = null
    const suffix = error
      ? `: ${error.message}`
      : ` (code ${code ?? 'null'}, signal ${signal ?? 'null'})`
    const detail = this.stderrLines.length > 0 ? `; stderr: ${this.stderrLines.slice(-3).join(' | ')}` : ''
    const exitError = new Error(`pi rpc process exited${suffix}${detail}`, error ? { cause: error } : undefined)
    for (const [id, pending] of this.pending) {
      clearTimeout(pending.timer)
      pending.reject(exitError)
      this.pending.delete(id)
    }
    this.exitInfo = { code, signal, error }
    const info = this.exitInfo
    this.resolveExit?.(info)
    this.resolveExit = null
    this.#emit({ type: 'child_exit', code, signal, ...(error ? { error } : {}) })
  }

  #emit(record) {
    for (const listener of [...this.listeners]) {
      try {
        listener(record)
      } catch (error) {
        this.logger?.warn?.(`pi-hub-bridge: RPC event listener failed: ${error?.message ?? error}`)
      }
    }
  }

  #onRecord(record) {
    if (!record || typeof record !== 'object') return
    if (record.type === 'response') {
      const id = record.id
      if (id !== undefined && this.pending.has(id)) {
        const pending = this.pending.get(id)
        this.pending.delete(id)
        clearTimeout(pending.timer)
        if (record.success === false) {
          const error = new Error(`pi rpc ${record.command ?? 'command'} failed: ${record.error ?? 'unknown error'}`)
          error.response = record
          pending.reject(error)
        } else {
          pending.resolve(record)
        }
        return
      }
      this.#emit(record)
      return
    }
    if (record.type === 'extension_ui_request') {
      const dialogMethods = new Set(['select', 'confirm', 'input', 'editor'])
      if (dialogMethods.has(record.method) && record.id !== undefined) {
        this.#writeLine(
          `${JSON.stringify({ type: 'extension_ui_response', id: record.id, cancelled: true })}\n`,
        ).catch(() => {})
      }
      return
    }
    this.#emit(record)
  }

  #writeLine(line) {
    const run = async () => {
      const child = this.child
      if (!child || !child.stdin || child.stdin.destroyed || child.stdin.writableEnded) {
        throw new Error('pi rpc stdin is not writable')
      }
      await new Promise((resolve, reject) => {
        let settled = false
        const cleanup = () => {
          child.stdin.off('drain', onDrain)
          child.off('close', onClose)
          child.off('error', onError)
        }
        const done = (error) => {
          if (settled) return
          settled = true
          cleanup()
          if (error) reject(error)
          else resolve()
        }
        const onDrain = () => done()
        const onClose = () => done(new Error('pi rpc process exited while writing command'))
        const onError = (error) => done(error)
        const ok = child.stdin.write(line, (error) => {
          if (error) done(error)
        })
        if (ok) {
          done()
        } else {
          child.stdin.once('drain', onDrain)
          child.once('close', onClose)
          child.once('error', onError)
        }
      })
    }
    const next = this.writeChain.catch(() => {}).then(run)
    this.writeChain = next.catch(() => {})
    return next
  }

  async send(command, { timeoutMs = this.rpcTimeoutMs } = {}) {
    if (!this.isRunning) throw new Error('pi rpc process is not running')
    const id = command.id ?? `req-${this.nextId++}`
    const record = { ...command, id }
    const response = new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        if (!this.pending.has(id)) return
        this.pending.delete(id)
        reject(new Error(`pi rpc ${command.type ?? 'command'} timed out after ${timeoutMs}ms`))
      }, timeoutMs)
      this.pending.set(id, { resolve, reject, timer })
    })
    try {
      await this.#writeLine(`${JSON.stringify(record)}\n`)
    } catch (error) {
      const pending = this.pending.get(id)
      if (pending) {
        clearTimeout(pending.timer)
        this.pending.delete(id)
      }
      response.catch(() => {})
      throw error
    }
    return response
  }

  async prompt(message, { streamingBehavior, images } = {}) {
    if (typeof message !== 'string' || message.trim() === '') {
      throw new TypeError('prompt message must not be empty')
    }
    const command = { type: 'prompt', message }
    if (streamingBehavior) command.streamingBehavior = streamingBehavior
    if (Array.isArray(images) && images.length > 0) command.images = images
    return this.send(command)
  }

  followUp(message) {
    return this.send({ type: 'follow_up', message })
  }

  steer(message) {
    return this.send({ type: 'steer', message })
  }

  getState() {
    return this.send({ type: 'get_state' })
  }

  closeStdin() {
    const child = this.child
    if (!child?.stdin || child.stdin.destroyed || child.stdin.writableEnded) return
    try {
      child.stdin.end()
    } catch {
      // Best effort: process may already be exiting.
    }
  }

  /**
   * Orderly shutdown: close stdin first, wait up to graceMs for exit, then
   * escalate to SIGTERM and finally SIGKILL.
   */
  async stop({ graceMs = this.shutdownGraceMs } = {}) {
    const child = this.child
    if (!child) {
      await Promise.race([this.exitPromise, sleep(0)])
      return this.exitInfo
    }
    this.closeStdin()
    const waitExit = async (ms) => {
      if (this.exited) return true
      const result = await Promise.race([
        this.exitPromise.then(() => true),
        sleep(ms).then(() => false),
      ])
      return result
    }
    if (await waitExit(graceMs)) return this.exitInfo
    try {
      child.kill('SIGTERM')
    } catch {
      // Process may already have gone away.
    }
    if (await waitExit(1000)) return this.exitInfo
    try {
      child.kill('SIGKILL')
    } catch {
      // Best effort.
    }
    await waitExit(500)
    return this.exitInfo
  }
}
