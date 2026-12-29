import { randomUUID } from 'node:crypto'

const FEEDBACK_TYPES = new Set([
  'review_rejected',
  'gate_failed',
  'merge_conflict',
  'decision_created',
  'decision_resolved',
])

export const UNATTENDED_SYSTEM_PROMPT = [
  '【Agent Hub 无人值守交付席约束（托管交付模式）】',
  '你是 Agent Hub 的交付席（seat=lead），当前处于无人值守托管交付模式；工作包与会话已由宿主自动绑定，四个 hub_* 工具禁止也无需模型传入工作包 id 或会话 id。',
  '开始工作前先调用 hub_get_context，读取完整工作包、只读蓝图、最新接力单以及最新审阅/门禁/冲突/裁决意见。',
  '只在绑定工作包的独立 Git worktree 内修改并提交真实 Git commit；不得越出蓝图、scope 或 non_goals，不得修改只读蓝图。',
  '禁止调用 ask_user_question / request_user_input，也禁止在回复里反问或等待人工确认；蓝图与 scope 范围内的实现细节自主拍板并继续执行。',
  '完成后调用 hub_submit 触发机械门禁，并在 summary 中说明取舍与真实检查结果；门禁失败或被审阅打回时，根据最新意见继续修复。',
  '需要交接时调用 hub_save_handoff；只有真正遇到蓝图缺口、越界、红线或阻塞时，才调用 hub_escalate 上报裁决。',
  '若提示顶部出现【最新裁决指令（必须优先执行）】，必须优先执行该裁决意见，再处理其余反馈。',
].join('\n')

export function makeUserMessage(text, id = randomUUID()) {
  if (typeof text !== 'string' || text.trim() === '') {
    throw new TypeError('user message text must not be empty')
  }
  return {
    id,
    role: 'user',
    content: [{ type: 'text', text: text.trim() }],
    source: { kind: 'user' },
  }
}

export function selectFeedback(events) {
  if (!Array.isArray(events)) return []
  return events
    .filter((event) => event && FEEDBACK_TYPES.has(event.event_type))
    .slice(-12)
}

function oneLine(value, max = 1600) {
  const text = typeof value === 'string' ? value : JSON.stringify(value)
  return text.length > max ? `${text.slice(0, max)}…[truncated]` : text
}

export function latestDecisionDirective(events) {
  if (!Array.isArray(events) || events.length === 0) return null
  const latest = events.at(-1)
  if (latest?.event_type !== 'decision_resolved') return null
  const payload = latest.payload ?? {}
  const comment = typeof payload.comment === 'string' ? payload.comment.trim() : ''
  if (comment === '') return null
  return {
    comment,
    code: typeof payload.code === 'string' ? payload.code.trim() : '',
    action: typeof payload.action === 'string' ? payload.action.trim() : '',
    status: typeof payload.status === 'string' ? payload.status.trim() : '',
  }
}

export function formatFeedback(events) {
  const feedback = selectFeedback(events)
  if (feedback.length === 0) return ''
  return feedback
    .map((event) => {
      const payload = event.payload ?? {}
      return `- [${event.event_type}] ${oneLine(payload)}`
    })
    .join('\n')
}

export function formatHandoff(handoff) {
  if (!handoff) return ''
  const changed = Array.isArray(handoff.changed_files)
    ? handoff.changed_files.join(', ')
    : ''
  return [
    `最新接力单 v${handoff.version}（来源会话 ${handoff.source_session_id}）：`,
    `- 当前进度：${handoff.progress_summary}`,
    `- 已改文件：${changed || '（无）'}`,
    `- 关键决策：${handoff.key_decisions || '（无）'}`,
    `- 剩余风险：${handoff.remaining_risks || '（无）'}`,
    `- 下一步：${handoff.next_actions}`,
  ].join('\n')
}

