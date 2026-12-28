const EVENT_BOUNDARY = /\r\n\r\n|\n\n|\r\r/
const LINE_BOUNDARY = /\r\n|\n|\r/

/**
 * Build the SSE endpoint URL without dropping query parameters that the
 * configured base URL may already carry (for example a reverse-proxy token).
 * `client` lets the Hub split subscriber counters by caller kind.
 */
export function buildEventsUrl(baseUrl, client = 'dsh_bridge') {
  const url = new URL(String(baseUrl))
  const prefix = url.pathname.replace(/\/+$/, '')
  url.pathname = `${prefix}/api/events`
  url.hash = ''
  if (typeof client === 'string' && client !== '') {
    url.searchParams.set('client', client)
  }
  return url.toString()
}

/**
 * Incremental text/event-stream parser. It never waits for a whole response:
 * callers may feed arbitrary decoded chunks and receive complete events as
 * soon as their terminating blank line arrives.
 */
export class SseParser {
  constructor(onEvent) {
    this.onEvent = onEvent
    this.buffer = ''
  }

  feed(text) {
    this.buffer += text
    this.#drain()
  }

  end() {
    if (this.buffer !== '') {
      this.#dispatch(this.buffer)
      this.buffer = ''
    }
  }

  #drain() {
    while (true) {
      const match = EVENT_BOUNDARY.exec(this.buffer)
      if (!match) return
      const block = this.buffer.slice(0, match.index)
      this.buffer = this.buffer.slice(match.index + match[0].length)
      if (block !== '') this.#dispatch(block)
    }
  }

  #dispatch(block) {
    const data = []
    let event
    let id
    let retry
    for (const line of block.split(LINE_BOUNDARY)) {
      if (line === '' || line.startsWith(':')) continue
      const colon = line.indexOf(':')
      const field = colon === -1 ? line : line.slice(0, colon)
      let value = colon === -1 ? '' : line.slice(colon + 1)
      if (value.startsWith(' ')) value = value.slice(1)
      if (field === 'data') data.push(value)
      else if (field === 'event') event = value
      else if (field === 'id' && !value.includes('\0')) id = value
      else if (field === 'retry' && /^\d+$/.test(value)) retry = Number(value)
    }
    if (data.length === 0) return
    this.onEvent({
      data: data.join('\n'),
      ...(id === undefined ? {} : { id }),
      ...(event === undefined ? {} : { event }),
      ...(retry === undefined ? {} : { retry }),
    })
  }
}

export async function* parseSseBody(body, { signal } = {}) {
  if (!body || typeof body.getReader !== 'function') {
    throw new TypeError('SSE response body is not a ReadableStream')
  }
  const reader = body.getReader()
  const decoder = new TextDecoder()
  const pending = []
  const parser = new SseParser((event) => pending.push(event))
  try {
    while (true) {
      if (signal?.aborted) throw signal.reason ?? new Error('SSE aborted')
      const { done, value } = await reader.read()
      if (done) break
      parser.feed(decoder.decode(value, { stream: true }))
      while (pending.length > 0) yield pending.shift()
    }
    parser.feed(decoder.decode())
    parser.end()
    while (pending.length > 0) yield pending.shift()
  } finally {
    try {
      await reader.cancel()
    } catch {
      // The stream may already be closed or errored; cancellation is best effort.
    }
    reader.releaseLock()
  }
}

export function abortableSleep(ms, signal) {
  return new Promise((resolve) => {
    if (signal?.aborted) {
      resolve()
      return
    }
    const timer = setTimeout(done, ms)
    function done() {
      clearTimeout(timer)
      signal?.removeEventListener('abort', done)
      resolve()
    }
    signal?.addEventListener('abort', done, { once: true })
  })
}

