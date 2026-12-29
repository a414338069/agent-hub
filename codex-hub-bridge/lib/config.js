import { tmpdir } from 'node:os'
import { join } from 'node:path'

export const DEFAULT_BASE_URL = 'http://127.0.0.1:7788'
export const DEFAULT_SANDBOX_MODE = 'workspace-write'
export const DEFAULT_AGENT_HUB_COMMAND = 'agent-hub'
export const DEFAULT_STATE_DIR = join(tmpdir(), 'agent-hub-codex-bridge')

export const DEFAULT_CONFIG = Object.freeze({
  baseUrl: DEFAULT_BASE_URL,
  model: null,
  effort: null,
  sandboxMode: DEFAULT_SANDBOX_MODE,
  codexCommand: null,
  codexCommandArgs: [],
  agentHubCommand: DEFAULT_AGENT_HUB_COMMAND,
  stateDir: DEFAULT_STATE_DIR,
  handoffTokenThreshold: 400_000,
  handoffRoundThreshold: 3,
  reconnectBaseDelayMs: 500,
  reconnectMaxDelayMs: 30_000,
  shutdownGraceMs: 5_000,
  rotationGraceMs: 5_000,
  gateEchoWindowMs: 15_000,
})

function positiveInteger(value, name) {
  if (!Number.isSafeInteger(value) || value <= 0) {
    throw new TypeError(`${name} must be a positive integer`)
  }
  return value
}

function nonNegativeInteger(value, name) {
  if (!Number.isSafeInteger(value) || value < 0) {
    throw new TypeError(`${name} must be a non-negative integer`)
  }
  return value
}

export function normalizeModel(value) {
  if (value === undefined || value === null) return null
  if (typeof value === 'string') {
    const model = value.trim()
    return model === '' ? null : model
  }
  if (typeof value !== 'object' || Array.isArray(value)) {
    throw new TypeError('model must be null, a string, or an object { model }')
  }
  if (typeof value.model !== 'string' || value.model.trim() === '') {
    throw new TypeError('model.model must be a non-empty string')
  }
  return value.model.trim()
}

function normalizeToken(value, name) {
  if (value === undefined || value === null) return null
  if (typeof value !== 'string') {
    throw new TypeError(`${name} must be null or a string`)
  }
  const trimmed = value.trim()
  if (trimmed === '') return null
  if (/[\u0000-\u001f\u007f]/.test(trimmed)) {
    throw new TypeError(`${name} must not contain control characters`)
  }
  if (/\s/.test(trimmed)) {
    throw new TypeError(`${name} must not contain whitespace`)
  }
  return trimmed
}

export function normalizeEffort(value) {
  return normalizeToken(value, 'effort')
}

export function normalizeSandboxMode(value) {
  const mode = normalizeToken(value, 'sandboxMode')
  return mode ?? DEFAULT_SANDBOX_MODE
}

function normalizeOptionalString(value, name) {
  if (value === undefined || value === null) return null
  if (typeof value !== 'string') {
    throw new TypeError(`${name} must be null or a non-empty string`)
  }
  const trimmed = value.trim()
  return trimmed === '' ? null : trimmed
}

export function normalizeConfig(input = {}) {
  if (input === null || typeof input !== 'object' || Array.isArray(input)) {
    throw new TypeError('codex-hub-bridge config must be an object')
  }
  const defined = Object.fromEntries(
    Object.entries(input).filter(([, value]) => value !== undefined),
  )
  const config = { ...DEFAULT_CONFIG, ...defined }

  if (typeof config.baseUrl !== 'string' || config.baseUrl.trim() === '') {
    throw new TypeError('baseUrl must be a non-empty http(s) URL')
  }
  let parsed
  try {
    parsed = new URL(config.baseUrl)
  } catch {
    throw new TypeError(`baseUrl is not a valid URL: ${config.baseUrl}`)
  }
  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
    throw new TypeError('baseUrl must use http or https')
  }
  config.baseUrl = config.baseUrl.trim().replace(/\/+$/, '')

  positiveInteger(config.handoffTokenThreshold, 'handoffTokenThreshold')
  positiveInteger(config.handoffRoundThreshold, 'handoffRoundThreshold')
  positiveInteger(config.reconnectBaseDelayMs, 'reconnectBaseDelayMs')
  positiveInteger(config.reconnectMaxDelayMs, 'reconnectMaxDelayMs')
  if (config.reconnectMaxDelayMs < config.reconnectBaseDelayMs) {
    throw new TypeError('reconnectMaxDelayMs must be >= reconnectBaseDelayMs')
  }
  nonNegativeInteger(config.shutdownGraceMs, 'shutdownGraceMs')
  nonNegativeInteger(config.rotationGraceMs, 'rotationGraceMs')
  nonNegativeInteger(config.gateEchoWindowMs, 'gateEchoWindowMs')

  config.model = normalizeModel(config.model)
  config.effort = normalizeEffort(config.effort)
  config.sandboxMode = normalizeSandboxMode(config.sandboxMode)

  config.codexCommand = normalizeOptionalString(config.codexCommand, 'codexCommand')
  if (!Array.isArray(config.codexCommandArgs)) {
    throw new TypeError('codexCommandArgs must be an array of strings')
  }
  if (!config.codexCommandArgs.every((item) => typeof item === 'string')) {
    throw new TypeError('codexCommandArgs must be an array of strings')
  }
  config.codexCommandArgs = [...config.codexCommandArgs]

  const agentHubCommand = normalizeOptionalString(config.agentHubCommand, 'agentHubCommand')
  config.agentHubCommand = agentHubCommand ?? DEFAULT_AGENT_HUB_COMMAND

  const stateDir = normalizeOptionalString(config.stateDir, 'stateDir')
  config.stateDir = stateDir ?? DEFAULT_STATE_DIR

  return Object.freeze(config)
}

