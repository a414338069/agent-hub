export const DEFAULT_BASE_URL = 'http://127.0.0.1:7788'

export const DEFAULT_CONFIG = Object.freeze({
  baseUrl: DEFAULT_BASE_URL,
  model: null,
  thinking: null,
  piCommand: null,
  piCommandArgs: [],
  extensionPath: null,
  handoffTokenThreshold: 400_000,
  handoffRoundThreshold: 3,
  reconnectBaseDelayMs: 500,
  reconnectMaxDelayMs: 30_000,
  shutdownGraceMs: 5_000,
  childRestartDelayMs: 500,
  rpcTimeoutMs: 30_000,
})

export const THINKING_LEVELS = Object.freeze([
  'off',
  'minimal',
  'low',
  'medium',
  'high',
  'xhigh',
  'max',
])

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
    return model === '' ? null : Object.freeze({ model })
  }
  if (typeof value !== 'object' || Array.isArray(value)) {
    throw new TypeError('model must be null, a string, or an object { provider?, model }')
  }
  if (typeof value.model !== 'string' || value.model.trim() === '') {
    throw new TypeError('model.model must be a non-empty string')
  }
  if (
    value.provider !== undefined &&
    value.provider !== null &&
    typeof value.provider !== 'string'
  ) {
    throw new TypeError('model.provider must be a string when set')
  }
  const provider =
    typeof value.provider === 'string' && value.provider.trim() !== ''
      ? value.provider.trim()
      : null
  return Object.freeze({ ...(provider ? { provider } : {}), model: value.model.trim() })
}

export function normalizeThinking(value) {
  if (value === undefined || value === null) return null
  if (typeof value !== 'string') {
    throw new TypeError(`thinking must be null or one of ${THINKING_LEVELS.join(', ')}`)
  }
  const level = value.trim().toLowerCase()
  if (level === '') return null
  if (!THINKING_LEVELS.includes(level)) {
    throw new TypeError(`thinking must be null or one of ${THINKING_LEVELS.join(', ')}`)
  }
  return level
}

export function normalizeConfig(input = {}) {
  if (input === null || typeof input !== 'object' || Array.isArray(input)) {
    throw new TypeError('pi-hub-bridge config must be an object')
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
  positiveInteger(config.childRestartDelayMs, 'childRestartDelayMs')
  positiveInteger(config.rpcTimeoutMs, 'rpcTimeoutMs')

  config.model = normalizeModel(config.model)
  config.thinking = normalizeThinking(config.thinking)

  if (config.piCommand === '') config.piCommand = null
  if (config.piCommand !== null && typeof config.piCommand !== 'string') {
    throw new TypeError('piCommand must be null or a non-empty string')
  }
  if (typeof config.piCommand === 'string') config.piCommand = config.piCommand.trim() || null

  if (!Array.isArray(config.piCommandArgs)) {
    throw new TypeError('piCommandArgs must be an array of strings')
  }
  if (!config.piCommandArgs.every((item) => typeof item === 'string')) {
    throw new TypeError('piCommandArgs must be an array of strings')
  }
  config.piCommandArgs = [...config.piCommandArgs]

  if (config.extensionPath === '') config.extensionPath = null
  if (config.extensionPath !== null && typeof config.extensionPath !== 'string') {
    throw new TypeError('extensionPath must be null or a non-empty string')
  }
  if (typeof config.extensionPath === 'string') {
    config.extensionPath = config.extensionPath.trim() || null
  }

  return Object.freeze(config)
}

function parseCliArgs(argv = []) {
  const result = {}
  const takesValue = new Map([
    ['--base-url', 'baseUrl'],
    ['--model', 'model'],
    ['--thinking', 'thinking'],
    ['--pi-command', 'piCommand'],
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

/**
 * Worker configuration comes from environment variables first, then explicit
 * CLI flags. Unknown CLI flags fail fast instead of being silently ignored.
 */
export function loadWorkerConfig(env = process.env, argv = []) {
  const cli = parseCliArgs(argv)
  if (cli.help) return { help: true }
  const baseUrl = cli.baseUrl ?? env.AGENT_HUB_BASE_URL ?? env.AGENT_HUB_URL
  const model = cli.model ?? env.AGENT_HUB_PI_MODEL
  const thinking = cli.thinking ?? env.AGENT_HUB_PI_THINKING
  let piCommandArgs
  if (env.AGENT_HUB_PI_CMD_ARGS !== undefined && env.AGENT_HUB_PI_CMD_ARGS.trim() !== '') {
    try {
      piCommandArgs = JSON.parse(env.AGENT_HUB_PI_CMD_ARGS)
    } catch (error) {
      throw new TypeError(`AGENT_HUB_PI_CMD_ARGS must be a JSON string array: ${error.message}`)
    }
  }
  return normalizeConfig({
    baseUrl,
    model,
    thinking,
    piCommand: cli.piCommand ?? env.AGENT_HUB_PI_CMD,
    piCommandArgs,
    extensionPath: env.AGENT_HUB_PI_EXTENSION,
    handoffTokenThreshold: envInteger(env, 'AGENT_HUB_HANDOFF_TOKEN_THRESHOLD'),
    handoffRoundThreshold: envInteger(env, 'AGENT_HUB_HANDOFF_ROUND_THRESHOLD'),
    reconnectBaseDelayMs: envInteger(env, 'AGENT_HUB_RECONNECT_BASE_MS'),
    reconnectMaxDelayMs: envInteger(env, 'AGENT_HUB_RECONNECT_MAX_MS'),
    shutdownGraceMs: envInteger(env, 'AGENT_HUB_SHUTDOWN_GRACE_MS'),
    childRestartDelayMs: envInteger(env, 'AGENT_HUB_CHILD_RESTART_MS'),
    rpcTimeoutMs: envInteger(env, 'AGENT_HUB_RPC_TIMEOUT_MS'),
  })
}

export function loadExtensionConfig(env = process.env, runtime = {}) {
  const rawId = env.AGENT_HUB_WORK_PACKAGE_ID
  const hasId = rawId !== undefined && rawId !== null && String(rawId).trim() !== ''
  let workPackageId = null
  if (hasId) {
    const value = Number(String(rawId).trim())
    if (!Number.isSafeInteger(value) || value <= 0) {
      throw new TypeError('AGENT_HUB_WORK_PACKAGE_ID must be a positive integer')
    }
    workPackageId = value
  }
  const rawInitiative = env.AGENT_HUB_INITIATIVE_ID
  let initiativeId = null
  if (rawInitiative !== undefined && String(rawInitiative).trim() !== '') {
    const value = Number(String(rawInitiative).trim())
    if (Number.isSafeInteger(value) && value > 0) initiativeId = value
  }
  const rawSession = env.AGENT_HUB_SESSION_ID
  const sessionId =
    typeof rawSession === 'string' && rawSession.trim() !== ''
      ? rawSession.trim()
      : typeof runtime.sessionId === 'string' && runtime.sessionId.trim() !== ''
        ? runtime.sessionId.trim()
        : null
  const baseUrl = String(
    runtime.baseUrl ?? env.AGENT_HUB_BASE_URL ?? env.AGENT_HUB_URL ?? DEFAULT_BASE_URL,
  )
    .trim()
    .replace(/\/+$/, '')
  return Object.freeze({
    managed: workPackageId !== null,
    workPackageId,
    initiativeId,
    sessionId,
    baseUrl,
  })
}

export function joinUrl(baseUrl, path) {
  const root = String(baseUrl).replace(/\/+$/, '')
  const suffix = String(path).startsWith('/') ? String(path) : `/${path}`
  return `${root}${suffix}`
}
