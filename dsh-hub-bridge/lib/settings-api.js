import { joinUrl, normalizeConfig } from './config.js'
import { HubHttpError } from './http.js'

const BRIDGE_ENTRY_ID = 'dsh-hub-bridge'
const CONFIG_FIELDS = new Set([
  'baseUrl',
  'model',
  'reasoningEffort',
  'handoffTokenThreshold',
  'handoffRoundThreshold',
])
const CATALOG_UNAVAILABLE_NOTICE =
  '当前 DSH 未提供模型目录接口，无法列出可选模型；可在下方手动填写 Provider 与 Model。'
const CATALOG_EMPTY_NOTICE = '模型目录为空；可在下方手动填写 Provider 与 Model。'

export const SETTINGS_API = Object.freeze({
  state: '/api/dsh-hub-bridge/state',
  config: '/api/dsh-hub-bridge/config',
  test: '/api/dsh-hub-bridge/test',
  sessions: '/api/dsh-hub-bridge/sessions',
  cleanup: '/api/dsh-hub-bridge/sessions/cleanup',
})

function messageOf(error) {
  return error?.message ?? String(error)
}

function optionalService(ctx, name) {
  try {
    const direct = ctx[name]
    if (direct !== undefined) return direct
  } catch {
    // A Cordis context may throw when reading an undeclared service.
  }
  try {
    return typeof ctx.get === 'function' ? ctx.get(name) : undefined
  } catch {
    return undefined
  }
}

function jsonResponse(status, payload) {
  return new Response(JSON.stringify(payload), {
    status,
    headers: {
      'content-type': 'application/json; charset=utf-8',
      'cache-control': 'no-store',
    },
  })
}

function errorResponse(status, message) {
  return jsonResponse(status, { error: { message } })
}

function guard(logger, handler) {
  return async (request) => {
    try {
      return await handler(request)
    } catch (error) {
      logger?.warn?.(`agent-hub: settings API request failed: ${messageOf(error)}`)
      return errorResponse(500, messageOf(error))
    }
  }
}

function stringId(value) {
  return value === undefined || value === null ? '' : String(value)
}

function stringName(value, fallback) {
  return typeof value === 'string' && value.trim() !== '' ? value : fallback
}

function normalizeEfforts(reasoning) {
  const raw = Array.isArray(reasoning?.efforts) ? reasoning.efforts : []
  const efforts = raw
    .filter((effort) => effort && typeof effort === 'object')
    .map((effort) => {
      const id = stringId(effort.id)
      return { id, name: stringName(effort.name, id) }
    })
  if (efforts.length === 0) return null
  return {
    efforts,
    defaultEffort: typeof reasoning.defaultEffort === 'string' ? reasoning.defaultEffort : null,
  }
}

function normalizeCatalog(raw) {
  const groups = Array.isArray(raw) ? raw : Array.isArray(raw?.groups) ? raw.groups : []
  const failures = !Array.isArray(raw) && Array.isArray(raw?.failures) ? raw.failures : []
  const catalog = []
  for (const group of groups) {
    if (!group || typeof group !== 'object') continue
    const id = stringId(group.id)
    const models = (Array.isArray(group.models) ? group.models : [])
      .filter((model) => model && typeof model === 'object')
      .map((model) => {
        const modelId = stringId(model.id)
        return {
          id: modelId,
          name: stringName(model.name, modelId),
          reasoning: normalizeEfforts(model.reasoning),
        }
      })
    catalog.push({ id, name: stringName(group.name, id), models })
  }
  if (catalog.length > 0) return { catalog, catalogNotice: null }
  const details = failures
    .map((failure) => {
      if (typeof failure === 'string') return failure.trim()
      if (!failure || typeof failure !== 'object') return ''
      const name = stringName(failure.name, stringId(failure.id))
      const message = typeof failure.message === 'string' ? failure.message.trim() : ''
      if (name !== '' && message !== '') return `${name}：${message}`
      return message || name
    })
    .filter((text) => text !== '')
  return {
    catalog: [],
    catalogNotice:
      details.length > 0 ? `${CATALOG_EMPTY_NOTICE}${details.join('；')}` : CATALOG_EMPTY_NOTICE,
  }
}

