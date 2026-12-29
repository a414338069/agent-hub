import test from 'node:test'
import assert from 'node:assert/strict'
import {
  JsonlDecoder,
} from '../lib/rpc-client.js'
import {
  loadExtensionConfig,
  loadWorkerConfig,
  normalizeModel,
  normalizeThinking,
} from '../lib/config.js'
import {
  UNATTENDED_SYSTEM_PROMPT,
  buildRotationText,
  buildTaskText,
  escalationBody,
  latestDecisionDirective,
} from '../lib/messages.js'
import { UsageFolder, bucketsOf, formatModel } from '../lib/usage.js'
import { SseParser, buildEventsUrl } from '../lib/sse.js'

test('JsonlDecoder splits strictly on LF, tolerates CRLF, and keeps U+2028/U+2029 inside strings', () => {
  const records = []
  const errors = []
  const decoder = new JsonlDecoder((record) => records.push(record), {
    onError: (error, line) => errors.push({ error, line }),
  })
  const line1 = Buffer.from('{"type":"a","text":"x\u2028y\u2029z","zh":"你好"}', 'utf8')
  // Split a multi-byte UTF-8 character across two chunks; only LF ends a record.
  decoder.feed(line1.subarray(0, 3))
  decoder.feed(line1.subarray(3))
  decoder.feed(Buffer.from('\r\n'))
  decoder.feed(Buffer.from('not-json\n'))
  decoder.feed(Buffer.from('{"type":"b"}')) // no trailing LF, flushed by end()
  decoder.end()

  assert.equal(errors.length, 1)
  assert.match(errors[0].line, /not-json/)
  assert.deepEqual(records, [
    { type: 'a', text: 'x\u2028y\u2029z', zh: '你好' },
    { type: 'b' },
  ])
})

test('config normalization supports Pi model/thinking options and extension binding', () => {
  assert.deepEqual(normalizeModel('openai/gpt-5'), { model: 'openai/gpt-5' })
  assert.deepEqual(normalizeModel({ provider: 'acme', model: 'm1' }), {
    provider: 'acme',
    model: 'm1',
  })
  assert.equal(normalizeModel('  '), null)
  assert.throws(() => normalizeModel({ model: '' }), /model\.model/)
  assert.equal(normalizeThinking('HIGH'), 'high')
  assert.equal(normalizeThinking(''), null)
  assert.throws(() => normalizeThinking('ultra'), /thinking/)

  const worker = loadWorkerConfig(
    {
      AGENT_HUB_BASE_URL: 'http://127.0.0.1:9999/',
      AGENT_HUB_PI_MODEL: 'acme/m1',
      AGENT_HUB_PI_THINKING: 'medium',
      AGENT_HUB_HANDOFF_TOKEN_THRESHOLD: '1234',
      AGENT_HUB_PI_CMD_ARGS: '["a","b"]',
    },
    ['--thinking', 'high'],
  )
  assert.equal(worker.baseUrl, 'http://127.0.0.1:9999')
  assert.deepEqual(worker.model, { model: 'acme/m1' })
  assert.equal(worker.thinking, 'high')
  assert.equal(worker.handoffTokenThreshold, 1234)
  assert.deepEqual(worker.piCommandArgs, ['a', 'b'])
  assert.throws(() => loadWorkerConfig({}, ['--bogus']), /unknown worker option/)
  assert.deepEqual(loadWorkerConfig({}, ['--help']), { help: true })

  const interactive = loadExtensionConfig({ AGENT_HUB_BASE_URL: 'http://127.0.0.1:1' })
  assert.equal(interactive.managed, false)
  const managed = loadExtensionConfig({
    AGENT_HUB_WORK_PACKAGE_ID: '12',
    AGENT_HUB_INITIATIVE_ID: '3',
    AGENT_HUB_SESSION_ID: 'pi-session-1',
    AGENT_HUB_BASE_URL: 'http://127.0.0.1:1/',
  })
  assert.deepEqual(managed, {
    managed: true,
    workPackageId: 12,
    initiativeId: 3,
    sessionId: 'pi-session-1',
    baseUrl: 'http://127.0.0.1:1',
  })
  assert.throws(
    () => loadExtensionConfig({ AGENT_HUB_WORK_PACKAGE_ID: 'not-a-number' }),
    /positive integer/,
  )
})

