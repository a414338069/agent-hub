const OUTPUT = {
  schema: { type: 'object', additionalProperties: true },
  render: (_args, value) => [{ type: 'text', text: JSON.stringify(value) }],
}

function errorMessage(error) {
  if (typeof error === 'string') return error
  if (error && typeof error === 'object' && typeof error.message === 'string') return error.message
  return String(error)
}

function escalationBody(args = {}) {
  const kind = args.kind ?? 'blueprint_boundary'
  if (kind === 'execution_anomaly' || kind === 'anomaly') {
    return {
      kind: 'execution_anomaly',
      anomaly: args.anomaly ?? 'error',
      detail: args.detail ?? args.background ?? '',
    }
  }
  if (kind === 'high_risk' || kind === 'risk') {
    return {
      kind: 'high_risk',
      reason: args.reason ?? args.background ?? '',
    }
  }
  return {
    kind: 'blueprint_boundary',
    seat: 'lead',
    background: args.background ?? '',
    options: args.options ?? [],
    architect_advice: args.architect_advice ?? '',
  }
}

export function createHubToolDefinitions({ bridge }) {
  return [
    {
      name: 'hub_get_context',
      description:
        'Read the current Agent Hub work package bound to this DSH session: package details, the read-only blueprint, the latest handoff, and the latest review rejection, gate failure, merge conflict, and decision feedback.',
      parameters: {},
      output: OUTPUT,
      async execute(_args, exec) {
        try {
          const binding = await bridge.resolveBinding(exec?.agent?.id, {
            signal: exec?.signal,
          })
          return await bridge.getContext(binding.workPackageId, { signal: exec?.signal })
        } catch (error) {
          throw new Error(`hub_get_context failed: ${errorMessage(error)}`, { cause: error })
        }
      },
    },
    {
      name: 'hub_submit',
      description:
        'Submit the current work package to the Agent Hub mechanical gate. Returns the gate outcome, real evidence, the updated work package, and an optional escalation decision.',
      parameters: {
        summary: {
          type: 'string',
          required: true,
          description: 'Concise delivery summary for this submission.',
        },
      },
      output: OUTPUT,
      async execute(args = {}, exec) {
        try {
          const binding = await bridge.resolveBinding(exec?.agent?.id, {
            signal: exec?.signal,
          })
          const result = await bridge.client.post(
            `/api/work-packages/${binding.workPackageId}/submit`,
            { summary: args.summary ?? '' },
            { signal: exec?.signal },
          )
          await bridge.afterSubmit({
            workPackageId: binding.workPackageId,
            sessionId: binding.sessionId,
            agent: exec?.agent,
            result,
            signal: exec?.signal,
          })
          return result
        } catch (error) {
          throw new Error(`hub_submit failed: ${errorMessage(error)}`, { cause: error })
        }
      },
    },
    {
      name: 'hub_save_handoff',
      description:
        'Save a structured handoff for the current Agent Hub work package. The Hub archives the calling DSH session as ROTATED in the same transaction so a successor session can continue from the handoff.',
      parameters: {
        progress_summary: {
          type: 'string',
          required: true,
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
          required: true,
          description: 'Concrete ordered steps for the successor delivery session.',
        },
      },
      output: OUTPUT,
      async execute(args = {}, exec) {
        try {
          const binding = await bridge.resolveBinding(exec?.agent?.id, {
            signal: exec?.signal,
          })
          const handoff = await bridge.client.post(
            `/api/work-packages/${binding.workPackageId}/handoffs`,
            {
              source_session_id: binding.sessionId,
              progress_summary: args.progress_summary ?? '',
              changed_files: Array.isArray(args.changed_files) ? args.changed_files : [],
              key_decisions: args.key_decisions ?? '',
              remaining_risks: args.remaining_risks ?? '',
              next_actions: args.next_actions ?? '',
            },
            { signal: exec?.signal },
          )
          await bridge.afterHandoffSaved({
            workPackageId: binding.workPackageId,
            sessionId: binding.sessionId,
            handoff,
          })
          return handoff
        } catch (error) {
          throw new Error(`hub_save_handoff failed: ${errorMessage(error)}`, { cause: error })
        }
      },
    },
    {
      name: 'hub_escalate',
      description:
        'Escalate the current work package to its owner: blueprint gap or out-of-bounds decision (default), execution anomaly, or high-risk notice. Returns the created Agent Hub decision.',
      parameters: {
        kind: {
          type: 'string',
          enum: ['blueprint_boundary', 'execution_anomaly', 'high_risk'],
          description:
            'Decision kind. Defaults to blueprint_boundary when omitted.',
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
      output: OUTPUT,
      async execute(args = {}, exec) {
        try {
          const binding = await bridge.resolveBinding(exec?.agent?.id, {
            signal: exec?.signal,
          })
          return await bridge.client.post(
            `/api/work-packages/${binding.workPackageId}/escalate`,
            escalationBody(args),
            { signal: exec?.signal },
          )
        } catch (error) {
          throw new Error(`hub_escalate failed: ${errorMessage(error)}`, { cause: error })
        }
      },
    },
  ]
}

export function registerHubTools({ ctx, bridge, defineTool }) {
  if (!ctx?.tools || typeof ctx.tools.register !== 'function') {
    throw new Error('DSH service ctx.tools is unavailable')
  }
  if (typeof defineTool !== 'function') {
    throw new Error('defineTool dependency is unavailable')
  }
  const disposers = []
  for (const definition of createHubToolDefinitions({ bridge })) {
    const tool = defineTool(definition)
    const disposer = ctx.tools.register(tool)
    if (typeof disposer === 'function') disposers.push(disposer)
  }
  return disposers
}