async function readCatalog(ctx) {
  // DSH 0.4.0-rc.1 ships modelController.catalog(); the work package also
  // prescribes sessionController.modelCatalog(), so try it first.
  const sessionController = optionalService(ctx, 'sessionController')
  if (sessionController && typeof sessionController.modelCatalog === 'function') {
    try {
      return normalizeCatalog(await sessionController.modelCatalog())
    } catch (error) {
      return { catalog: [], catalogNotice: `读取模型目录失败：${messageOf(error)}` }
    }
  }
  const modelController = optionalService(ctx, 'modelController')
  if (modelController && typeof modelController.catalog === 'function') {
    try {
      return normalizeCatalog(await modelController.catalog())
    } catch (error) {
      return { catalog: [], catalogNotice: `读取模型目录失败：${messageOf(error)}` }
    }
  }
  return { catalog: [], catalogNotice: CATALOG_UNAVAILABLE_NOTICE }
}

function readDefaultModel(ctx) {
  const service = optionalService(ctx, 'agentDefaultModel')
  if (!service || typeof service.currentSelection !== 'function') return null
  try {
    const selection = service.currentSelection()
    if (
      selection &&
      typeof selection.provider === 'string' &&
      selection.provider !== '' &&
      typeof selection.model === 'string' &&
      selection.model !== ''
    ) {
      return {
        provider: selection.provider,
        model: selection.model,
        ...(typeof selection.reasoningEffort === 'string' && selection.reasoningEffort !== ''
          ? { reasoningEffort: selection.reasoningEffort }
          : {}),
      }
    }
  } catch {
    // A broken default-model service must never break the settings page.
  }
  return null
}

async function findConfigRow(editor) {
  if (!editor || typeof editor.configuration !== 'function') return null
  const rows = await editor.configuration()
  if (!Array.isArray(rows)) return null
  return rows.find((row) => row?.entry?.options?.id === BRIDGE_ENTRY_ID) ?? null
}

async function handleState({ ctx, bridge }) {
  const [catalogResult, row] = await Promise.all([
    readCatalog(ctx),
    findConfigRow(optionalService(ctx, 'configEditor')).catch(() => null),
  ])
  return jsonResponse(200, {
    config: bridge.config,
    status: bridge.getStatus(),
    defaultModel: readDefaultModel(ctx),
    catalog: catalogResult.catalog,
    catalogNotice: catalogResult.catalogNotice,
    persistable: Boolean(row),
  })
}

async function syncThresholdsToHub({ bridge, patch, request, timeoutMs }) {
  const timeoutSignal =
    typeof AbortSignal?.timeout === 'function' ? AbortSignal.timeout(timeoutMs) : undefined
  let signal = timeoutSignal
  if (request?.signal && timeoutSignal && typeof AbortSignal.any === 'function') {
    signal = AbortSignal.any([request.signal, timeoutSignal])
  } else if (!signal) {
    signal = request?.signal
  }
  try {
    const remote = await bridge.client.request('PATCH', '/api/config', {
      body: patch,
      signal,
    })
    const serverConfig =
      remote && typeof remote === 'object' && remote.config && typeof remote.config === 'object'
        ? remote.config
        : remote
    const applied = {}
    const token = Number(
      serverConfig?.handoff_token_threshold ?? serverConfig?.handoffTokenThreshold,
    )
    const rounds = Number(
      serverConfig?.handoff_round_threshold ?? serverConfig?.handoffRoundThreshold,
    )
    if (Number.isSafeInteger(token) && token > 0) applied.handoffTokenThreshold = token
    if (Number.isSafeInteger(rounds) && rounds > 0) applied.handoffRoundThreshold = rounds
    if (Object.keys(applied).length > 0) {
      try {
        bridge.updateConfig(applied)
      } catch (error) {
        // A config edit that remounted the bridge can freeze local updates;
        // the hub accepted the authoritative thresholds regardless.
        bridge.logger?.debug?.(
          `agent-hub: hub thresholds applied but local mirror update skipped: ${messageOf(error)}`,
        )
      }
    }
    return {
      attempted: true,
      synced: true,
      status: 200,
      notice: null,
      applied,
    }
  } catch (error) {
    const status = error instanceof HubHttpError ? error.status : null
    if (status === 404 || status === 405 || status === 501) {
      return {
        attempted: true,
        synced: false,
        status,
        notice: `中台不支持 /api/config 阈值同步（HTTP ${status}）：本地设置已保存，但水位轮转仍以中台的 should_rotate 为准；请升级中台或在中台侧修改阈值。`,
        applied: {},
      }
    }
    if (status !== null) {
      return {
        attempted: true,
        synced: false,
        status,
        notice: `中台拒绝同步阈值（HTTP ${status}：${messageOf(error)}）：本地设置已保存，但水位轮转仍以中台的阈值为准。`,
        applied: {},
      }
    }
    if (error?.name === 'TimeoutError' || error?.name === 'AbortError') {
      return {
        attempted: true,
        synced: false,
        status: null,
        notice: `中台阈值同步超时（${timeoutMs}ms）：本地设置已保存，但水位轮转仍以中台的阈值为准；中台恢复后请重新保存。`,
        applied: {},
      }
    }
    return {
      attempted: true,
      synced: false,
      status: null,
      notice: `中台离线或无法连接，阈值未同步（${messageOf(error)}）：本地设置已保存，但水位轮转仍以中台的阈值为准；中台恢复后请重新保存。`,
      applied: {},
    }
  }
}