async function connectOnce({
  baseUrl,
  client,
  fetchImpl,
  cursor,
  signal,
  onEvent,
  onOpen,
}) {
  const headers = {
    accept: 'text/event-stream',
    'cache-control': 'no-cache',
  }
  if (cursor !== undefined && cursor !== null) {
    headers['Last-Event-ID'] = String(cursor)
  }
  const response = await fetchImpl(buildEventsUrl(baseUrl, client), { headers, signal })
  if (!response.ok || !response.body) {
    const detail = response.body ? await response.text().catch(() => '') : ''
    const error = new Error(
      `GET /api/events failed with HTTP ${response.status}${detail ? `: ${detail}` : ''}`,
    )
    error.status = response.status
    throw error
  }
  await onOpen?.()
  let lastCursor = cursor
  for await (const message of parseSseBody(response.body, { signal })) {
    let event
    try {
      event = JSON.parse(message.data)
    } catch (cause) {
      const error = new Error(`SSE data is not valid JSON: ${message.data.slice(0, 200)}`, {
        cause,
      })
      error.nonRetryableEvent = true
      throw error
    }
    await onEvent(event, message)
    const numericId = Number(message.id ?? event.id)
    if (Number.isFinite(numericId)) lastCursor = Math.max(Number(lastCursor ?? 0), numericId)
    if (signal?.aborted) return lastCursor
  }
  return lastCursor
}

/**
 * fetch + ReadableStream SSE consumer with cursor resumption and exponential
 * reconnect backoff. Every connection attempt (including the first) invokes
 * onBeforeConnect so the bridge can perform its full state reconciliation.
 */
export class SseReconnector {
  constructor({
    baseUrl,
    client = 'dsh_bridge',
    fetchImpl = globalThis.fetch,
    getCursor = () => 0,
    onEvent,
    onBeforeConnect,
    onDisconnect,
    onEventError,
    signal,
    baseDelayMs = 500,
    maxDelayMs = 30_000,
    sleep = abortableSleep,
    logger = console,
  }) {
    if (typeof fetchImpl !== 'function') throw new TypeError('fetchImpl must be a function')
    if (typeof onEvent !== 'function') throw new TypeError('onEvent must be a function')
    this.baseUrl = baseUrl
    this.client = client
    this.fetchImpl = fetchImpl
    this.getCursor = getCursor
    this.onEvent = onEvent
    this.onBeforeConnect = onBeforeConnect
    this.onDisconnect = onDisconnect
    this.onEventError = onEventError
    this.signal = signal
    this.baseDelayMs = baseDelayMs
    this.maxDelayMs = maxDelayMs
    this.sleep = sleep
    this.logger = logger
    this.cursor = 0
  }

  async run() {
    let attempt = 0
    while (!this.signal?.aborted) {
      let connecting = true
      try {
        await this.onBeforeConnect?.({ reconnect: attempt > 0, attempt })
        const seed = Number(await this.getCursor())
        if (Number.isFinite(seed)) this.cursor = Math.max(this.cursor, seed)
        let last = this.cursor
        last = await connectOnce({
          baseUrl: this.baseUrl,
          client: this.client,
          fetchImpl: this.fetchImpl,
          cursor: last,
          signal: this.signal,
          onOpen: () => {
            attempt = 0
          },
          onEvent: async (event, message) => {
            await this.onEvent(event, message)
            const numericId = Number(message.id ?? event.id)
            if (Number.isFinite(numericId)) {
              last = Math.max(last, numericId)
              this.cursor = last
            }
          },
        })
        if (Number.isFinite(Number(last))) {
          this.cursor = Math.max(this.cursor, Number(last))
        }
        if (this.signal?.aborted) break
        connecting = false
        throw new Error('SSE stream closed by the server')
      } catch (error) {
        if (this.signal?.aborted) break
        if (connecting && error?.nonRetryableEvent) this.logger?.warn?.(error.message)
        this.onDisconnect?.(error, { attempt, connecting })
        const delay = Math.min(this.maxDelayMs, this.baseDelayMs * 2 ** attempt)
        attempt += 1
        await this.sleep(delay, this.signal)
      }
    }
  }
}