test('task text puts the latest decision directive at the very top and keeps feedback visible', () => {
  const workPackage = {
    id: 5,
    code: 'WP-005',
    title: '测试工作包',
    status: 'IN_DEV',
    initiative_id: 1,
    worktree_path: '/tmp/worktree',
    branch_name: 'hub-wp/REQ-1/WP-005',
    description: '实现功能',
    scope: 'pi-hub-bridge/**',
    non_goals: '不要越界',
    verify_cmd: 'node --test',
  }
  const events = [
    { event_type: 'review_rejected', payload: { comment: '旧意见' } },
    {
      event_type: 'decision_resolved',
      payload: { comment: '按方案 B 执行', code: 'DEC-001', action: 'resume', status: 'IN_DEV' },
    },
  ]
  assert.deepEqual(latestDecisionDirective(events), {
    comment: '按方案 B 执行',
    code: 'DEC-001',
    action: 'resume',
    status: 'IN_DEV',
  })
  const text = buildTaskText({ workPackage, events })
  assert.ok(text.startsWith('【最新裁决指令（必须优先执行）】\n裁决意见：按方案 B 执行'))
  assert.ok(text.includes('裁决单 DEC-001'))
  assert.ok(text.includes('[review_rejected]'))
  assert.ok(text.includes('[decision_resolved]'))
  assert.ok(text.includes('禁止调用 ask_user_question'))

  const withoutDirective = buildTaskText({
    workPackage,
    events: [{ event_type: 'review_rejected', payload: { comment: '打回' } }],
  })
  assert.ok(withoutDirective.startsWith('你是 Agent Hub 的交付席'))
  assert.equal(latestDecisionDirective([{ event_type: 'decision_resolved', payload: {} }]), null)
  assert.ok(UNATTENDED_SYSTEM_PROMPT.includes('hub_get_context'))
  assert.ok(UNATTENDED_SYSTEM_PROMPT.includes('禁止调用 ask_user_question'))
})

test('rotation text and escalation body match the hub contract', () => {
  const text = buildRotationText({
    workPackage: { code: 'WP-1' },
    tokenUsed: 400000,
    rounds: 3,
    threshold: '400000 tokens / 3 rounds',
  })
  assert.ok(text.startsWith('[Agent Hub 水位轮转] [WP-1]'))
  assert.ok(text.includes('totalTokens=400000'))
  assert.ok(text.includes('rounds_in_session=3'))
  assert.deepEqual(escalationBody({ background: '缺口', options: ['A', 'B'], architect_advice: '选 A' }), {
    kind: 'blueprint_boundary',
    seat: 'lead',
    background: '缺口',
    options: ['A', 'B'],
    architect_advice: '选 A',
  })
  assert.deepEqual(
    escalationBody({ kind: 'execution_anomaly', anomaly: 'blocked', detail: '卡住' }),
    { kind: 'execution_anomaly', anomaly: 'blocked', detail: '卡住' },
  )
  assert.deepEqual(escalationBody({ kind: 'high_risk', reason: '高风险' }), {
    kind: 'high_risk',
    reason: '高风险',
  })
})

test('UsageFolder folds exact four buckets idempotently and ignores reasoning double count', () => {
  assert.deepEqual(bucketsOf({ input: 10, output: 5, reasoning: 3, cacheRead: 2, cacheWrite: 1 }), {
    inputTokens: 10,
    outputTokens: 5,
    cacheReadTokens: 2,
    cacheWriteTokens: 1,
  })
  assert.deepEqual(
    bucketsOf({ input_tokens: 4, output_tokens: 3, cache_read_tokens: 2, cache_write_tokens: 1 }),
    { inputTokens: 4, outputTokens: 3, cacheReadTokens: 2, cacheWriteTokens: 1 },
  )
  assert.equal(formatModel('acme', 'm1'), 'acme/m1')
  assert.equal(formatModel(null, 'm1'), 'm1')

  const folder = new UsageFolder()
  folder.add({
    key: 't1',
    turn: 't1',
    model: 'acme/m1',
    usage: { input: 10, output: 3, reasoning: 2, cacheRead: 5, cacheWrite: 2 },
  })
  folder.add({
    key: 't2',
    turn: 't2',
    model: 'acme/m1',
    usage: { input: 7, output: 1, cacheRead: 0, cacheWrite: 4 },
  })
  // Re-adding an existing key replaces the sample, never double counts.
  folder.add({
    key: 't2',
    turn: 't2',
    model: 'acme/m1',
    usage: { input: 7, output: 1, cacheRead: 0, cacheWrite: 4 },
  })
  assert.equal(folder.totalTokens(), 10 + 3 + 5 + 2 + 7 + 1 + 4)
  assert.deepEqual(folder.rows(), [
    {
      model: 'acme/m1',
      input_tokens: 17,
      output_tokens: 4,
      cache_read_tokens: 5,
      cache_write_tokens: 6,
      context_peak_tokens: 17,
      turns_count: 2,
    },
  ])
})

test('SSE URL carries client=pi_bridge and parser handles chunked frames', () => {
  const url = new URL(buildEventsUrl('http://127.0.0.1:7788/proxy?token=abc', 'pi_bridge'))
  assert.equal(url.pathname, '/proxy/api/events')
  assert.equal(url.searchParams.get('client'), 'pi_bridge')
  assert.equal(url.searchParams.get('token'), 'abc')

  const events = []
  const parser = new SseParser((event) => events.push(event))
  parser.feed(': keep-alive\n\nid: 7\ndata: {"a":1}\n')
  parser.feed('data: line2\n\n')
  parser.end()
  assert.equal(events.length, 1)
  assert.equal(events[0].id, '7')
  assert.equal(events[0].data, '{"a":1}\nline2')
})