async function handleConfig({ ctx, bridge, request, timeoutMs = 5000 }) {
  let body
  try {
    body = await request.json()
  } catch {
    return errorResponse(400, '请求体不是合法 JSON')
  }
  if (body === null || typeof body !== 'object' || Array.isArray(body)) {
    return errorResponse(400, '请求体必须是 JSON 对象')
  }
  const keys = Object.keys(body)
  if (keys.length === 0) return errorResponse(400, '请求体不能为空对象')
  const unknown = keys.filter((key) => !CONFIG_FIELDS.has(key))
  if (unknown.length > 0) {
    return errorResponse(400, `不支持的字段：${unknown.join('、')}`)
  }
  const patch = {}
  for (const key of keys) patch[key] = body[key]
  try {
    bridge.updateConfig(patch)
  } catch (error) {
    return errorResponse(400, messageOf(error))
  }
  const thresholdPatch = {}
  if (Object.prototype.hasOwnProperty.call(patch, 'handoffTokenThreshold')) {
    thresholdPatch.handoff_token_threshold = patch.handoffTokenThreshold
  }
  if (Object.prototype.hasOwnProperty.call(patch, 'handoffRoundThreshold')) {
    thresholdPatch.handoff_round_threshold = patch.handoffRoundThreshold
  }
  let hubSync = {
    attempted: false,
    synced: false,
    status: null,
    notice: null,
    applied: {},
  }
  if (Object.keys(thresholdPatch).length > 0) {
    hubSync = await syncThresholdsToHub({ bridge, patch: thresholdPatch, request, timeoutMs })
  }
  const persistPatch = { ...patch }
  if (hubSync.synced) {
    if (hubSync.applied.handoffTokenThreshold !== undefined) {
      persistPatch.handoffTokenThreshold = hubSync.applied.handoffTokenThreshold
    }
    if (hubSync.applied.handoffRoundThreshold !== undefined) {
      persistPatch.handoffRoundThreshold = hubSync.applied.handoffRoundThreshold
    }
  }
  // Capture the applied state before persistence: editing the config entry
  // reconciles the Loader and may remount (stop) this bridge instance.
  const config = bridge.config
  const status = bridge.getStatus()
  const editor = optionalService(ctx, 'configEditor')
  let persisted = false
  let notice
  if (!editor || typeof editor.configuration !== 'function' || typeof editor.edit !== 'function') {
    notice =
      '当前 DSH 运行环境没有 configEditor：修改已在内存中立即生效，但未写入配置文件，重启 DSH 后失效。'
  } else {
    let row = null
    try {
      row = await findConfigRow(editor)
    } catch {
      row = null
    }
    if (!row) {
      notice = '未找到 dsh-hub-bridge 的配置条目：修改已立即生效，但未持久化。'
    } else {
      try {
        await editor.edit(row.entry, (current) => ({ ...(current ?? {}), ...persistPatch }))
        persisted = true
        notice = '已写入 DSH 配置并立即生效。'
      } catch (error) {
        notice = `修改已立即生效，但写入 DSH 配置失败：${messageOf(error)}`
      }
    }
  }
  return jsonResponse(200, { ok: true, config, status, persisted, notice, hubSync })
}

