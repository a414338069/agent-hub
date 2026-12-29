(function () {
  // Same-origin relative base: the settings page resolves it against document.baseURI.
  const API_BASE = 'api/dsh-hub-bridge'
  const STYLE_ID = 'dsh-hub-bridge-settings-css'
  const CONNECTION_LABELS = {
    connected: '桥接：已连接',
    connecting: '桥接：连接中',
    disconnected: '桥接：已断开',
  }

  // Scoped stylesheet following DSH's native --dsw-* design tokens (Light/Dark aware).
  const STYLE_CSS = [
    '.ahb-wrap{width:100%;max-width:680px;display:flex;flex-direction:column;gap:16px;color:var(--dsw-alias-label-primary,#1f2328);font-family:var(--dsw-font-family,inherit);font-size:var(--dsh-content-font-size-secondary,13px);line-height:20px}',
    '.ahb-wrap,.ahb-wrap *{box-sizing:border-box}',
    '.ahb-head{display:flex;align-items:flex-start;justify-content:space-between;gap:16px;flex-wrap:wrap}',
    '.ahb-head-main{display:flex;align-items:center;gap:12px;min-width:0}',
    '.ahb-head-icon{flex:none;width:36px;height:36px;border-radius:10px;display:grid;place-items:center;color:var(--dsw-alias-brand-primary,var(--dsw-alias-state-business-primary,#0f766e));background:var(--dsw-alias-bg-layer-2,rgba(15,118,110,.08));border:1px solid var(--dsw-alias-border-l2,rgba(128,128,128,.22))}',
    '.ahb-head-text{display:flex;flex-direction:column;gap:2px;min-width:0}',
    '.ahb-head-title{margin:0;font-size:16px;font-weight:600;line-height:22px;color:var(--dsw-alias-label-primary,#1f2328)}',
    '.ahb-head-sub{margin:0;font-size:12px;line-height:18px;color:var(--dsw-alias-label-tertiary,#656d76)}',
    '.ahb-status{margin:0;flex:none;display:inline-flex;align-items:center;gap:6px;padding:4px 10px;border-radius:999px;font-size:12px;font-weight:500;line-height:16px;border:1px solid var(--dsw-alias-border-l2,rgba(128,128,128,.25));background:var(--dsw-alias-bg-layer-2,rgba(128,128,128,.06));color:var(--dsw-alias-label-secondary,#57606a);max-width:100%;overflow-wrap:anywhere}',
    '.ahb-status::before{content:"";flex:none;width:7px;height:7px;border-radius:50%;background:currentColor}',
    '.ahb-status[data-state="connected"]{color:var(--dsw-alias-state-success-primary,#1a7f37);border-color:color-mix(in srgb,var(--dsw-alias-state-success-primary,#1a7f37) 28%,transparent);background:color-mix(in srgb,var(--dsw-alias-state-success-primary,#1a7f37) 9%,transparent)}',
    '.ahb-status[data-state="connecting"]{color:var(--dsw-alias-state-warn-primary,#9a6700);border-color:color-mix(in srgb,var(--dsw-alias-state-warn-primary,#9a6700) 28%,transparent);background:color-mix(in srgb,var(--dsw-alias-state-warn-primary,#9a6700) 9%,transparent)}',
    '.ahb-status[data-state="disconnected"]{color:var(--dsw-alias-state-error-primary,#cf222e);border-color:color-mix(in srgb,var(--dsw-alias-state-error-primary,#cf222e) 28%,transparent);background:color-mix(in srgb,var(--dsw-alias-state-error-primary,#cf222e) 9%,transparent)}',
    '.ahb-group{display:flex;flex-direction:column;gap:6px}',
    '.ahb-sec-title{margin:0;padding:0 2px;font-size:12px;font-weight:600;line-height:18px;color:var(--dsw-alias-label-secondary,#57606a);letter-spacing:.02em}',
    '.ahb-card{border:1px solid var(--dsw-alias-border-l2,rgba(128,128,128,.25));background:var(--dsw-alias-bg-layer-3,rgba(128,128,128,.04));border-radius:var(--dsw-radius-md,10px);overflow:hidden}',
    '.ahb-fieldset{border:0;margin:0;padding:0;min-width:0}',
    '.ahb-card-legend{float:left;width:100%;padding:10px 14px;border-bottom:1px solid var(--dsw-alias-border-l2,rgba(128,128,128,.25));background:var(--dsw-alias-bg-layer-2,rgba(128,128,128,.04));font-size:12px;font-weight:600;line-height:18px;color:var(--dsw-alias-label-secondary,#57606a);letter-spacing:.02em}',
    '.ahb-card-legend+*{clear:both}',
    '.ahb-row{display:flex;flex-direction:column;gap:6px;padding:12px 14px}',
    '.ahb-row+.ahb-row{border-top:1px solid var(--dsw-alias-border-l2,rgba(128,128,128,.25))}',
    '.ahb-field{display:flex;flex-direction:column;gap:6px;min-width:0}',
    '.ahb-label-text{font-size:13px;font-weight:500;line-height:20px;color:var(--dsw-alias-label-primary,#1f2328)}',
    '.ahb-field-hint{font-size:12px;font-weight:400;line-height:17px;color:var(--dsw-alias-label-tertiary,#656d76)}',
    '.ahb-grid-2{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:12px;padding:12px 14px}',
    '.ahb-grid-2+.ahb-row{border-top:1px solid var(--dsw-alias-border-l2,rgba(128,128,128,.25))}',
    '@media (max-width:520px){.ahb-grid-2{grid-template-columns:minmax(0,1fr)}}',
    '.ahb-inline-bar{display:flex;gap:8px;align-items:center}',
    '.ahb-inline-bar .ahb-input{flex:1 1 auto;min-width:0}',
    '.ahb-input,.ahb-select{width:100%;height:34px;padding:0 10px;border:1px solid var(--dsw-alias-border-l3,rgba(128,128,128,.32));border-radius:var(--dsw-radius-sm,8px);background:var(--dsw-alias-bg-layer-1,#ffffff);color:var(--dsw-alias-label-primary,#1f2328);font-size:13px;font-family:inherit;line-height:20px;outline:none;transition:border-color .15s ease,box-shadow .15s ease}',
    '.ahb-input:hover,.ahb-select:hover{border-color:var(--dsw-alias-label-tertiary,rgba(128,128,128,.55))}',
    '.ahb-input:focus,.ahb-select:focus{border-color:var(--dsw-alias-brand-primary,var(--dsw-alias-state-business-primary,#1f6feb));box-shadow:0 0 0 2px color-mix(in srgb,var(--dsw-alias-brand-primary,var(--dsw-alias-state-business-primary,#1f6feb)) 18%,transparent)}',
    '.ahb-mono{font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;font-size:12.5px}',
    '.ahb-select{padding-right:28px;cursor:pointer;appearance:none;-webkit-appearance:none;background-image:url("data:image/svg+xml,%3Csvg xmlns=%27http://www.w3.org/2000/svg%27 width=%2712%27 height=%2712%27 viewBox=%270 0 24 24%27 fill=%27none%27 stroke=%27%23656d76%27 stroke-width=%272%27 stroke-linecap=%27round%27 stroke-linejoin=%27round%27%3E%3Cpolyline points=%276 9 12 15 18 9%27/%3E%3C/svg%3E");background-repeat:no-repeat;background-position:right 10px center;background-size:12px 12px}',
    '.ahb-btn{flex:none;height:34px;padding:0 14px;border:1px solid var(--dsw-alias-border-l3,rgba(128,128,128,.35));border-radius:var(--dsw-radius-sm,8px);background:var(--dsw-alias-bg-layer-1,transparent);color:var(--dsw-alias-label-primary,#1f2328);font-size:13px;font-weight:500;font-family:inherit;line-height:1;cursor:pointer;white-space:nowrap;transition:background .15s ease,border-color .15s ease,opacity .15s ease}',
    '.ahb-btn:hover:not(:disabled){background:var(--dsw-alias-interactive-bg-hover,rgba(128,128,128,.08))}',
    '.ahb-btn:active:not(:disabled){background:var(--dsw-alias-interactive-bg-active,rgba(128,128,128,.14))}',
    '.ahb-btn:disabled{opacity:.5;cursor:default}',
    '.ahb-btn--primary{background:var(--dsw-alias-brand-primary,var(--dsw-alias-state-business-primary,#1f6feb));color:var(--dsw-alias-label-on-color,#ffffff);border-color:transparent;min-width:88px}',
    '.ahb-btn--primary:hover:not(:disabled){background:var(--dsw-alias-brand-primary,var(--dsw-alias-state-business-primary,#1f6feb));opacity:.9}',
    '.ahb-hint{margin:0;font-size:12px;line-height:18px;color:var(--dsw-alias-label-tertiary,#656d76)}',
    '.ahb-notice{margin:0;padding:8px 14px;border-top:1px solid var(--dsw-alias-border-l2,rgba(128,128,128,.25));background:var(--dsw-alias-bg-layer-2,rgba(128,128,128,.04));font-size:12px;line-height:18px;color:var(--dsw-alias-label-secondary,#57606a)}',
    '.ahb-feedback{margin:2px 0 0;font-size:12px;line-height:18px;color:var(--dsw-alias-label-secondary,#57606a)}',
    '.ahb-feedback[data-ok="true"]{color:var(--dsw-alias-state-success-primary,#1a7f37)}',
    '.ahb-feedback[data-ok="false"]{color:var(--dsw-alias-state-error-primary,#cf222e)}',
    '.ahb-alert{margin:0;padding:9px 12px;border-radius:var(--dsw-radius-sm,8px);border-left:3px solid var(--dsw-alias-state-error-primary,#cf222e);background:color-mix(in srgb,var(--dsw-alias-state-error-primary,#cf222e) 8%,transparent);color:var(--dsw-alias-state-error-primary,#cf222e);font-size:13px;line-height:19px}',
    '.ahb-footer{display:flex;align-items:center;justify-content:space-between;gap:12px;flex-wrap:wrap;padding-top:2px}',
    '.ahb-toast{padding:9px 12px;border-radius:var(--dsw-radius-sm,8px);background:var(--dsw-alias-bg-layer-2,rgba(128,128,128,.06));border-left:3px solid var(--dsw-alias-border-l3,rgba(128,128,128,.4));display:flex;flex-direction:column;gap:2px}',
    '.ahb-toast p{margin:0;font-size:12.5px;line-height:18px;color:var(--dsw-alias-label-primary,#1f2328)}',
    '.ahb-toast[data-kind="success"]{border-left-color:var(--dsw-alias-state-success-primary,#1a7f37)}',
    '.ahb-toast[data-kind="warn"]{border-left-color:var(--dsw-alias-state-warn-primary,#9a6700)}',
    '.ahb-toast[data-kind="error"]{border-left-color:var(--dsw-alias-state-error-primary,#cf222e)}',
    '.ahb-toast[data-kind="error"] p{color:var(--dsw-alias-state-error-primary,#cf222e)}',
    '.ahb-state-card{padding:16px 14px;display:flex;align-items:center;justify-content:space-between;gap:12px;flex-wrap:wrap}',
    '.ahb-state-text{margin:0;font-size:13px;line-height:20px;color:var(--dsw-alias-label-secondary,#57606a)}',
  ].join('')

  function ensureStyles() {
    if (
      typeof document === 'undefined' ||
      !document ||
      typeof document.createElement !== 'function' ||
      !document.head
    ) {
      return null
    }
    if (typeof document.getElementById === 'function') {
      const existing = document.getElementById(STYLE_ID)
      if (existing) return existing
    }
    const style = document.createElement('style')
    style.id = STYLE_ID
    style.textContent = STYLE_CSS
    document.head.appendChild(style)
    return style
  }

  function errorMessage(error) {
    return error && typeof error.message === 'string' ? error.message : String(error)
  }

  async function apiRequest(path, { method = 'GET', body } = {}) {
    const init = {
      method,
      headers: { accept: 'application/json', 'content-type': 'application/json' },
    }
    if (body !== undefined) init.body = JSON.stringify(body)
    const response = await fetch(`${API_BASE}/${path}`, init)
    const text = await response.text()
    let parsed = null
    if (text.trim() !== '') {
      try {
        parsed = JSON.parse(text)
      } catch (error) {
        if (response.ok) throw new Error(`响应解析失败：${errorMessage(error)}`)
      }
    }
    if (!response.ok) {
      throw new Error(parsed?.error?.message ?? `HTTP ${response.status}`)
    }
    return parsed
  }

  // Encoding provider and model together as JSON keeps arbitrary ids (slashes, colons) unambiguous.
  function encodeModelRef(provider, model) {
    return JSON.stringify([provider, model])
  }

  function decodeModelRef(value) {
    if (typeof value !== 'string' || value === '') return null
    try {
      const parsed = JSON.parse(value)
      if (
        Array.isArray(parsed) &&
        parsed.length === 2 &&
        typeof parsed[0] === 'string' &&
        typeof parsed[1] === 'string'
      ) {
        return { provider: parsed[0], model: parsed[1] }
      }
    } catch {
      // Ignore malformed option values; treat them as no selection.
    }
    return null
  }

  function findCatalogModel(catalog, provider, model) {
    for (const group of catalog) {
      const models = Array.isArray(group.models) ? group.models : []
      for (const entry of models) {
        if (group.id === provider && entry.id === model) return entry
      }
    }
    return null
  }

  const FALLBACK_EFFORTS = [
    { id: 'low', name: '低' },
    { id: 'medium', name: '中' },
    { id: 'high', name: '高' },
    { id: 'max', name: '最高' },
  ]

  function effortsOf(model) {
    const efforts = model?.reasoning?.efforts
    return Array.isArray(efforts) && efforts.length > 0 ? efforts : []
  }

  // Catalog metadata wins when present. Otherwise never fall into `low` by
  // default: prefer high, then medium, then the first declared effort.
  function defaultEffort(model) {
    const efforts = effortsOf(model)
    const source = efforts.length > 0 ? efforts : FALLBACK_EFFORTS
    const preferred = model?.reasoning?.defaultEffort
    if (
      typeof preferred === 'string' &&
      preferred !== '' &&
      source.some((entry) => entry.id === preferred)
    ) {
      return preferred
    }
    for (const candidate of ['high', 'medium']) {
      if (source.some((entry) => entry.id === candidate)) return candidate
    }
    return source[0].id
  }

  function initialEffort(model, configuredEffort) {
    const efforts = effortsOf(model)
    const source = efforts.length > 0 ? efforts : FALLBACK_EFFORTS
    if (configuredEffort && source.some((entry) => entry.id === configuredEffort)) {
      return configuredEffort
    }
    return defaultEffort(model)
  }

  function effortOptionsFor(model, isGlobalDefault) {
    if (isGlobalDefault) return [{ id: '', name: '跟随默认' }, ...FALLBACK_EFFORTS]
    const efforts = effortsOf(model)
    if (efforts.length > 0) return efforts
    return [{ id: '', name: '默认' }, ...FALLBACK_EFFORTS]
  }

  function parsePositiveInteger(value) {
    const text = String(value ?? '').trim()
    if (!/^\d+$/.test(text)) return null
    const number = Number(text)
    if (!Number.isSafeInteger(number) || number <= 0) return null
    return number
  }

  function formatDefaultModel(defaultModel) {
    if (!defaultModel) return '跟随 DSH 全局默认（当前：未设置）'
    const effort = defaultModel.reasoningEffort ? ` / ${defaultModel.reasoningEffort}` : ''
    return `跟随 DSH 全局默认（当前：${defaultModel.provider}/${defaultModel.model}${effort}）`
  }

  function connectionStateOf(status) {
    const state = status?.connection?.state
    return state === 'connected' || state === 'connecting' || state === 'disconnected'
      ? state
      : 'unknown'
  }

  function connectionText(status) {
    const connection = status?.connection ?? {}
    const base = CONNECTION_LABELS[connection.state] ?? '桥接：未知'
    return connection.lastError ? `${base}（最近错误：${connection.lastError}）` : base
  }

  function formatTestResult(result) {
    if (!result) return null
    if (result.ok) return `连接正常：HTTP ${result.status} · ${result.ms} ms`
    if (result.status !== null && result.status !== undefined) {
      return `连接失败：HTTP ${result.status} · ${result.ms} ms`
    }
    return `连接失败：${result.error ?? '未知错误'}`
  }

  function formValuesFromState(data) {
    const config = data?.config ?? {}
    const catalog = Array.isArray(data?.catalog) ? data.catalog : []
    const configured = config.model ?? null
    const topEffort = typeof config.reasoningEffort === 'string' ? config.reasoningEffort : ''
    const hasConfigured =
      configured !== null &&
      typeof configured === 'object' &&
      typeof configured.provider === 'string' &&
      typeof configured.model === 'string'
    const values = {
      baseUrl: typeof config.baseUrl === 'string' ? config.baseUrl : '',
      modelValue: '',
      effort: '',
      manualProvider: '',
      manualModel: '',
      manualEffort: '',
      tokenThreshold: String(config.handoffTokenThreshold ?? ''),
      roundThreshold: String(config.handoffRoundThreshold ?? ''),
    }
    if (catalog.length === 0) {
      if (hasConfigured) {
        values.manualProvider = configured.provider
        values.manualModel = configured.model
        values.manualEffort = configured.reasoningEffort ?? ''
      }
      return values
    }
    if (!hasConfigured) {
      values.effort = topEffort
      return values
    }
    values.modelValue = encodeModelRef(configured.provider, configured.model)
    const matched = findCatalogModel(catalog, configured.provider, configured.model)
    values.effort = initialEffort(matched, configured.reasoningEffort)
    return values
  }

  window.__ModuleLoader__.load({
    id: 'dsh-hub-bridge',
    factory(require) {
      const React = require('react')
      const { useState, useEffect, useMemo, useCallback } = React
      const h = React.createElement

      function renderHeader(statusNode) {
        return h('header', { className: 'ahb-head' },
          h('div', { className: 'ahb-head-main' },
            h('span', { className: 'ahb-head-icon', 'aria-hidden': 'true' },
              h('svg', {
                width: 20,
                height: 20,
                viewBox: '0 0 24 24',
                fill: 'none',
                stroke: 'currentColor',
                strokeWidth: 1.8,
                strokeLinecap: 'round',
                strokeLinejoin: 'round',
              },
                h('polygon', { points: '12 2.5 16.2 5 16.2 9.8 12 12.2 7.8 9.8 7.8 5' }),
                h('polygon', { points: '7.8 12.2 12 14.6 12 19.4 7.8 21.8 3.6 19.4 3.6 14.6' }),
                h('polygon', { points: '16.2 12.2 20.4 14.6 20.4 19.4 16.2 21.8 12 19.4 12 14.6' }))),
            h('div', { className: 'ahb-head-text' },
              h('h2', { className: 'ahb-head-title' }, 'Agent Hub 桥接'),
              h('p', { className: 'ahb-head-sub' }, '配置交付席独立模型、本地中台地址与接力轮转阈值'))),
          statusNode ?? null)
      }

      function AgentHubBridgeSection() {
        const [loading, setLoading] = useState(true)
        const [loadError, setLoadError] = useState(null)
        const [server, setServer] = useState(null)
        const [baseUrl, setBaseUrl] = useState('')
        const [modelValue, setModelValue] = useState('')
        const [effort, setEffort] = useState('')
        const [manualProvider, setManualProvider] = useState('')
        const [manualModel, setManualModel] = useState('')
        const [manualEffort, setManualEffort] = useState('')
        const [tokenThreshold, setTokenThreshold] = useState('')
        const [roundThreshold, setRoundThreshold] = useState('')
        const [validationError, setValidationError] = useState(null)
        const [testing, setTesting] = useState(false)
        const [testResult, setTestResult] = useState(null)
        const [saving, setSaving] = useState(false)
        const [saveMessage, setSaveMessage] = useState(null)

        useEffect(() => {
          ensureStyles()
        }, [])

        // State setters are stable, so an empty dependency list keeps the mount fetch to once.
        const loadState = useCallback(async ({ silent = false } = {}) => {
          if (!silent) {
            setLoading(true)
            setLoadError(null)
          }
          try {
            const data = await apiRequest('state')
            const values = formValuesFromState(data)
            setServer(data)
            setBaseUrl(values.baseUrl)
            setModelValue(values.modelValue)
            setEffort(values.effort)
            setManualProvider(values.manualProvider)
            setManualModel(values.manualModel)
            setManualEffort(values.manualEffort)
            setTokenThreshold(values.tokenThreshold)
            setRoundThreshold(values.roundThreshold)
            setValidationError(null)
            setLoadError(null)
          } catch (error) {
            setLoadError(errorMessage(error))
          } finally {
            if (!silent) setLoading(false)
          }
        }, [])

        useEffect(() => {
          loadState()
        }, [loadState])

        const catalog = useMemo(
          () => (Array.isArray(server?.catalog) ? server.catalog : []),
          [server],
        )
        const configuredModel = server?.config?.model ?? null
        const hasStaleModel = useMemo(() => {
          if (catalog.length === 0 || !configuredModel) return false
          if (
            typeof configuredModel.provider !== 'string' ||
            typeof configuredModel.model !== 'string'
          ) {
            return false
          }
          return findCatalogModel(catalog, configuredModel.provider, configuredModel.model) === null
        }, [catalog, configuredModel])
        const selectedModel = useMemo(() => {
          if (catalog.length === 0 || modelValue === '') return null
          const ref = decodeModelRef(modelValue)
          if (!ref) return null
          return findCatalogModel(catalog, ref.provider, ref.model)
        }, [catalog, modelValue])
        const isGlobalDefault = modelValue === ''
        const effortOptions = effortOptionsFor(selectedModel, isGlobalDefault)
        const effectiveEffort = effortOptions.some((entry) => entry.id === effort)
          ? effort
          : isGlobalDefault
            ? ''
            : defaultEffort(selectedModel)

        const handleModelChange = (event) => {
          const value = event.target.value
          setModelValue(value)
          setValidationError(null)
          if (value === '') {
            const top = server?.config?.reasoningEffort
            setEffort(typeof top === 'string' ? top : '')
            return
          }
          const ref = decodeModelRef(value)
          const matched = ref ? findCatalogModel(catalog, ref.provider, ref.model) : null
          setEffort(defaultEffort(matched))
        }

        const handleTest = async () => {
          setTesting(true)
          setTestResult(null)
          try {
            const result = await apiRequest('test', {
              method: 'POST',
              body: { baseUrl: baseUrl.trim() },
            })
            setTestResult(result)
          } catch (error) {
            setTestResult({ ok: false, status: null, ms: 0, error: errorMessage(error) })
          } finally {
            setTesting(false)
          }
        }

        const handleSave = async () => {
          setValidationError(null)
          setSaveMessage(null)
          let model = null
          let topEffort = null
          if (catalog.length === 0) {
            const provider = manualProvider.trim()
            const modelId = manualModel.trim()
            if ((provider === '') !== (modelId === '')) {
              setValidationError('Provider 与 Model 需同时填写')
              return
            }
            if (provider !== '') {
              model = { provider, model: modelId }
              const manualReasoning = manualEffort.trim()
              if (manualReasoning !== '') model.reasoningEffort = manualReasoning
            } else {
              const manualReasoning = manualEffort.trim()
              if (manualReasoning !== '') topEffort = manualReasoning
            }
          } else if (modelValue !== '') {
            const ref = decodeModelRef(modelValue)
            if (ref) {
              model = { provider: ref.provider, model: ref.model }
              const matched = findCatalogModel(catalog, ref.provider, ref.model)
              const efforts = matched ? effortsOf(matched) : []
              if (efforts.length > 0) {
                model.reasoningEffort = efforts.some((entry) => entry.id === effort)
                  ? effort
                  : defaultEffort(matched)
              } else if (effort !== '') {
                model.reasoningEffort = FALLBACK_EFFORTS.some((entry) => entry.id === effort)
                  ? effort
                  : defaultEffort(matched)
              }
            }
          } else if (effort !== '') {
            topEffort = effort
          }
          const token = parsePositiveInteger(tokenThreshold)
          const rounds = parsePositiveInteger(roundThreshold)
          if (token === null || rounds === null) {
            setValidationError('阈值必须是正整数')
            return
          }
          const payload = {
            baseUrl: baseUrl.trim(),
            model,
            reasoningEffort: topEffort,
            handoffTokenThreshold: token,
            handoffRoundThreshold: rounds,
          }
          setSaving(true)
          try {
            const result = await apiRequest('config', { method: 'POST', body: payload })
            const hubSync = result?.hubSync
            const synced = Boolean(hubSync?.attempted && hubSync?.synced)
            const notices = []
            if (result?.persisted === false) {
              notices.push(`未持久化：${result?.notice ?? ''}`)
            }
            if (hubSync?.attempted && !hubSync?.synced) {
              notices.push(
                hubSync.notice ?? '中台阈值同步失败：本地设置已保存，但水位轮转仍以中台的阈值为准。',
              )
            }
            const notice = notices.length > 0 ? notices.join('\n') : null
            setSaveMessage({
              kind: notice ? 'warn' : 'success',
              text: synced ? '已保存并立即生效；水位阈值已同步到中台。' : '已保存并立即生效。',
              notice,
            })
            await loadState({ silent: true })
          } catch (error) {
            setSaveMessage({ kind: 'error', text: `保存失败：${errorMessage(error)}`, notice: null })
          } finally {
            setSaving(false)
          }
        }

        if (loading) {
          return h('section', { className: 'ahb-wrap' },
            renderHeader(null),
            h('div', { className: 'ahb-card ahb-state-card' },
              h('p', { className: 'ahb-state-text' }, '正在读取桥接配置…')))
        }

        if (loadError && !server) {
          return h('section', { className: 'ahb-wrap' },
            renderHeader(null),
            h('div', { className: 'ahb-card ahb-state-card' },
              h('p', { role: 'alert', className: 'ahb-alert', style: { flex: '1 1 200px' } }, `读取失败：${loadError}`),
              h('button', {
                type: 'button',
                className: 'ahb-btn',
                onClick: () => { loadState() },
              }, '重试')))
        }

        const statusBadge = h('p', {
          className: 'ahb-status',
          'data-state': connectionStateOf(server?.status),
        }, connectionText(server?.status))

        const catalogNotice = server?.catalogNotice
        let modelSection
        if (catalog.length === 0) {
          modelSection = h('div', { key: 'model-group', className: 'ahb-group' },
            h('div', { className: 'ahb-card' },
              h('fieldset', { key: 'manual', className: 'ahb-fieldset' },
                h('legend', { className: 'ahb-card-legend' }, '手动填写'),
                h('div', { className: 'ahb-grid-2' },
                  h('label', { className: 'ahb-field' },
                    h('span', { className: 'ahb-label-text' }, 'Provider'),
                    h('input', {
                      type: 'text',
                      className: 'ahb-input ahb-mono',
                      'aria-label': 'Provider',
                      placeholder: '例如 deepseek',
                      value: manualProvider,
                      onChange: (event) => {
                        setManualProvider(event.target.value)
                        setValidationError(null)
                      },
                    })),
                  h('label', { className: 'ahb-field' },
                    h('span', { className: 'ahb-label-text' }, 'Model'),
                    h('input', {
                      type: 'text',
                      className: 'ahb-input ahb-mono',
                      'aria-label': 'Model',
                      placeholder: '例如 deepseek-chat',
                      value: manualModel,
                      onChange: (event) => {
                        setManualModel(event.target.value)
                        setValidationError(null)
                      },
                    }))),
                h('div', { className: 'ahb-row' },
                  h('label', { className: 'ahb-field' },
                    h('span', { className: 'ahb-label-text' }, '思考深度'),
                    h('span', { className: 'ahb-field-hint' }, '可选；留空使用模型默认设置'),
                    h('input', {
                      type: 'text',
                      className: 'ahb-input',
                      'aria-label': '思考深度',
                      placeholder: '例如 high / medium / low',
                      value: manualEffort,
                      onChange: (event) => {
                        setManualEffort(event.target.value)
                        setValidationError(null)
                      },
                    })))),
              catalogNotice !== null && catalogNotice !== undefined
                ? h('p', { key: 'catalog-notice', className: 'ahb-notice' }, catalogNotice)
                : null))
        } else {
          const options = [
            h('option', { key: 'default', value: '' }, formatDefaultModel(server?.defaultModel ?? null)),
          ]
          for (const group of catalog) {
            const models = Array.isArray(group.models) ? group.models : []
            options.push(
              h('optgroup', { key: `group:${group.id}`, label: group.name ?? group.id },
                models.map((entry) =>
                  h('option', {
                    key: `${group.id}:${entry.id}`,
                    value: encodeModelRef(group.id, entry.id),
                  }, entry.name ?? entry.id))),
            )
          }
          if (hasStaleModel) {
            const label = `${configuredModel.provider}/${configuredModel.model}`
            options.push(
              h('option', {
                key: 'stale-model',
                value: encodeModelRef(configuredModel.provider, configuredModel.model),
              }, label),
            )
          }
          modelSection = h('div', { key: 'model-group', className: 'ahb-group' },
            h('h3', { className: 'ahb-sec-title' }, '交付席模型'),
            h('div', { className: 'ahb-card' },
              h('div', { className: 'ahb-row' },
                h('label', { className: 'ahb-field' },
                  h('span', { className: 'ahb-label-text' }, '交付席执行模型'),
                  h('span', { className: 'ahb-field-hint' }, '仅作用于后续认领或恢复的交付会话，不影响运行中的会话'),
                  h('select', {
                    className: 'ahb-select',
                    'aria-label': '交付席执行模型',
                    value: modelValue,
                    onChange: handleModelChange,
                  }, options))),
              h('div', { className: 'ahb-row' },
                h('label', { className: 'ahb-field' },
                  h('span', { className: 'ahb-label-text' }, '思考深度'),
                  h('select', {
                    className: 'ahb-select',
                    'aria-label': '思考深度',
                    value: effectiveEffort,
                    onChange: (event) => {
                      setEffort(event.target.value)
                      setValidationError(null)
                    },
                  }, effortOptions.map((entry) =>
                    h('option', {
                      key: entry.id === '' ? '__default__' : entry.id,
                      value: entry.id,
                    }, entry.name ?? entry.id))))),
              catalogNotice !== null && catalogNotice !== undefined
                ? h('p', { key: 'catalog-notice', className: 'ahb-notice' }, catalogNotice)
                : null))
        }

        const connectionSection = h('div', { key: 'conn-group', className: 'ahb-group' },
          h('h3', { className: 'ahb-sec-title' }, '中台连接'),
          h('div', { className: 'ahb-card' },
            h('div', { className: 'ahb-row' },
              h('label', { className: 'ahb-field' },
                h('span', { className: 'ahb-label-text' }, 'Agent Hub 服务地址'),
                h('span', { className: 'ahb-field-hint' }, '修改保存后立即中止旧连接并按新地址重连 SSE 事件流'),
                h('div', { className: 'ahb-inline-bar' },
                  h('input', {
                    type: 'text',
                    className: 'ahb-input ahb-mono',
                    'aria-label': 'Agent Hub 服务地址',
                    placeholder: 'http://127.0.0.1:7788',
                    value: baseUrl,
                    onChange: (event) => setBaseUrl(event.target.value),
                  }),
                  h('button', {
                    type: 'button',
                    className: 'ahb-btn',
                    onClick: handleTest,
                    disabled: testing,
                  }, testing ? '测试中…' : '测试连接'))),
              testResult
                ? h('p', {
                  key: 'test-result',
                  className: 'ahb-feedback',
                  'data-ok': testResult.ok ? 'true' : 'false',
                }, formatTestResult(testResult))
                : null)))

        const thresholdsSection = h('div', { key: 'thresholds-group', className: 'ahb-group' },
          h('fieldset', { key: 'thresholds', className: 'ahb-fieldset ahb-card' },
            h('legend', { className: 'ahb-card-legend' }, '接力轮转阈值'),
            h('div', { className: 'ahb-grid-2' },
              h('label', { className: 'ahb-field' },
                h('span', { className: 'ahb-label-text' }, 'Token 阈值'),
                h('input', {
                  type: 'number',
                  min: '1',
                  step: '1',
                  className: 'ahb-input ahb-mono',
                  'aria-label': 'Token 阈值',
                  value: tokenThreshold,
                  onChange: (event) => {
                    setTokenThreshold(event.target.value)
                    setValidationError(null)
                  },
                }),
                h('span', { className: 'ahb-field-hint' }, '单会话达到后提示交接；保存时同步中台 /api/config，轮转以中台 should_rotate 为准')),
              h('label', { className: 'ahb-field' },
                h('span', { className: 'ahb-label-text' }, '轮数阈值'),
                h('input', {
                  type: 'number',
                  min: '1',
                  step: '1',
                  className: 'ahb-input ahb-mono',
                  'aria-label': '轮数阈值',
                  value: roundThreshold,
                  onChange: (event) => {
                    setRoundThreshold(event.target.value)
                    setValidationError(null)
                  },
                }),
                h('span', { className: 'ahb-field-hint' }, '单会话连续推进轮次上限；保存时同步中台 /api/config')))))

        const children = [
          renderHeader(statusBadge),
          modelSection,
          connectionSection,
          thresholdsSection,
        ]
        if (validationError) {
          children.push(
            h('p', { key: 'validation', role: 'alert', className: 'ahb-alert' }, validationError),
          )
        }
        children.push(
          h('div', { key: 'save-row', className: 'ahb-footer' },
            h('p', { key: 'save-hint', className: 'ahb-hint' }, '保存后立即生效，无需重启 DSH。'),
            h('button', {
              type: 'button',
              className: 'ahb-btn ahb-btn--primary',
              onClick: handleSave,
              disabled: saving,
            }, saving ? '保存中…' : '保存')),
        )
        if (saveMessage) {
          children.push(
            h('div', {
              key: 'save-message',
              className: 'ahb-toast',
              'data-kind': saveMessage.kind ?? 'success',
            },
              h('p', null, saveMessage.text),
              saveMessage.notice
                ? h('p', { className: 'ahb-hint' }, saveMessage.notice)
                : null),
          )
        }
        return h('section', { className: 'ahb-wrap' }, children)
      }

      return {
        name: 'dsh-hub-bridge',
        inject: ['slots'],
        apply(ctx) {
          if (typeof ctx?.slots?.inject !== 'function') return
          const styleEl = ensureStyles()
          if (styleEl && typeof ctx?.effect === 'function') {
            ctx.effect(() => () => {
              if (typeof styleEl.remove === 'function') styleEl.remove()
            })
          }
          return ctx.slots.inject('settings.section', () =>
            ctx.slots.register({
              name: 'settings.section',
              id: 'agent-hub',
              order: 15,
              label: () => 'Agent Hub 桥接',
            }, AgentHubBridgeSection),
          )
        },
      }
    },
  })
})()