function parseCliArgs(argv = []) {
  const result = {}
  const takesValue = new Map([
    ['--base-url', 'baseUrl'],
    ['--model', 'model'],
    ['--effort', 'effort'],
    ['--thinking', 'effort'],
    ['--sandbox', 'sandboxMode'],
    ['--sandbox-mode', 'sandboxMode'],
    ['--permission-mode', 'sandboxMode'],
    ['--codex-command', 'codexCommand'],
    ['--agent-hub', 'agentHubCommand'],
    ['--state-dir', 'stateDir'],
  ])
  for (let index = 0; index < argv.length; index += 1) {
    const raw = argv[index]
    if (raw === '--help' || raw === '-h') {
      result.help = true
      continue
    }
    const eq = raw.indexOf('=')
    const flag = eq === -1 ? raw : raw.slice(0, eq)
    const key = takesValue.get(flag)
    if (!key) {
      throw new Error(`unknown worker option: ${raw}`)
    }
    const value = eq === -1 ? argv[++index] : raw.slice(eq + 1)
    if (value === undefined) throw new Error(`missing value for ${flag}`)
    result[key] = value
  }
  return result
}

function envInteger(env, name) {
  if (env[name] === undefined || String(env[name]).trim() === '') return undefined
  const value = Number(env[name])
  if (!Number.isFinite(value)) {
    throw new TypeError(`${name} must be an integer`)
  }
  return Math.trunc(value)
}

function nonEmpty(value) {
  if (typeof value !== 'string') return undefined
  const trimmed = value.trim()
  return trimmed === '' ? undefined : trimmed
}

/**
 * Worker configuration comes from environment variables first, then explicit
 * CLI flags. Unknown CLI flags fail fast instead of being silently ignored.
 */
export function loadWorkerConfig(env = process.env, argv = []) {
  const cli = parseCliArgs(argv)
  if (cli.help) return { help: true }
  const baseUrl = cli.baseUrl ?? nonEmpty(env.AGENT_HUB_BASE_URL) ?? nonEmpty(env.AGENT_HUB_URL)
  const model =
    cli.model ??
    nonEmpty(env.AGENT_HUB_CODEX_MODEL) ??
    nonEmpty(env.AGENT_HUB_MODEL)
  const effort =
    cli.effort ??
    nonEmpty(env.AGENT_HUB_CODEX_EFFORT) ??
    nonEmpty(env.AGENT_HUB_CODEX_THINKING) ??
    nonEmpty(env.AGENT_HUB_THINKING_EFFORT)
  const sandboxMode =
    cli.sandboxMode ??
    nonEmpty(env.AGENT_HUB_CODEX_SANDBOX_MODE) ??
    nonEmpty(env.AGENT_HUB_CODEX_SANDBOX) ??
    nonEmpty(env.AGENT_HUB_PERMISSION_MODE)
  const agentHubCommand =
    cli.agentHubCommand ??
    nonEmpty(env.AGENT_HUB_CLI_PATH) ??
    nonEmpty(env.AGENT_HUB_CLI) ??
    nonEmpty(env.AGENT_HUB_AGENT_HUB_CMD)
  let codexCommandArgs
  if (env.AGENT_HUB_CODEX_CMD_ARGS !== undefined && env.AGENT_HUB_CODEX_CMD_ARGS.trim() !== '') {
    try {
      codexCommandArgs = JSON.parse(env.AGENT_HUB_CODEX_CMD_ARGS)
    } catch (error) {
      throw new TypeError(
        `AGENT_HUB_CODEX_CMD_ARGS must be a JSON string array: ${error.message}`,
      )
    }
  }
  return normalizeConfig({
    baseUrl,
    model,
    effort,
    sandboxMode,
    codexCommand: cli.codexCommand ?? env.AGENT_HUB_CODEX_CMD,
    codexCommandArgs,
    agentHubCommand,
    stateDir: cli.stateDir ?? nonEmpty(env.AGENT_HUB_CODEX_STATE_DIR),
    handoffTokenThreshold: envInteger(env, 'AGENT_HUB_HANDOFF_TOKEN_THRESHOLD'),
    handoffRoundThreshold: envInteger(env, 'AGENT_HUB_HANDOFF_ROUND_THRESHOLD'),
    reconnectBaseDelayMs: envInteger(env, 'AGENT_HUB_RECONNECT_BASE_MS'),
    reconnectMaxDelayMs: envInteger(env, 'AGENT_HUB_RECONNECT_MAX_MS'),
    shutdownGraceMs: envInteger(env, 'AGENT_HUB_SHUTDOWN_GRACE_MS'),
    rotationGraceMs: envInteger(env, 'AGENT_HUB_ROTATION_GRACE_MS'),
    gateEchoWindowMs: envInteger(env, 'AGENT_HUB_GATE_ECHO_MS'),
  })
}

export function joinUrl(baseUrl, path) {
  const root = String(baseUrl).replace(/\/+$/, '')
  const suffix = String(path).startsWith('/') ? String(path) : `/${path}`
  return `${root}${suffix}`
}