async function handleTest({ bridge, request, fetchImpl, now, timeoutMs }) {
  let body = {}
  const raw = await request.text()
  if (raw.trim() !== '') {
    try {
      body = JSON.parse(raw)
    } catch {
      return errorResponse(400, '请求体不是合法 JSON')
    }
  }
  if (body === null || typeof body !== 'object' || Array.isArray(body)) {
    return errorResponse(400, '请求体必须是 JSON 对象')
  }
  const targetInput = body.baseUrl === undefined ? bridge.config.baseUrl : body.baseUrl
  let target
  try {
    target = normalizeConfig({ baseUrl: targetInput }).baseUrl
  } catch (error) {
    return errorResponse(400, messageOf(error))
  }
  const startedAt = now()
  let response = null
  let failure = null
  let timer
  try {
    const probe = Promise.resolve(
      fetchImpl(joinUrl(target, '/api/status'), {
        method: 'GET',
        headers: { accept: 'application/json' },
        cache: 'no-store',
        signal: AbortSignal.timeout(timeoutMs),
      }),
    )
    // A custom fetchImpl may ignore the AbortSignal; race against a timer so
    // this handler always settles within timeoutMs.
    probe.catch(() => {})
    const deadline = new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error(`请求超时（${timeoutMs}ms）`)), timeoutMs)
      timer.unref?.()
    })
    response = await Promise.race([probe, deadline])
  } catch (error) {
    failure = messageOf(error)
  } finally {
    clearTimeout(timer)
  }
  const ms = Math.max(0, Math.round(now() - startedAt))
  if (failure !== null) {
    return jsonResponse(200, { ok: false, status: null, ms, error: failure, baseUrl: target })
  }
  const status = Number.isInteger(response?.status) ? response.status : null
  const ok = Boolean(response?.ok)
  return jsonResponse(200, {
    ok,
    status,
    ms,
    error: ok ? null : `HTTP ${status ?? 'unknown'}`,
    baseUrl: target,
  })
}

async function fetchHubSnapshotForSessions({ bridge, request, timeoutMs }) {
  const timeoutSignal =
    typeof AbortSignal?.timeout === 'function' ? AbortSignal.timeout(timeoutMs) : undefined
  let signal = timeoutSignal
  if (request?.signal && timeoutSignal && typeof AbortSignal.any === 'function') {
    signal = AbortSignal.any([request.signal, timeoutSignal])
  } else if (!signal) {
    signal = request?.signal
  }
  try {
    const [initiatives, packages, hubSessions] = await Promise.all([
      bridge.client.get('/api/initiatives', { signal }),
      bridge.client.get('/api/work-packages', { signal }),
      bridge.client.get('/api/sessions', { signal }),
    ])
    return {
      hubOnline: true,
      initiatives: Array.isArray(initiatives) ? initiatives : [],
      packages: Array.isArray(packages) ? packages : [],
      hubSessions: Array.isArray(hubSessions) ? hubSessions : [],
    }
  } catch {
    return {
      hubOnline: false,
      initiatives: [],
      packages: [],
      hubSessions: [],
    }
  }
}

async function handleListSessions({ bridge, request, timeoutMs = 5000 }) {
  const snapshot = await fetchHubSnapshotForSessions({ bridge, request, timeoutMs })
  const listing = await bridge.sessions.listManagedSessions({
    initiatives: snapshot.initiatives,
    packages: snapshot.packages,
    hubSessions: snapshot.hubSessions,
  })
  return jsonResponse(200, { ...listing, hubOnline: snapshot.hubOnline })
}