export function buildTaskText({ workPackage, initiative, handoff, events, mode = 'initial' }) {
  const feedback = formatFeedback(events)
  const directive = latestDecisionDirective(events)
  const lines = []
  if (directive) {
    // The latest ruling must stay at the very top of the prompt and must never
    // be truncated inside the JSON feedback digest. Re-delivery is harmless;
    // losing the human/architect directive entirely is a deadlock.
    lines.push(
      '【最新裁决指令（必须优先执行）】',
      `裁决意见：${directive.comment}`,
    )
    const meta = [
      directive.code ? `裁决单 ${directive.code}` : '',
      directive.action ? `动作 ${directive.action}` : '',
      directive.status ? `目标状态 ${directive.status}` : '',
    ].filter(Boolean)
    if (meta.length > 0) lines.push(`（${meta.join('；')}）`)
    lines.push('')
  }
  lines.push(
    `你是 Agent Hub 的交付席（seat=lead），现在处理工作包 [${workPackage.code}] ${workPackage.title}。`,
    `当前状态：${workPackage.status}；工作包 id：${workPackage.id}；所属需求单 id：${workPackage.initiative_id}。`,
    `工作目录（独立 Git worktree）：${workPackage.worktree_path}`,
    `临时分支：${workPackage.branch_name}`,
  )
  if (workPackage.description) lines.push(`目标：${workPackage.description}`)
  if (workPackage.scope) lines.push(`改动边界：${workPackage.scope}`)
  if (workPackage.non_goals) lines.push(`禁止触碰：${workPackage.non_goals}`)
  if (workPackage.verify_cmd) lines.push(`验收命令：${workPackage.verify_cmd}`)
  if (initiative) {
    lines.push(`需求单：[${initiative.code}] ${initiative.title}；蓝图 v${initiative.blueprint_version}（只读）。`)
  }
  lines.push(
    '开始工作前先调用 hub_get_context，读取完整工作包、只读蓝图、最新接力单以及最新审阅/门禁/冲突意见。',
    '只在上述 worktree 内修改并提交真实 Git commit；不得越出蓝图、scope 或 non_goals。',
    '无人值守硬纪律：蓝图已由主人确认锁定；禁止调用 ask_user_question / request_user_input，也禁止在回复里反问或等待人工确认。',
    '蓝图与 scope 范围内的实现细节自主拍板并继续执行，并在 hub_submit 的 summary 中说明取舍；只有真正遇到蓝图缺口、越界、红线或阻塞时，才必须调用 hub_escalate 上报裁决。',
    '完成后调用 hub_submit 触发机械门禁；门禁失败或被审阅打回时，根据最新意见继续修复。',
    '需要保存交接时调用 hub_save_handoff；发现蓝图未覆盖的分叉、阻塞或异常时调用 hub_escalate。',
  )
  if (handoff) {
    lines.push(`这是${mode === 'handoff' ? '接力会话' : '继续处理'}，以下是必须遵守的最新接力单：`, formatHandoff(handoff))
  }
  if (feedback) {
    lines.push('最新审阅/门禁/冲突意见（按时间顺序，越靠后越新）：', feedback)
  }
  return lines.join('\n')
}

export function buildRotationText({ workPackage, tokenUsed, rounds, threshold }) {
  const details = []
  if (tokenUsed !== undefined && tokenUsed !== null) details.push(`totalTokens=${tokenUsed}`)
  if (rounds !== undefined && rounds !== null) details.push(`rounds_in_session=${rounds}`)
  if (threshold) details.push(`阈值=${threshold}`)
  return [
    `[Agent Hub 水位轮转] [${workPackage.code}] 当前会话已达到上下文水位或推进轮阈值${details.length ? `（${details.join('，')}）` : ''}。`,
    '这是本会话的最后一条指令：请不要开始新的实现工作，立刻调用 hub_save_handoff，完整保存 progress_summary、changed_files、key_decisions、remaining_risks、next_actions，把工作交给下一任交付席。',
    '保存成功后服务端会把当前会话归档为 ROTATED；不要重复保存，也不要在本会话继续提交新的推进轮。',
  ].join('\n')
}

/**
 * Build the POST /api/work-packages/:id/escalate body. Kept isomorphic with
 * dsh-hub-bridge: the bound work package comes from the host, never the model.
 */
export function escalationBody(args = {}) {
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
    options: Array.isArray(args.options) ? args.options : [],
    architect_advice: args.architect_advice ?? '',
  }
}
