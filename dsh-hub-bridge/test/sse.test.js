import assert from 'node:assert/strict'
import test from 'node:test'

import { abortableSleep, buildEventsUrl, parseSseBody, SseReconnector } from '../lib/sse.js'
import { silentLogger, waitFor, delay } from '../test-kit/fake-cordis.js'
import { makeTimelineEvent, startMockHub } from '../test-kit/mock-hub.js'

test('fetch + ReadableStream parses byte-split UTF-8, CRLF, comments, and multi-line data', async () => {
  assert.equal(typeof globalThis.EventSource, 'undefined')
  const event1 = makeTimelineEvent({
    id: 1,
    event_type: 'noop',
    work_package_id: 7,
    payload: { text: '中文分块与emoji🚀', nested: { ok: true } },
  })
  const event2 = makeTimelineEvent({
    id: 2,
    event_type: 'review_rejected',
    work_package_id: 7,
    payload: { comment: '请修复边界' },
  })
  const json1 = JSON.stringify(event1)
  const splitAt = json1.indexOf('"event_type"')
  const raw =
    ': keep-alive\r\n\r\n' +
    `id: 1\r\ndata: ${json1.slice(0, splitAt)}\r\ndata: ${json1.slice(splitAt)}\r\n\r\n` +
    `id: 2\ndata: ${JSON.stringify(event2)}\n\n`

  const server = await startMockHub()
  try {
    server.sseHook = async ({ req, res }) => {
      assert.equal(req.headers.accept, 'text/event-stream')
      assert.equal(req.headers['last-event-id'], '0')
      const bytes = Buffer.from(raw, 'utf8')
      for (let offset = 0; offset < bytes.length; offset += 2) {
        res.write(bytes.subarray(offset, offset + 2))
        await delay(1)
      }
      res.end()
      return true
    }
    const response = await fetch(`${server.url}/api/events`, {
      headers: { accept: 'text/event-stream', 'Last-Event-ID': '0' },
    })
    assert.equal(response.status, 200)
    assert.ok(response.body instanceof ReadableStream)
    const messages = []
    for await (const message of parseSseBody(response.body)) {
      messages.push(message)
    }
    assert.equal(messages.length, 2)
    assert.equal(messages[0].id, '1')
    assert.deepEqual(JSON.parse(messages[0].data), event1)
    assert.equal(messages[1].id, '2')
    assert.equal(JSON.parse(messages[1].data).payload.comment, '请修复边界')
  } finally {
    await server.close()
  }
})

test('reconnector resumes with Last-Event-ID after a dropped stream and backs off', async () => {
  const server = await startMockHub()
  const seen = []
  const before = []
  const delays = []
  const controller = new AbortController()
  let cursor = 0
  try {
    server.sseHook = async ({ server: hub, res, connection }) => {
      if (connection.index !== 1) return false
      const first = hub.emit(makeTimelineEvent({ id: 1, event_type: 'noop', payload: { n: 1 } }))
      const second = hub.emit(makeTimelineEvent({ id: 2, event_type: 'noop', payload: { n: 2 } }))
      const raw = [first, second]
        .map((event) => `id: ${event.id}\r\ndata: ${JSON.stringify(event)}\r\n\r\n`)
        .join('')
      const bytes = Buffer.from(raw, 'utf8')
      for (let offset = 0; offset < bytes.length; offset += 11) {
        res.write(bytes.subarray(offset, offset + 11))
        await delay(1)
      }
      await delay(4)
      res.end()
      return true
    }
    const reconnect = new SseReconnector({
      baseUrl: server.url,
      signal: controller.signal,
      getCursor: () => cursor,
      onBeforeConnect: async (info) => {
        before.push(info)
      },
      onEvent: async (event) => {
        seen.push(event.id)
        cursor = Math.max(cursor, Number(event.id))
      },
      baseDelayMs: 20,
      maxDelayMs: 80,
      sleep: async (ms, signal) => {
        delays.push(ms)
        await abortableSleep(ms, signal)
      },
      logger: silentLogger(),
    })
    const running = reconnect.run()
    await waitFor(() => server.sseConnections.length >= 2, {
      message: 'expected an automatic SSE reconnect',
    })
    // Allow the default second-connection handler to register its live client.
    await delay(15)
    server.emit(makeTimelineEvent({ id: 3, event_type: 'noop', payload: { n: 3 } }))
    await waitFor(() => seen.length === 3)
    controller.abort()
    await running

    assert.deepEqual(before.map((item) => item.reconnect), [false, true])
    assert.ok(before[0].attempt === 0 && before[1].attempt === 1)
    assert.equal(server.sseConnections[0].lastEventId, '0')
    assert.equal(server.sseConnections[1].lastEventId, '2')
    assert.deepEqual(seen, [1, 2, 3])
    assert.equal(delays[0], 20)
    assert.ok(delays[0] >= 20 && delays[0] <= 80)
  } finally {
    controller.abort()
    await server.close()
  }
})

test('parseSseBody releases a real stream when its AbortSignal is cancelled', async () => {
  const server = await startMockHub()
  try {
    server.sseHook = async ({ res }) => {
      res.write(': waiting\n\n')
      return true
    }
    const controller = new AbortController()
    const response = await fetch(`${server.url}/api/events`, { signal: controller.signal })
    const collecting = (async () => {
      const got = []
      for await (const message of parseSseBody(response.body, { signal: controller.signal })) {
        got.push(message)
      }
      return got
    })()
    setTimeout(() => controller.abort(), 20)
    await assert.rejects(collecting)
  } finally {
    await server.close()
  }
})

test('SSE connections carry client=dsh_bridge, preserve existing query params, and accept a client override', async () => {
  assert.equal(
    buildEventsUrl('http://127.0.0.1:7788'),
    'http://127.0.0.1:7788/api/events?client=dsh_bridge',
  )
  assert.equal(
    buildEventsUrl('http://127.0.0.1:7788/prefix/?tenant=alpha&view=compact'),
    'http://127.0.0.1:7788/prefix/api/events?tenant=alpha&view=compact&client=dsh_bridge',
  )
  const server = await startMockHub()
  try {
    server.sseHook = async ({ res }) => {
      res.end()
      return true
    }
    const connect = async (options) => {
      const controller = new AbortController()
      const before = server.sseConnections.length
      const reconnect = new SseReconnector({
        baseUrl: options.baseUrl,
        ...(options.client === undefined ? {} : { client: options.client }),
        signal: controller.signal,
        onEvent: () => {},
        baseDelayMs: 60,
        maxDelayMs: 120,
        logger: silentLogger(),
      })
      const running = reconnect.run()
      await waitFor(() => server.sseConnections.length > before, {
        message: 'expected a new SSE connection',
      })
      const connection = server.sseConnections[before]
      controller.abort()
      await running
      return new URL(connection.url, 'http://placeholder')
    }

    const withExistingParams = await connect({
      baseUrl: `${server.url}/?tenant=alpha&view=compact`,
    })
    assert.equal(withExistingParams.pathname, '/api/events')
    assert.equal(withExistingParams.searchParams.get('client'), 'dsh_bridge')
    assert.equal(withExistingParams.searchParams.get('tenant'), 'alpha')
    assert.equal(withExistingParams.searchParams.get('view'), 'compact')

    const overridden = await connect({
      baseUrl: `${server.url}/?tenant=beta`,
      client: 'custom_client',
    })
    assert.equal(overridden.pathname, '/api/events')
    assert.equal(overridden.searchParams.get('client'), 'custom_client')
    assert.equal(overridden.searchParams.get('tenant'), 'beta')
  } finally {
    await server.close()
  }
})
