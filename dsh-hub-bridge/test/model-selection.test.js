import assert from 'node:assert/strict'
import test from 'node:test'

import { normalizeModel } from '../lib/config.js'
import { DshSessionService } from '../lib/dsh-sessions.js'
import { createFakeCordis, silentLogger } from '../test-kit/fake-cordis.js'

const SELECTION = {
  provider: 'magpie',
  model: 'group/deepseek-flash',
  reasoningEffort: 'max',
}

function makeService() {
  const ctx = createFakeCordis()
  ctx.agentDefaultModel = { currentSelection: () => SELECTION }
  const service = new DshSessionService({
    ctx,
    randomUUID: () => '00000000-0000-4000-8000-000000000001',
    logger: silentLogger(),
  })
  return { ctx, service }
}

test('createSession passes the profile default selection as agentOptions', async () => {
  const { ctx, service } = makeService()
  try {
    await service.createSession({
      id: 7,
      code: 'WP-MODEL',
      title: '模型选择测试',
      worktree_path: 'D:\\tmp\\wt',
    })
    const create = ctx.calls.find(
      (call) => call.service === 'agents' && call.method === 'create',
    )
    assert.deepEqual(create.options.agentOptions, SELECTION)
  } finally {
    await ctx.dispose()
  }
})

test('resume passes the profile default selection as agentOptions', async () => {
  const { ctx, service } = makeService()
  try {
    await service.resume('hub-wp-7-existing')
    const resume = ctx.calls.find(
      (call) => call.service === 'agents' && call.method === 'resume',
    )
    assert.equal(resume.sessionId, 'hub-wp-7-existing')
    assert.deepEqual(resume.agentOptions, SELECTION)
  } finally {
    await ctx.dispose()
  }
})

test('a configured model override wins over the default for create and resume, and clearing it falls back', async () => {
  const ctx = createFakeCordis()
  ctx.agentDefaultModel = { currentSelection: () => SELECTION }
  const override = normalizeModel({
    provider: ' magpie ',
    model: ' group/deepseek-pro ',
    reasoningEffort: ' high ',
  })
  const service = new DshSessionService({
    ctx,
    config: { model: override },
    randomUUID: () => '00000000-0000-4000-8000-000000000003',
    logger: silentLogger(),
  })
  try {
    await service.createSession({
      id: 9,
      code: 'WP-OVERRIDE',
      title: '模型覆盖测试',
      worktree_path: 'D:\\tmp\\wt-override',
    })
    const create = ctx.calls.find(
      (call) => call.service === 'agents' && call.method === 'create',
    )
    assert.deepEqual(create.options.agentOptions, {
      provider: 'magpie',
      model: 'group/deepseek-pro',
      reasoningEffort: 'high',
    })

    await service.resume('hub-wp-9-existing')
    const resume = ctx.calls.find(
      (call) => call.service === 'agents' && call.method === 'resume',
    )
    assert.deepEqual(resume.agentOptions, {
      provider: 'magpie',
      model: 'group/deepseek-pro',
      reasoningEffort: 'high',
    })

    // Clearing the override returns to the profile default selection.
    service.config = { model: null }
    await service.createSession({
      id: 10,
      code: 'WP-DEFAULT',
      title: '回退默认模型',
      worktree_path: 'D:\\tmp\\wt-default',
    })
    const fallbackCreate = ctx.calls
      .filter((call) => call.service === 'agents' && call.method === 'create')
      .at(-1)
    assert.deepEqual(fallbackCreate.options.agentOptions, SELECTION)

    await service.resume('hub-wp-10-existing')
    const fallbackResume = ctx.calls
      .filter((call) => call.service === 'agents' && call.method === 'resume')
      .at(-1)
    assert.deepEqual(fallbackResume.agentOptions, SELECTION)
  } finally {
    await ctx.dispose()
  }
})

test('agent creation still works when the default model service is unavailable', async () => {
  const ctx = createFakeCordis()
  const service = new DshSessionService({
    ctx,
    randomUUID: () => '00000000-0000-4000-8000-000000000002',
    logger: silentLogger(),
  })
  try {
    await service.createSession({
      id: 8,
      code: 'WP-NOMODEL',
      title: '无默认模型服务',
      worktree_path: 'D:\\tmp\\wt2',
    })
    const create = ctx.calls.find(
      (call) => call.service === 'agents' && call.method === 'create',
    )
    assert.equal('agentOptions' in create.options, false)
  } finally {
    await ctx.dispose()
  }
})

test('top-level reasoningEffort overrides the default selection when model is null for create and resume', async () => {
  const ctx = createFakeCordis()
  ctx.agentDefaultModel = { currentSelection: () => SELECTION }
  const service = new DshSessionService({
    ctx,
    config: { model: null, reasoningEffort: 'high' },
    randomUUID: () => '00000000-0000-4000-8000-000000000004',
    logger: silentLogger(),
  })
  try {
    await service.createSession({
      id: 11,
      code: 'WP-DEFAULT-EFFORT',
      title: '默认模型覆盖思考深度',
      worktree_path: 'D:\\tmp\\wt-effort',
    })
    const create = ctx.calls.find(
      (call) => call.service === 'agents' && call.method === 'create',
    )
    assert.deepEqual(create.options.agentOptions, {
      provider: 'magpie',
      model: 'group/deepseek-flash',
      reasoningEffort: 'high',
    })

    await service.resume('hub-wp-11-existing')
    const resume = ctx.calls.find(
      (call) => call.service === 'agents' && call.method === 'resume',
    )
    assert.deepEqual(resume.agentOptions, {
      provider: 'magpie',
      model: 'group/deepseek-flash',
      reasoningEffort: 'high',
    })

    // Clearing the override returns to the profile selection's own effort.
    service.config = { model: null, reasoningEffort: null }
    await service.resume('hub-wp-11-existing')
    const fallbackResume = ctx.calls
      .filter((call) => call.service === 'agents' && call.method === 'resume')
      .at(-1)
    assert.deepEqual(fallbackResume.agentOptions, SELECTION)
  } finally {
    await ctx.dispose()
  }
})

test('explicit model override ignores the top-level reasoningEffort', async () => {
  const ctx = createFakeCordis()
  ctx.agentDefaultModel = { currentSelection: () => SELECTION }
  const service = new DshSessionService({
    ctx,
    config: {
      model: normalizeModel({ provider: 'magpie', model: 'group/deepseek-pro' }),
      reasoningEffort: 'max',
    },
    randomUUID: () => '00000000-0000-4000-8000-000000000005',
    logger: silentLogger(),
  })
  try {
    await service.createSession({
      id: 12,
      code: 'WP-EXPLICIT-MODEL',
      title: '显式模型忽略顶层覆盖',
      worktree_path: 'D:\\tmp\\wt-explicit',
    })
    const create = ctx.calls.find(
      (call) => call.service === 'agents' && call.method === 'create',
    )
    assert.deepEqual(create.options.agentOptions, {
      provider: 'magpie',
      model: 'group/deepseek-pro',
    })
  } finally {
    await ctx.dispose()
  }
})
