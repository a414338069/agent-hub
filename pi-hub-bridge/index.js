import { loadExtensionConfig } from './lib/config.js'
import { HubClient } from './lib/http.js'
import {
  UNATTENDED_SYSTEM_PROMPT,
  escalationBody,
  selectFeedback,
} from './lib/messages.js'
import { PiUsageReporter, formatModel } from './lib/usage.js'

function errorMessage(error) {
  if (typeof error === 'string') return error
  if (error && typeof error === 'object' && typeof error.message === 'string') return error.message
  return String(error)
}

function toolResult(value) {
  return {
    content: [{ type: 'text', text: JSON.stringify(value) }],
    details: value,
  }
}

function boundSessionId(config, ctx) {
  if (typeof config.sessionId === 'string' && config.sessionId !== '') return config.sessionId
  const fromSession = ctx?.sessionManager?.getSessionId?.()
  return typeof fromSession === 'string' && fromSession.trim() !== '' ? fromSession : null
}

const NO_PARAMETERS = Object.freeze({
  type: 'object',
  properties: {},
  additionalProperties: false,
})

function createHubTools({ client, config, logger }) {
  const workPackageId = config.workPackageId
  return [
    {
      name: 'hub_get_context',
      label: 'Hub Get Context',
      description:
        'Read the current Agent Hub work package bound to this pi session: package details, the read-only blueprint, the latest handoff, and the latest review rejection, gate failure, merge conflict, and decision feedback.',
      promptSnippet: 'hub_get_context: read the bound work package, blueprint, handoff, and feedback',
      promptGuidelines: [
        'Use hub_get_context before starting work to read the bound work package, read-only blueprint, latest handoff, and latest review/gate/conflict/decision feedback.',
      ],
      parameters: NO_PARAMETERS,
      async execute(_toolCallId, _params, signal) {
        try {
          const workPackage = await client.get(`/api/work-packages/${workPackageId}`, { signal })
          const [initiative, handoff, timeline] = await Promise.all([
            client.get(`/api/initiatives/${workPackage.initiative_id}`, { signal }),
            client.getOptional(`/api/work-packages/${workPackageId}/handoffs/latest`, { signal }),
            client.get(`/api/work-packages/${workPackageId}/timeline`, { signal }),
          ])
          return toolResult({
            work_package: workPackage,
            blueprint: {
              read_only: true,
              initiative_id: initiative.id,
              initiative_code: initiative.code,
              initiative_title: initiative.title,
              version: initiative.blueprint_version,
              locked: initiative.blueprint_locked,
              markdown: initiative.blueprint_markdown,
            },
            latest_handoff: handoff,
            feedback: selectFeedback(timeline),
          })
        } catch (error) {
          throw new Error(`hub_get_context failed: ${errorMessage(error)}`, { cause: error })
        }
      },
    },
    {
      name: 'hub_submit',
      label: 'Hub Submit',
      description:
        'Submit the current bound work package to the Agent Hub mechanical gate. Returns the gate outcome, real evidence, the updated work package, and an optional escalation decision.',
      promptSnippet: 'hub_submit: submit the bound work package to the mechanical gate',
      promptGuidelines: [
        'Use hub_submit when the implementation and local verification are complete, with a concise summary of changes, real checks, and any tradeoffs.',
      ],
      parameters: {
        type: 'object',
        properties: {
          summary: {
            type: 'string',
            description: 'Concise delivery summary for this submission.',
          },
        },
        required: ['summary'],
        additionalProperties: false,
      },
      async execute(_toolCallId, params = {}, signal) {
        try {
          const result = await client.post(
            `/api/work-packages/${workPackageId}/submit`,
            { summary: typeof params.summary === 'string' ? params.summary : '' },
            { signal },
          )
          return toolResult(result)
        } catch (error) {
          throw new Error(`hub_submit failed: ${errorMessage(error)}`, { cause: error })
        }
      },
    },
    {
      name: 'hub_save_handoff',
      label: 'Hub Save Handoff',
      description:
        'Save a structured handoff for the current bound Agent Hub work package. The Hub archives the calling pi session as ROTATED in the same transaction so a successor session can continue from the handoff.',
      promptSnippet: 'hub_save_handoff: hand off progress to the next delivery session',
      promptGuidelines: [
        'Use hub_save_handoff when the Agent Hub waterline notice asks for a handoff, or when ending the session and handing progress to a successor.',
      ],
      parameters: {
        type: 'object',
        properties: {
          progress_summary: {
            type: 'string',
            description: 'What has been completed and where the work currently stands.',
          },
          changed_files: {
            type: 'array',
            items: { type: 'string' },
            description: 'Files already changed or created in the worktree.',
          },
          key_decisions: {
            type: 'string',
            description: 'Important implementation choices, tradeoffs, and constraints discovered.',
          },
          remaining_risks: {
            type: 'string',
            description: 'Open risks, known failures, or unresolved questions.',
          },
          next_actions: {
            type: 'string',
            description: 'Concrete ordered steps for the successor delivery session.',
          },
        },
        required: ['progress_summary', 'next_actions'],
        additionalProperties: false,
      },
      async execute(_toolCallId, params = {}, signal, _onUpdate, ctx) {
        try {
          const sessionId = boundSessionId(config, ctx)
          if (!sessionId) {
            throw new Error('no bound pi session id (AGENT_HUB_SESSION_ID or ctx.sessionManager)')
          }
          const handoff = await client.post(
            `/api/work-packages/${workPackageId}/handoffs`,
            {
              source_session_id: sessionId,
              progress_summary: typeof params.progress_summary === 'string' ? params.progress_summary : '',
              changed_files: Array.isArray(params.changed_files) ? params.changed_files : [],
              key_decisions: typeof params.key_decisions === 'string' ? params.key_decisions : '',
              remaining_risks: typeof params.remaining_risks === 'string' ? params.remaining_risks : '',
              next_actions: typeof params.next_actions === 'string' ? params.next_actions : '',
            },
            { signal },
          )
          // The server marked this session ROTATED in the handoff transaction;
          // ask Pi to settle the current run and exit so the worker can spawn
          // the successor session with the new handoff injected.
          try {
            ctx?.shutdown?.()
          } catch (error) {
            logger?.warn?.(`pi-hub-bridge: ctx.shutdown after handoff failed: ${errorMessage(error)}`)
          }
          return toolResult(handoff)
        } catch (error) {
          if (error?.message?.startsWith('hub_save_handoff failed:')) throw error
          throw new Error(`hub_save_handoff failed: ${errorMessage(error)}`, { cause: error })
        }
      },
    },
    {
      name: 'hub_escalate',
      label: 'Hub Escalate',
      description:
        'Escalate the current bound work package to its owner: blueprint gap or out-of-bounds decision (default), execution anomaly, or high-risk notice. Returns the created Agent Hub decision.',
      promptSnippet: 'hub_escalate: escalate a blueprint gap, anomaly, or high-risk decision',
      promptGuidelines: [
        'Use hub_escalate only for a real blueprint gap, out-of-scope/redline decision, execution anomaly, or high-risk notice; do not use it for ordinary in-scope decisions.',
      ],
      parameters: {
        type: 'object',
        properties: {
          kind: {
            type: 'string',
            enum: ['blueprint_boundary', 'execution_anomaly', 'high_risk'],
            description: 'Decision kind. Defaults to blueprint_boundary when omitted.',
          },
          background: {
            type: 'string',
            description:
              'For blueprint_boundary: why the blueprint is insufficient; for anomaly/high_risk it is a fallback for detail/reason.',
          },
          options: {
            type: 'array',
            items: { type: 'string' },
            description: 'Blueprint-boundary candidate options for the owner.',
          },
          architect_advice: {
            type: 'string',
            description:
              'Blueprint-boundary recommendation from the delivery seat (lead) submitting the escalation: the suggested option and its tradeoff for the owner.',
          },
          anomaly: {
            type: 'string',
            enum: ['error', 'blocked', 'timeout'],
            description: 'Anomaly category for execution_anomaly. Defaults to error.',
          },
          detail: {
            type: 'string',
            description: 'Concrete execution anomaly detail when kind is execution_anomaly.',
          },
          reason: {
            type: 'string',
            description: 'Reason for a high_risk escalation.',
          },
        },
        additionalProperties: false,
      },
      async execute(_toolCallId, params = {}, signal) {
        try {
          const result = await client.post(
            `/api/work-packages/${workPackageId}/escalate`,
            escalationBody(params),
            { signal },
          )
          return toolResult(result)
        } catch (error) {
          throw new Error(`hub_escalate failed: ${errorMessage(error)}`, { cause: error })
        }
      },
    },
  ]
}

