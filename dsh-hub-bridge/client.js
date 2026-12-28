(function () {
  // Same-origin relative base: the settings page resolves it against document.baseURI.
  const API_BASE = 'api/dsh-hub-bridge'
  const CONNECTION_LABELS = {
    connected: '桥接：已连接',
    connecting: '桥接：连接中',
    disconnected: '桥接：已断开',
  }

  const sectionStyle = { display: 'flex', flexDirection: 'column', gap: '4px' }
  const fieldStyle = { display: 'flex', flexDirection: 'column', gap: '6px', marginBottom: '12px' }
  const fieldsetStyle = {
    display: 'flex',
    flexDirection: 'column',
    gap: '4px',
    border: '1px solid #d0d7de',
    borderRadius: '6px',
    padding: '10px 12px',
    margin: '0 0 12px',
  }
  const inputStyle = { padding: '6px 8px', fontSize: '14px' }
  const rowStyle = { display: 'flex', gap: '8px', alignItems: 'center', flexWrap: 'wrap' }
  const hintStyle = { color: '#57606a', fontSize: '12px', margin: '4px 0' }
  const errorStyle = { color: '#cf222e', fontSize: '13px', margin: '4px 0' }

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

  function effortsOf(model) {
    const efforts = model?.reasoning?.efforts
    return Array.isArray(efforts) ? efforts : []
  }

  function defaultEffort(model) {
    const efforts = effortsOf(model)
    if (efforts.length === 0) return ''
    const preferred = model?.reasoning?.defaultEffort
    if (preferred && efforts.some((entry) => entry.id === preferred)) return preferred
    return efforts[0].id
  }

  function initialEffort(model, configuredEffort) {
    const efforts = effortsOf(model)
    if (efforts.length === 0) return ''
    if (configuredEffort && efforts.some((entry) => entry.id === configuredEffort)) {
      return configuredEffort
    }
    return defaultEffort(model)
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
    if (!hasConfigured) return values
    values.modelValue = encodeModelRef(configured.provider, configured.model)
    const matched = findCatalogModel(catalog, configured.provider, configured.model)
    if (matched) values.effort = initialEffort(matched, configured.reasoningEffort)
    return values
  }

  window.__ModuleLoader__.load({
    id: 'dsh-hub-bridge',
    factory(require) {
      const React = require('react')
      const { useState, useEffect, useMemo, useCallback } = React
      const h = React.createElement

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
        const selectedEfforts = selectedModel ? effortsOf(selectedModel) : []
        const effectiveEffort =
          selectedEfforts.length > 0 &&
          !selectedEfforts.some((entry) => entry.id === effort)
            ? defaultEffort(selectedModel)
            : effort

        const handleModelChange = (event) => {
          const value = event.target.value
          setModelValue(value)
          setValidationError(null)
          if (value === '') {
            setEffort('')
            return
          }
          const ref = decodeModelRef(value)
          const matched = ref ? findCatalogModel(catalog, ref.provider, ref.model) : null
          setEffort(matched ? defaultEffort(matched) : '')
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
              }
            }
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
            handoffTokenThreshold: token,
            handoffRoundThreshold: rounds,
          }
          setSaving(true)
          try {
            const result = await apiRequest('config', { method: 'POST', body: payload })
            const notice = result?.persisted === false ? `未持久化：${result?.notice ?? ''}` : null
            setSaveMessage({ text: '已保存并立即生效。', notice })
            await loadState({ silent: true })
          } catch (error) {
            setSaveMessage({ text: `保存失败：${errorMessage(error)}`, notice: null })
          } finally {
            setSaving(false)
          }
        }

        if (loading) {
          return h('section', { style: sectionStyle },
            h('p', null, '正在读取桥接配置…'))
        }

        if (loadError && !server) {
          return h('section', { style: sectionStyle },
            h('p', { role: 'alert', style: errorStyle }, `读取失败：${loadError}`),
            h('button', { type: 'button', onClick: () => { loadState() } }, '重试'))
        }

        const children = []

        if (catalog.length === 0) {
          children.push(
            h('fieldset', { key: 'manual', style: fieldsetStyle },
              h('legend', null, '手动填写'),
              h('label', { style: fieldStyle }, 'Provider',
                h('input', {
                  type: 'text',
                  'aria-label': 'Provider',
                  value: manualProvider,
                  onChange: (event) => {
                    setManualProvider(event.target.value)
                    setValidationError(null)
                  },
                  style: inputStyle,
                })),
              h('label', { style: fieldStyle }, 'Model',
                h('input', {
                  type: 'text',
                  'aria-label': 'Model',
                  value: manualModel,
                  onChange: (event) => {
                    setManualModel(event.target.value)
                    setValidationError(null)
                  },
                  style: inputStyle,
                })),
              h('label', { style: fieldStyle }, '思考强度',
                h('input', {
                  type: 'text',
                  'aria-label': '思考强度',
                  value: manualEffort,
                  onChange: (event) => {
                    setManualEffort(event.target.value)
                    setValidationError(null)
                  },
                  style: inputStyle,
                }))),
          )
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
          children.push(
            h('label', { key: 'model', style: fieldStyle }, '交付席执行模型',
              h('select', {
                'aria-label': '交付席执行模型',
                value: modelValue,
                onChange: handleModelChange,
                style: inputStyle,
              }, options)),
          )
          if (selectedEfforts.length > 0) {
            children.push(
              h('label', { key: 'effort', style: fieldStyle }, '思考强度',
                h('select', {
                  'aria-label': '思考强度',
                  value: effectiveEffort,
                  onChange: (event) => {
                    setEffort(event.target.value)
                    setValidationError(null)
                  },
                  style: inputStyle,
                }, selectedEfforts.map((entry) =>
                  h('option', { key: entry.id, value: entry.id }, entry.name ?? entry.id)))),
            )
          }
        }

        const catalogNotice = server?.catalogNotice
        if (catalogNotice !== null && catalogNotice !== undefined) {
          children.push(h('p', { key: 'catalog-notice', style: hintStyle }, catalogNotice))
        }

        children.push(
          h('label', { key: 'base-url', style: fieldStyle }, 'Agent Hub 服务地址',
            h('input', {
              type: 'text',
              'aria-label': 'Agent Hub 服务地址',
              value: baseUrl,
              onChange: (event) => setBaseUrl(event.target.value),
              style: inputStyle,
            })),
          h('div', { key: 'test-row', style: rowStyle },
            h('button', { type: 'button', onClick: handleTest, disabled: testing }, '测试连接')),
        )
        if (testResult) {
          children.push(
            h('p', { key: 'test-result', style: hintStyle }, formatTestResult(testResult)),
          )
        }
        children.push(
          h('p', { key: 'connection', style: hintStyle }, connectionText(server?.status)),
          h('fieldset', { key: 'thresholds', style: fieldsetStyle },
            h('legend', null, '接力轮转阈值'),
            h('label', { style: fieldStyle }, 'Token 阈值',
              h('input', {
                type: 'number',
                min: '1',
                step: '1',
                'aria-label': 'Token 阈值',
                value: tokenThreshold,
                onChange: (event) => {
                  setTokenThreshold(event.target.value)
                  setValidationError(null)
                },
                style: inputStyle,
              })),
            h('label', { style: fieldStyle }, '轮数阈值',
              h('input', {
                type: 'number',
                min: '1',
                step: '1',
                'aria-label': '轮数阈值',
                value: roundThreshold,
                onChange: (event) => {
                  setRoundThreshold(event.target.value)
                  setValidationError(null)
                },
                style: inputStyle,
              }))),
        )
        if (validationError) {
          children.push(
            h('p', { key: 'validation', role: 'alert', style: errorStyle }, validationError),
          )
        }
        children.push(
          h('div', { key: 'save-row', style: rowStyle },
            h('button', { type: 'button', onClick: handleSave, disabled: saving }, '保存')),
          h('p', { key: 'save-hint', style: hintStyle }, '保存后立即生效，无需重启 DSH。'),
        )
        if (saveMessage) {
          children.push(
            h('div', { key: 'save-message' },
              h('p', { style: saveMessage.notice ? hintStyle : fieldStyle }, saveMessage.text),
              saveMessage.notice
                ? h('p', { style: hintStyle }, saveMessage.notice)
                : null),
          )
        }
        return h('section', { style: sectionStyle }, children)
      }

      return {
        name: 'dsh-hub-bridge',
        inject: ['slots'],
        apply(ctx) {
          if (typeof ctx?.slots?.inject !== 'function') return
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
