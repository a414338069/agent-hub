import test from 'node:test'
import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  makeInitiative,
  makeWorkPackage,
  startMockHub,
  worktreePathFor,
} from './support/mock-hub.mjs'

const WORKER_MJS = fileURLToPath(new URL('../worker.mjs', import.meta.url))
const FAKE_CHILD = fileURLToPath(new URL('./fixtures/fake-pi-child.mjs', import.meta.url))

function delay(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

async function waitFor(predicate, { timeout = 10_000, interval = 25, message = 'condition' } = {}) {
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
  const dir = mkdtempSync(join(tmpdir(), 'pi-hub-bridge-managed-'))
  return {
    dir,
    logPath: join(dir, 'fake-pi.log'),
    cleanup() {
      rmSync(dir, { recursive: true, force: true })
    },
  }
}

function readLog(logPath) {
  if (!logPath || !existsSync(logPath)) return []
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

function workerEnv(extra = {}) {
  const env = { ...process.env }
  for (const key of Object.keys(env)) {
    if (key.startsWith('AGENT_HUB_')) delete env[key]
  }
  delete env.FAKE_PI_LOG
  return { ...env, ...extra }
}

function baseManagedEnv(temp, extra = {}) {
  return workerEnv({
    AGENT_HUB_MANAGED_BY_HUB: '1',
    AGENT_HUB_PI_CMD: process.execPath,
    AGENT_HUB_PI_CMD_ARGS: JSON.stringify([FAKE_CHILD]),
    FAKE_PI_LOG: temp.logPath,
    AGENT_HUB_SHUTDOWN_GRACE_MS: '500',
    AGENT_HUB_CHILD_RESTART_MS: '50',
    AGENT_HUB_RECONNECT_BASE_MS: '20',
    AGENT_HUB_RECONNECT_MAX_MS: '50',
    AGENT_HUB_RPC_TIMEOUT_MS: '10000',
    ...extra,
  })
}

function startWorkerProcess(baseUrl, env, cwd) {
  const child = spawn(process.execPath, [WORKER_MJS, '--base-url', baseUrl], {
    cwd,
    env,
    stdio: ['pipe', 'pipe', 'pipe'],
    windowsHide: true,
  })
  let stdout = ''
  let stderr = ''
  child.stdout?.setEncoding?.('utf8')
  child.stdout?.on('data', (chunk) => {
    stdout += chunk
  })
  child.stderr?.setEncoding?.('utf8')
  child.stderr?.on('data', (chunk) => {
    stderr += chunk
  })
  child.stdin?.on('error', () => {
    // EPIPE after the worker exited first is expected during cleanup.
  })
  let exited = false
  let exitResult = null
  const exitPromise = new Promise((resolve) => {
    child.once('exit', (code, signal) => {
      exited = true
      exitResult = { code, signal }
      resolve(exitResult)
    })
  })
  return {
    child,
    exitPromise,
    get exited() {
      return exited
    },
    get exitResult() {
      return exitResult
    },
    get stdout() {
      return stdout
    },
    get stderr() {
      return stderr
    },
    async waitForExit(timeoutMs = 10_000) {
      if (exited) return exitResult
      let timer
      try {
        return await Promise.race([
          exitPromise,
          new Promise((_, reject) => {
            timer = setTimeout(() => {
              reject(
                new Error(
                  `worker did not exit within ${timeoutMs}ms\n--- worker stderr ---\n${stderr}\n--- worker stdout ---\n${stdout}`,
                ),
              )
            }, timeoutMs)
          }),
        ])
      } finally {
        clearTimeout(timer)
      }
    },
    async forceStop() {
      if (exited) return
      try {
        child.kill('SIGKILL')
      } catch {
        // Already gone.
      }
      await Promise.race([exitPromise, delay(1000)])
    },
  }
}

function killPid(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return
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

/**
 * Cross-platform liveness probe. On Windows `process.kill(pid, 0)` can report
 * stale handles for exited console processes, so prefer `tasklist` and fall
 * back to signal 0 only if tasklist itself is unavailable.
 */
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

function closeWorkerStdin(worker) {
  const stdin = worker.child.stdin
  if (!stdin || stdin.destroyed) return
  try {
    stdin.end()
  } catch {
    // Worker may have exited already.
  }
}

function killFakePiChildren(temp) {
  for (const entry of readLog(temp.logPath)) {
    const pid = Number(entry?.pid)
    if (Number.isInteger(pid) && pid > 0 && pid !== process.pid) killPid(pid)
  }
}

function prepareWorktree(initiative, pkg) {
  const path = worktreePathFor(initiative, pkg)
  mkdirSync(path, { recursive: true })
  return path
}

test(
  'managed worker exits 0 on stdin EOF and stops its fake pi child',
  { timeout: 40_000 },
  async () => {
    const temp = setupTemp()
    let server
    let worker
    try {
      const initiative = makeInitiative({ id: 1, code: 'REQ-LIFE', max_concurrency: 3 })
      const pkg = makeWorkPackage({
        id: 1,
        code: 'WP-LIFE',
        initiative_id: 1,
        description: '托管模式生命周期工作包',
      })
      prepareWorktree(initiative, pkg)
      server = await startMockHub({
        initiatives: [initiative],
        packages: [pkg],
        harnessStatus: { seats: { tech_leads: ['pi_agent'] } },
      })

      worker = startWorkerProcess(server.url, baseManagedEnv(temp), temp.dir)

      await waitFor(
        () => {
          const log = readLog(temp.logPath)
          return (
            log.some((entry) => entry.event === 'start') &&
            log.some((entry) => entry.event === 'turn-done')
          )
        },
        { timeout: 15_000, message: 'fake pi child to start and finish a turn' },
      )
      await waitFor(() => server.sseConnections.length >= 1, {
        timeout: 5_000,
        message: 'worker SSE connection',
      })

      const piPids = [
        ...new Set(
          readLog(temp.logPath)
            .map((entry) => Number(entry.pid))
            .filter((pid) => Number.isInteger(pid) && pid > 0),
        ),
      ]
      assert.ok(piPids.length >= 1, 'fake pi child must have logged its pid')
      for (const pid of piPids) {
        assert.equal(isProcessAlive(pid), true, `fake pi child ${pid} should be running before EOF`)
      }
      assert.equal(worker.exited, false, 'worker must still be running before EOF')

      closeWorkerStdin(worker)
      const result = await worker.waitForExit(10_000)
      assert.equal(
        result.code,
        0,
        `worker should exit with code 0 on stdin EOF (signal ${result.signal})\nstderr:\n${worker.stderr}`,
      )
      assert.equal(result.signal, null)

      for (const pid of piPids) {
        await waitFor(() => !isProcessAlive(pid), {
          timeout: 5_000,
          message: `fake pi child ${pid} to be cleaned up`,
        })
      }
    } finally {
      if (worker) await worker.forceStop().catch(() => {})
      killFakePiChildren(temp)
      if (server) await server.close().catch(() => {})
      temp.cleanup()
    }
  },
)

test(
  'managed worker exits 0 on stdin EOF even when idle with no packages',
  { timeout: 30_000 },
  async () => {
    const temp = setupTemp()
    let server
    let worker
    try {
      server = await startMockHub({ initiatives: [], packages: [] })
      worker = startWorkerProcess(server.url, baseManagedEnv(temp), temp.dir)

      await waitFor(() => server.sseConnections.length >= 1, {
        timeout: 10_000,
        message: 'idle worker SSE connection',
      })
      assert.equal(worker.exited, false, 'worker must stay alive while the hub holds stdin open')

      closeWorkerStdin(worker)
      const result = await worker.waitForExit(10_000)
      assert.equal(
        result.code,
        0,
        `idle worker should exit with code 0 on stdin EOF (signal ${result.signal})\nstderr:\n${worker.stderr}`,
      )
      assert.equal(result.signal, null)
      assert.equal(readLog(temp.logPath).length, 0, 'idle worker must not spawn any pi child')
    } finally {
      if (worker) await worker.forceStop().catch(() => {})
      killFakePiChildren(temp)
      if (server) await server.close().catch(() => {})
      temp.cleanup()
    }
  },
)

test(
  'manual worker without AGENT_HUB_MANAGED_BY_HUB survives stdin EOF and exits on SIGTERM',
  { timeout: 30_000 },
  async () => {
    const temp = setupTemp()
    let server
    let worker
    try {
      server = await startMockHub({ initiatives: [], packages: [] })
      const env = baseManagedEnv(temp)
      delete env.AGENT_HUB_MANAGED_BY_HUB
      worker = startWorkerProcess(server.url, env, temp.dir)

      await waitFor(() => server.sseConnections.length >= 1, {
        timeout: 10_000,
        message: 'manual worker SSE connection',
      })

      closeWorkerStdin(worker)
      await delay(300)
      assert.equal(
        worker.exited,
        false,
        `manual worker must keep running after stdin EOF\nstderr:\n${worker.stderr}`,
      )

      if (process.platform === 'win32') worker.child.kill()
      else worker.child.kill('SIGTERM')
      const result = await worker.waitForExit(10_000)
      assert.ok(result, 'manual worker must exit after termination request')
      if (process.platform !== 'win32') {
        assert.equal(
          result.code,
          0,
          `manual worker should exit with code 0 on SIGTERM (signal ${result.signal})\nstderr:\n${worker.stderr}`,
        )
      }
    } finally {
      if (worker) await worker.forceStop().catch(() => {})
      killFakePiChildren(temp)
      if (server) await server.close().catch(() => {})
      temp.cleanup()
    }
  },
)