/**
 * Pi Extension entry.
 *
 * Managed delivery mode is activated ONLY when AGENT_HUB_WORK_PACKAGE_ID is
 * present. In ordinary interactive sessions the extension stays silent and
 * registers only the `/hub` status command.
 */
export default function piHubBridge(pi, runtime = {}) {
  const env = runtime.env ?? process.env
  const logger = runtime.logger ?? console
  const config = loadExtensionConfig(env, runtime)
  const client = new HubClient({
    baseUrl: config.baseUrl,
    fetchImpl: runtime.fetchImpl ?? globalThis.fetch,
  })

  pi.registerCommand('hub', {
    description: '查看 Agent Hub 连接状态与当前绑定的工作包',
    handler: async (_args, ctx) => {
      const lines = []
      try {
        if (config.managed) {
          const pkg = await client.get(`/api/work-packages/${config.workPackageId}`)
          const sessionId = boundSessionId(config, ctx)
          lines.push(`Agent Hub 托管交付：工作包 [${pkg.code}] ${pkg.title}`)
          lines.push(`状态：${pkg.status}；工作包 id：${pkg.id}；会话：${sessionId ?? '未绑定'}`)
        } else {
          const status = await client.get('/api/status')
          const state = status?.globally_paused ? '全局已暂停' : '运行中'
          const total = status?.work_packages?.total ?? '未知'
          const active = status?.initiatives?.active ?? 0
          const initiatives = status?.initiatives?.total ?? 0
          lines.push(`Agent Hub：${state}`)
          lines.push(`工作包总数：${total}；需求单：进行中 ${active} / 共 ${initiatives}`)
        }
        lines.push(`Hub：${config.baseUrl}`)
      } catch (error) {
        lines.push(`Agent Hub 状态查询失败：${errorMessage(error)}`)
      }
      const text = lines.join('\n')
      try {
        ctx?.ui?.notify?.(text, 'info')
      } catch {
        // Status notification is best effort.
      }
      return text
    },
  })

  if (!config.managed) return

  for (const definition of createHubTools({ client, config, logger })) {
    pi.registerTool(definition)
  }

  pi.on('before_agent_start', async (event) => {
    if (typeof event?.systemPrompt !== 'string') return
    if (event.systemPrompt.includes(UNATTENDED_SYSTEM_PROMPT)) return
    return { systemPrompt: `${event.systemPrompt}\n\n${UNATTENDED_SYSTEM_PROMPT}` }
  })

  const usageReporter = new PiUsageReporter({ client, logger })
  let initiativeId = config.initiativeId
  let initiativeResolved = initiativeId !== null
  let initiativePromise = null

  async function resolveInitiativeId(signal) {
    if (initiativeResolved) return initiativeId
    if (!initiativePromise) {
      initiativePromise = client
        .get(`/api/work-packages/${config.workPackageId}`, { signal })
        .then((pkg) => {
          const value = Number(pkg?.initiative_id)
          if (Number.isSafeInteger(value) && value > 0) {
            initiativeId = value
            initiativeResolved = true
          }
          return initiativeId
        })
        .finally(() => {
          initiativePromise = null
        })
    }
    return initiativePromise
  }

  pi.on('turn_end', async (event, ctx) => {
    try {
      const message = event?.message
      if (!message || message.role !== 'assistant' || !message.usage) return
      const sessionId = boundSessionId(config, ctx)
      if (!sessionId) return
      const resolvedInitiative = await resolveInitiativeId(ctx?.signal).catch((error) => {
        logger?.warn?.(
          `pi-hub-bridge: failed to resolve initiative for usage report: ${errorMessage(error)}`,
        )
        return initiativeId
      })
      if (!resolvedInitiative) return
      const model =
        formatModel(message.provider, message.model) ??
        formatModel(ctx?.model?.provider, ctx?.model?.id) ??
        'unknown'
      const timestamp = message.timestamp ?? Date.now()
      const turnKey = `${event?.turnIndex ?? 't'}:${timestamp}`
      await usageReporter.record({
        workPackageId: config.workPackageId,
        initiativeId: resolvedInitiative,
        sessionId,
        model,
        usage: message.usage,
        turnKey,
        signal: ctx?.signal,
      })
    } catch (error) {
      logger?.warn?.(`pi-hub-bridge: usage report at turn_end failed: ${errorMessage(error)}`)
    }
  })

  pi.on('session_shutdown', async (_event, ctx) => {
    const sessionId = boundSessionId(config, ctx)
    if (sessionId) usageReporter.forget(sessionId)
  })
}

export { createHubTools }