async function handleCleanupSessions({ bridge, request, timeoutMs = 5000 }) {
  let body
  try {
    body = await request.json()
  } catch {
    return errorResponse(400, '请求体不是合法 JSON')
  }
  if (body === null || typeof body !== 'object' || Array.isArray(body)) {
    return errorResponse(400, '请求体必须是 JSON 对象')
  }
  const action = body.action
  if (action !== 'archive' && action !== 'delete') {
    return errorResponse(400, 'action 必须是 archive 或 delete')
  }
  const sessionIds = Array.isArray(body.sessionIds)
    ? body.sessionIds.filter((id) => typeof id === 'string' && id.trim() !== '').map((id) => id.trim())
    : []
  if (sessionIds.length === 0) {
    return errorResponse(400, 'sessionIds 必须是非空数组')
  }
  const allowActive = body.allowActive === true
  const protectedSessionIds = new Set()
  if (!allowActive) {
    const snapshot = await fetchHubSnapshotForSessions({ bridge, request, timeoutMs })
    if (snapshot.hubOnline) {
      const listing = await bridge.sessions.listManagedSessions({
        initiatives: snapshot.initiatives,
        packages: snapshot.packages,
        hubSessions: snapshot.hubSessions,
      })
      for (const group of listing.groups) {
        if (!group.isTerminal) {
          for (const session of group.sessions) protectedSessionIds.add(session.sessionId)
        }
      }
    }
  }
  const summary = await bridge.sessions.cleanupSessions({
    action,
    sessionIds,
    protectedSessionIds,
  })
  return jsonResponse(200, summary)
}

/**
 * Register the optional settings page API on the Host fetch bridge. Missing
 * `ctx.inject` / `connection` must never affect the core Agent Hub bridge, so
 * registration is best effort and returns a no-op disposer in that case.
 */
export function registerSettingsApi({ ctx, bridge, runtime = {} }) {
  const noop = () => undefined
  if (!ctx || typeof ctx.inject !== 'function') return noop
  const logger = runtime.logger ?? bridge.logger
  const fetchImpl = runtime.fetchImpl ?? bridge.client.fetchImpl
  const now = runtime.now ?? (() => performance.now())
  const timeoutMs = runtime.timeoutMs ?? 5000

  const routes = [
    {
      path: SETTINGS_API.state,
      methods: ['GET'],
      requestBody: 'buffered',
      fetch: guard(logger, () => handleState({ ctx, bridge })),
    },
    {
      path: SETTINGS_API.config,
      methods: ['POST'],
      requestBody: 'buffered',
      fetch: guard(logger, (request) =>
        handleConfig({ ctx, bridge, request, timeoutMs }),
      ),
    },
    {
      path: SETTINGS_API.test,
      methods: ['POST'],
      requestBody: 'buffered',
      fetch: guard(logger, (request) =>
        handleTest({ bridge, request, fetchImpl, now, timeoutMs }),
      ),
    },
    {
      path: SETTINGS_API.sessions,
      methods: ['GET'],
      requestBody: 'buffered',
      fetch: guard(logger, (request) =>
        handleListSessions({ bridge, request, timeoutMs }),
      ),
    },
    {
      path: SETTINGS_API.cleanup,
      methods: ['POST'],
      requestBody: 'buffered',
      fetch: guard(logger, (request) =>
        handleCleanupSessions({ bridge, request, timeoutMs }),
      ),
    },
  ]

  let fiber
  try {
    fiber = ctx.inject(['connection'], (child) => {
      const disposers = routes.map((route) => child.connection.fetch.register(route))
      return () => Promise.all(disposers.map((dispose) => dispose?.()))
    })
  } catch (error) {
    logger?.debug?.(`agent-hub: settings API registration skipped: ${messageOf(error)}`)
    return noop
  }

  let disposed = false
  return () => {
    if (disposed) return undefined
    disposed = true
    if (!fiber || typeof fiber.dispose !== 'function') return undefined
    try {
      return fiber.dispose()
    } catch (error) {
      logger?.warn?.(`agent-hub: settings API disposal failed: ${messageOf(error)}`)
      return undefined
    }
  }
}
