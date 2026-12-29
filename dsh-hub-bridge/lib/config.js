export const DEFAULT_CONFIG = Object.freeze({
  baseUrl: 'http://127.0.0.1:7788',
  model: null,
  reasoningEffort: null,
  handoffTokenThreshold: 400_000,
  handoffRoundThreshold: 3,
  heartbeatIntervalMs: 30_000,
  reconnectBaseDelayMs: 500,
  reconnectMaxDelayMs: 30_000,
})

export const TOP_LEVEL_REASONING_EFFORTS = Object.freeze(['low', 'medium', 'high', 'max'])

function positiveInteger(value, name) {
  if (!Number.isSafeInteger(value) || value <= 0) {
    throw new TypeError(`${name} must be a positive integer`)
  }
  return value
}

export function normalizeModel(value) {
  if (value === undefined || value === null) return null
  if (typeof value !== 'object' || Array.isArray(value)) {
    throw new TypeError('model must be null or an object { provider, model, reasoningEffort? }')
  }
  if (typeof value.provider !== 'string' || typeof value.model !== 'string') {
    throw new TypeError('model must be null or an object { provider, model, reasoningEffort? }')
  }
  const provider = value.provider.trim()
  const model = value.model.trim()
  if (provider === '' && model === '') return null
  if (provider === '' || model === '') {
    throw new TypeError('model.provider and model.model must both be set')
  }
  const result = { provider, model }
  if (value.reasoningEffort !== undefined && value.reasoningEffort !== null) {
    if (typeof value.reasoningEffort !== 'string') {
      throw new TypeError('model.reasoningEffort must be a string')
    }
    const effort = value.reasoningEffort.trim()
    if (effort !== '') result.reasoningEffort = effort
  }
  return Object.freeze(result)
}

export function normalizeReasoningEffort(value) {
  if (value === undefined || value === null) return null
  if (typeof value !== 'string') {
    throw new TypeError('reasoningEffort must be null or one of low, medium, high, max')
  }
  const effort = value.trim()
  if (effort === '') return null
  if (!TOP_LEVEL_REASONING_EFFORTS.includes(effort)) {
    throw new TypeError('reasoningEffort must be null or one of low, medium, high, max')
  }
  return effort
}

export function normalizeConfig(input = {}) {
  if (input === null || typeof input !== 'object' || Array.isArray(input)) {
    throw new TypeError('agent-hub bridge config must be an object')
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
  config.baseUrl = config.baseUrl.replace(/\/+$/, '')

  positiveInteger(config.handoffTokenThreshold, 'handoffTokenThreshold')
  positiveInteger(config.handoffRoundThreshold, 'handoffRoundThreshold')
  positiveInteger(config.heartbeatIntervalMs, 'heartbeatIntervalMs')
  positiveInteger(config.reconnectBaseDelayMs, 'reconnectBaseDelayMs')
  positiveInteger(config.reconnectMaxDelayMs, 'reconnectMaxDelayMs')
  if (config.reconnectMaxDelayMs < config.reconnectBaseDelayMs) {
    throw new TypeError('reconnectMaxDelayMs must be >= reconnectBaseDelayMs')
  }
  config.model = normalizeModel(config.model)
  config.reasoningEffort = normalizeReasoningEffort(config.reasoningEffort)

  return Object.freeze(config)
}

export function joinUrl(baseUrl, path) {
  const root = String(baseUrl).replace(/\/+$/, '')
  const suffix = String(path).startsWith('/') ? String(path) : `/${path}`
  return `${root}${suffix}`
}
