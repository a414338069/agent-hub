/* Agent Hub 看板 — 原生 ES2020，零构建步骤、零外部依赖。 */
(() => {
  'use strict';

  /* ------------------------------------------------------------------ */
  /* 常量                                                                */
  /* ------------------------------------------------------------------ */

  const TOKEN_THRESHOLD = 400000;
  const ROUND_THRESHOLD = 3;

  const STATUS = {
    DRAFT: '草稿',
    BLOCKED_BY_DEP: '等待依赖',
    READY_FOR_DEV: '待开发',
    IN_DEV: '开发中',
    GATE_CHECKING: '门禁检查中',
    IN_REVIEW: '待审阅',
    MERGING: '合入中',
    DONE: '已合入集成分支',
    BLOCKED_ON_HUMAN: '待裁决',
    PAUSED: '已暂停',
    CANCELLED: '已取消',
  };

  const INITIATIVE_STATUS = {
    ACTIVE: '进行中',
    PAUSED: '已急停',
    COMPLETED: '已收口',
    CANCELLED: '已取消',
  };

  // 工作包合入集成分支后由需求单级检测是否已合入主干（main），避免在每条工作包重复挂「待合入主干」。
  const MERGE_STATE_LABELS = {
    integration: '已合入集成分支',
    pending: '已收口 · 待合入主干',
    main: '已合入主干',
    closed: '已收口',
  };

  const SESSION_STATUS = {
    ACTIVE: '活跃',
    ROTATED: '已轮转',
    FAILED: '失败',
    CANCELLED: '已取消',
  };

  const SEAT_LABELS = { architect: '审阅席', lead: '交付席' };
  const ACTOR_LABELS = { owner: '主人', architect: '审阅席', lead: '交付席', system: '系统' };

  const DECISION_KINDS = {
    REWORK_BREAKER: { label: '返工 / 门禁熔断', short: '返工熔断' },
    BLUEPRINT_BOUNDARY: { label: '蓝图越界', short: '蓝图越界' },
    MERGE_CONFLICT: { label: '合入冲突', short: '合入冲突' },
    EXECUTION_ANOMALY: { label: '执行异常', short: '执行异常' },
    HIGH_RISK: { label: '高风险红线', short: '高风险红线' },
  };

  const DECISION_ACTIONS = {
    REWORK_BREAKER: ['ACCEPT_ADVICE', 'DIRECTIVE', 'RESET_RETRIES_AND_CONTINUE', 'CANCEL_WORK_PACKAGE'],
    BLUEPRINT_BOUNDARY: ['ACCEPT_ADVICE', 'DIRECTIVE', 'UPDATE_BLUEPRINT', 'CANCEL_WORK_PACKAGE'],
    MERGE_CONFLICT: ['ACCEPT_ADVICE', 'DIRECTIVE', 'RESET_RETRIES_AND_CONTINUE', 'CANCEL_WORK_PACKAGE'],
    EXECUTION_ANOMALY: ['ACCEPT_ADVICE', 'DIRECTIVE', 'RESET_RETRIES_AND_CONTINUE', 'CANCEL_WORK_PACKAGE'],
    HIGH_RISK: ['APPROVE_HIGH_RISK', 'CANCEL_WORK_PACKAGE'],
  };

  const ACTION_LABELS = {
    ACCEPT_ADVICE: '采纳建议',
    DIRECTIVE: '指令批示',
    RESET_RETRIES_AND_CONTINUE: '重置计数继续',
    UPDATE_BLUEPRINT: '在线编辑新蓝图',
    APPROVE_HIGH_RISK: '放行高风险',
    CANCEL_WORK_PACKAGE: '取消工作包',
  };

  const ACTION_CONSEQUENCES = {
    ACCEPT_ADVICE: '解除阻塞：工作包回到阻塞前状态（门禁或合入前阻塞会回到开发中），不重置任何计数。',
    DIRECTIVE: '按批示解除阻塞：必须写明下一步要求，工作包回到阻塞前状态。',
    RESET_RETRIES_AND_CONTINUE: '清零触发本次红线的重试计数并回到开发中；执行异常只刷新心跳，不重置业务计数。',
    UPDATE_BLUEPRINT: '立即把需求单蓝图修订为新版本并解除阻塞，不受蓝图锁定限制。',
    APPROVE_HIGH_RISK: '显式放行本次高风险变更；放行不等于合入主干，后续仍按审阅与合入流程推进。',
    CANCEL_WORK_PACKAGE: '把工作包转为已取消且不可恢复；残留的临时 worktree 与分支需另行兜底清理。',
  };

  const COLUMNS = [
    { key: 'todo', title: '待开发', statuses: ['DRAFT', 'BLOCKED_BY_DEP', 'READY_FOR_DEV'] },
    { key: 'dev', title: '开发中', statuses: ['IN_DEV', 'GATE_CHECKING'] },
    { key: 'review', title: '待审阅', statuses: ['IN_REVIEW', 'MERGING'] },
    { key: 'human', title: '待裁决', statuses: ['BLOCKED_ON_HUMAN', 'PAUSED'] },
    { key: 'done', title: '已合入集成分支', statuses: ['DONE', 'CANCELLED'] },
  ];

  const DRAWER_TABS = [
    { key: 'overview', label: '概况' },
    { key: 'blueprint', label: '蓝图' },
    { key: 'timeline', label: '时间轴' },
    { key: 'sessions', label: '会话链' },
    { key: 'handoffs', label: '接力单' },
  ];
  const DRAWER_TAB_KEYS = new Set(DRAWER_TABS.map((tab) => tab.key));

  // 这些 SSE 事件只改工作包（以及关联的会话 / OPEN 裁决单），可用按 id 的增量 patch 收敛；
  // 其余结构性事件（新建、蓝图、批量暂停）回退一次全量快照。
  const PATCHABLE_EVENT_TYPES = new Set([
    'work_package_state_changed',
    'work_package_claimed',
    'submission_received',
    'gate_failed',
    'gate_passed',
    'review_rejected',
    'review_approved',
    'merge_conflict',
    'merge_succeeded',
    'handoff_saved',
    'decision_created',
    'decision_resolved',
    'decision_escalated_to_human',
    'session_registered',
    'session_rotated',
    'work_package_paused',
    'work_package_resumed',
  ]);
  const DECISION_EVENT_TYPES = new Set(['decision_created', 'decision_resolved', 'decision_escalated_to_human']);
  const DEEPLINK_STORAGE_KEY = 'agent-hub-deeplink';
  const DEEPLINK_CHANNEL_NAME = 'agent-hub-deeplink';
  const KPI_STORAGE_KEY = 'agent-hub-kpi-collapsed';
  const AUTO_COLLAPSE_EMPTY_KEY = 'agent-hub.autoCollapseEmpty.v2';
  const ONBOARDING_PROMPT = '请以审阅席身份读取 hub-architect 技能：先向我确认目标、目标仓库、基准分支与验收标准，再创建需求单并写出蓝图（目标、架构约束、可检查的验收准则）；锁定蓝图后拆 WBS、建工作包并进入调度。每一步先给我确认清单。';

  const EVENT_META = {
    initiative_created: ['需求单已创建', 'neutral'],
    blueprint_updated: ['蓝图已修订', 'info'],
    blueprint_locked: ['蓝图已锁定', 'info'],
    work_package_created: ['工作包已创建', 'neutral'],
    work_package_state_changed: ['工作包状态变更', 'neutral'],
    work_package_claimed: ['工作包已认领', 'info'],
    submission_received: ['收到交工单', 'info'],
    gate_failed: ['机械门禁失败', 'danger'],
    gate_passed: ['机械门禁通过', 'ok'],
    review_rejected: ['审阅打回', 'danger'],
    review_approved: ['审阅通过', 'ok'],
    merge_conflict: ['合入冲突', 'danger'],
    merge_succeeded: ['合入成功', 'ok'],
    handoff_saved: ['已保存接力单', 'warn'],
    decision_created: ['裁决单已创建', 'warn'],
    decision_resolved: ['人工批示', 'accent'],
    decision_escalated_to_human: ['审阅席升级给主人拍板', 'warn'],
    session_registered: ['会话已登记', 'neutral'],
    session_rotated: ['会话已轮转', 'info'],
    work_package_paused: ['工作包已暂停', 'warn'],
    work_package_resumed: ['工作包已恢复', 'info'],
    initiative_paused: ['需求单已急停', 'warn'],
    initiative_resumed: ['需求单已恢复', 'info'],
    initiative_completed: ['需求单已收口', 'ok'],
    initiative_cancelled: ['需求单已取消', 'danger'],
    initiative_concurrency_updated: ['并发上限已调整', 'info'],
    initiative_routing_updated: ['编队路由已更新', 'info'],
  };

  const PAYLOAD_LABELS = {
    summary: '摘要',
    description: '描述',
    title: '标题',
    code: '编码',
    kind: '红线类型',
    status: '状态',
    action: '批复动作',
    decision_id: '裁决单 ID',
    decision_code: '裁决单编码',
    review_round: '推进轮',
    next_round: '下一轮推进轮',
    max_review_rounds: '审阅轮上限',
    failures: '连续失败',
    max_gate_retries: '门禁重试上限',
    conflict_retries: '冲突重试',
    max_conflict_retries: '冲突重试上限',
    detail: '详情',
    comment: '批示 / 意见',
    held_for_high_risk: '高风险待放行',
    version: '平台版本 / 版本号',
    via_decision: '经由裁决单',
    seq: '序号',
    harness: '执行端',
    seat: '席位',
    token_used: 'Token 用量',
    reason: '原因',
    handoff_id: '接力单 ID',
    handoff_version: '接力单版本',
    source_session_id: '来源会话',
    active_slots: '占用槽位',
    max_concurrency: '并发上限',
    depends_on: '前置依赖',
    verify_cmd: '验收命令',
    is_high_risk: '高风险',
    blueprints: '蓝图',
  };

  const REASON_LABELS = {
    blueprint_locked: '蓝图锁定后进入调度',
    initiative_cancelled: '需求单已取消',
    explicit_rotation: '手动轮转',
    handoff_saved: '保存接力单后轮转',
    schedule_retry: '退回重试',
    gate_passed: '门禁通过',
    review_approved: '审阅通过',
    conflict_retry: '冲突后重试',
  };

  const ACTIVE_DELIVERY = new Set(['IN_DEV', 'GATE_CHECKING', 'IN_REVIEW', 'MERGING']);

  // 需求单范围（WP-UX-02）：进行中 = ACTIVE + PAUSED，已结束 = COMPLETED + CANCELLED；未知状态只出现在「全部」。
  const ACTIVE_INITIATIVE_STATUSES = new Set(['ACTIVE', 'PAUSED']);
  const CLOSED_INITIATIVE_STATUSES = new Set(['COMPLETED', 'CANCELLED']);
  const INITIATIVE_SCOPES = [
    { key: 'active', label: '进行中' },
    { key: 'closed', label: '已结束' },
    { key: 'all', label: '全部' },
  ];
  const INITIATIVE_ORDER = ['ACTIVE', 'PAUSED', 'COMPLETED', 'CANCELLED'];
  const VIEW_MODES = [
    { key: 'board', label: '看板' },
    { key: 'list', label: '列表' },
  ];
  const COMPLETED_PREVIEW_LIMIT = 5;
  const COLLAPSED_COLUMN_WIDTH = '46px';

  // 四端桥接徽标（WP-V06-06）：/api/status 的 sse_subscribers_by_client 分端计数。
  const BRIDGE_ENDS = [
    { client: 'dsh_bridge', short: 'DSH', seat: 'dsh_desktop' },
    { client: 'pi_bridge', short: 'Pi', seat: 'pi_agent' },
    { client: 'codex_bridge', short: 'Codex', seat: 'codex_cli' },
    { client: 'claude_bridge', short: 'Claude', seat: 'claude_code' },
  ];
  const SIDEBAR_COLLAPSED_KEY = 'agent-hub-sidebar-collapsed';
  // 回到窗口时的兜底刷新最小间隔：SSE 漏事件或休眠后徽标可能过期，但不连刷。
  const FOCUS_REFRESH_MIN_INTERVAL = 10000;
  // SSE 断线超过阈值后显示全局「数据可能过期」横幅，并以低频轮询兜底，直到事件流恢复。
  const SSE_STALE_THRESHOLD_MS = 15000;
  const SSE_STALE_POLL_INTERVAL_MS = 15000;
  const WORK_PACKAGE_PAUSE_UNDO_MS = 5000;
  const TIMELINE_TEXT_LIMIT = 1200;
  const TIMELINE_OPEN_EVENT_TYPES = new Set([
    'gate_failed',
    'review_rejected',
    'merge_conflict',
    'initiative_cancelled',
    'execution_anomaly',
  ]);

  const ICONS = {
    close: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" aria-hidden="true"><path d="M6 6l12 12M18 6 6 18"/></svg>',
    copy: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V6a1 1 0 0 1 1-1h9"/></svg>',
    chevronDown: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m6 9 6 6 6-6"/></svg>',
    warning: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 3 2.8 20h18.4L12 3Z"/><path d="M12 9v5"/><circle cx="12" cy="17" r=".8" fill="currentColor" stroke="none"/></svg>',
    check: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m5 12 4.5 4.5L19 6.5"/></svg>',
    play: '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M8 5v14l11-7L8 5Z"/></svg>',
    pause: '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M7 5h3.5v14H7zM13.5 5H17v14h-3.5z"/></svg>',
    edit: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M4 20h4l10.5-10.5a2.1 2.1 0 0 0-3-3L5 17v3Z"/><path d="m14 7 3 3"/></svg>',
    lock: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="5" y="11" width="14" height="9" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/></svg>',
    sun: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="4"/><path d="M12 2.5v2M12 19.5v2M4.6 4.6 6 6M18 18l1.4 1.4M2.5 12h2M19.5 12h2M4.6 19.4 6 18M18 6l1.4-1.4"/></svg>',
    moon: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M20.5 14.2A8.5 8.5 0 0 1 9.8 3.5a8.5 8.5 0 1 0 10.7 10.7Z"/></svg>',
    more: '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><circle cx="6" cy="12" r="1.6"/><circle cx="12" cy="12" r="1.6"/><circle cx="18" cy="12" r="1.6"/></svg>',
    refresh: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M20 11a8 8 0 0 0-14.48-4.58"/><path d="M4.5 4.5v4h4"/><path d="M4 13a8 8 0 0 0 14.48 4.58"/><path d="M19.5 19.5v-4h-4"/></svg>',
    doc: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8Z"/><path d="M14 3v5h5"/><path d="M9 13h6M9 17h4"/></svg>',
    folder: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z"/></svg>',
    branch: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="6" cy="6" r="2.2"/><circle cx="18" cy="6" r="2.2"/><circle cx="6" cy="18" r="2.2"/><path d="M6 8.2v7.6M18 8.2c0 4-4 5.8-12 5.8"/></svg>',
    code: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m8 9-4 3 4 3M16 9l4 3-4 3M13.5 6l-3 12"/></svg>',
    layers: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m12 4 8 4.5-8 4.5-8-4.5L12 4Z"/><path d="m4 13 8 4.5 8-4.5"/></svg>',
  };

  const state = {
    status: null,
    initiatives: [],
    initiativeDetails: {},
    initiativeDetailsLoading: {},
    packages: [],
    decisions: [],
    filter: null,
    initiativeScope: 'active',
    initiativeSearch: '',
    sidebarCollapsed: false,
    sidebarMobileOpen: false,
    viewMode: 'board',
    viewAutoHint: '',
    groupExpanded: {},
    completedExpanded: false,
    collapsedColumns: new Set(),
    expandedColumns: new Set(),
    autoCollapseEmpty: false,
    usagePanelOpen: false,
    initiativeMoreOpen: false,
    selectedPackageId: null,
    selectedInitiativeDetailId: null,
    blueprintRawMode: false,
    detail: null,
    booted: false,
    lastLoadedAt: 0,
    inboxExpanded: false,
    architectInboxExpanded: false,
    ownerTakeover: new Set(),
    activeDecisionId: null,
    usage: {},
    usageErrors: {},
    usageSyncBusy: {},
    detailTab: 'overview',
    kpiCollapsed: false,
    pendingDeepLink: null,
    deliverySeats: null,
  };

  const onboarding = {
    loading: false,
    loaded: false,
    error: null,
    status: null,
  };

  let refreshSeq = 0;
  let detailSeq = 0;
  let modalSeq = 0;
  let eventRefreshTimer = null;
  let pendingSseEvents = [];
  let pendingSseFull = false;
  let lastPanelLink = { path: '', at: 0 };
  let deepLinkChannel = null;
  let lastAutoRefreshAt = 0;
  let staleTickTimer = null;
  let lastStalePollAt = 0;

  const sse = {
    initialized: false,
    openedOnce: false,
    cursor: 0,
    source: null,
    timer: null,
    attempt: 0,
    kind: 'connecting',
    lostSince: 0,
  };

  /* ------------------------------------------------------------------ */
  /* 基础工具                                                            */
  /* ------------------------------------------------------------------ */

  const $ = (selector, root = document) => root.querySelector(selector);

  function esc(value) {
    return String(value ?? '').replace(/[&<>"']/g, (ch) => {
      switch (ch) {
        case '&':
          return '&amp;';
        case '<':
          return '&lt;';
        case '>':
          return '&gt;';
        case '"':
          return '&quot;';
        default:
          return '&#39;';
      }
    });
  }

  function hasText(value) {
    return typeof value === 'string' && value.trim() !== '';
  }

  // 零外部依赖、严格先转义防 XSS 的 Markdown 渲染器（支持标题、嵌套列表、表格、引用、行内代码/代码块、粗斜体与安全链接）。
  function renderInlineMarkdown(raw) {
    const codeSlots = [];
    let text = esc(raw).replace(/`([^`\n]+)`/g, (_m, code) => {
      const idx = codeSlots.push(`<code class="md-inline-code">${code}</code>`) - 1;
      return `\u0000CODE${idx}\u0000`;
    });
    text = text.replace(/\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)/g, (_m, label, url) => `<a class="md-link" href="${url}" target="_blank" rel="noopener noreferrer">${label}</a>`);
    text = text.replace(/\*\*([^*\n]+?)\*\*/g, '<strong>$1</strong>');
    text = text.replace(/__([^_\n]+?)__/g, '<strong>$1</strong>');
    text = text.replace(/(^|[\s(（【])\*([^*\n]+?)\*(?=[\s).,，。；：！？】]|$)/g, '$1<em>$2</em>');
    return text.replace(/\u0000CODE(\d+)\u0000/g, (_m, idx) => codeSlots[Number(idx)] || '');
  }

  function renderMarkdown(source) {
    if (!hasText(source)) return '';
    const normalized = String(source).replace(/\r\n?/g, '\n');
    const fences = [];
    const prepared = normalized.replace(/```([A-Za-z0-9_+-]*)\n([\s\S]*?)```/g, (_m, lang, body) => {
      const idx = fences.push({ lang: String(lang || '').trim(), body: String(body || '').replace(/\n$/, '') }) - 1;
      return `\n\u0000FENCE${idx}\u0000\n`;
    });
    const lines = prepared.split('\n');
    const out = [];
    let i = 0;

    function isTableSep(line) {
      return /^\s*\|?(\s*:?-{3,}:?\s*\|)+\s*:?-{3,}:?\s*\|?\s*$/.test(line);
    }
    function splitTableCells(line) {
      const trimmed = line.trim().replace(/^\|/, '').replace(/\|$/, '');
      return trimmed.split('|').map((cell) => cell.trim());
    }
    function matchListLine(line) {
      const ol = line.match(/^(\s*)(\d+)\.\s+(.*)$/);
      if (ol) return { indent: ol[1].replace(/\t/g, '  ').length, type: 'ol', text: ol[3] };
      const ul = line.match(/^(\s*)[-*+]\s+(.*)$/);
      if (ul) return { indent: ul[1].replace(/\t/g, '  ').length, type: 'ul', text: ul[2] };
      return null;
    }

    while (i < lines.length) {
      const line = lines[i];
      const trimmed = line.trim();
      if (!trimmed) {
        i += 1;
        continue;
      }
      const fenceMatch = trimmed.match(/^\u0000FENCE(\d+)\u0000$/);
      if (fenceMatch) {
        const block = fences[Number(fenceMatch[1])];
        const langAttr = block && block.lang ? ` data-lang="${esc(block.lang)}"` : '';
        out.push(`<pre class="md-code-block"${langAttr}><code>${esc(block ? block.body : '')}</code></pre>`);
        i += 1;
        continue;
      }
      const heading = trimmed.match(/^(#{1,4})\s+(.+)$/);
      if (heading) {
        const level = heading[1].length;
        out.push(`<h${level + 2} class="md-h md-h${level}">${renderInlineMarkdown(heading[2])}</h${level + 2}>`);
        i += 1;
        continue;
      }
      if (/^([-*_]){3,}$/.test(trimmed)) {
        out.push('<hr class="md-hr">');
        i += 1;
        continue;
      }
      if (trimmed.startsWith('>')) {
        const quoteLines = [];
        while (i < lines.length && lines[i].trim().startsWith('>')) {
          quoteLines.push(lines[i].trim().replace(/^>\s?/, ''));
          i += 1;
        }
        out.push(`<blockquote class="md-quote">${quoteLines.map(renderInlineMarkdown).join('<br>')}</blockquote>`);
        continue;
      }
      if (trimmed.includes('|') && i + 1 < lines.length && isTableSep(lines[i + 1])) {
        const headers = splitTableCells(line);
        i += 2;
        const rows = [];
        while (i < lines.length && lines[i].trim() && lines[i].includes('|')) {
          rows.push(splitTableCells(lines[i]));
          i += 1;
        }
        out.push(`<div class="md-table-wrap"><table class="md-table"><thead><tr>${headers.map((h) => `<th>${renderInlineMarkdown(h)}</th>`).join('')}</tr></thead><tbody>${rows.map((r) => `<tr>${headers.map((_h, idx) => `<td>${renderInlineMarkdown(r[idx] || '')}</td>`).join('')}</tr>`).join('')}</tbody></table></div>`);
        continue;
      }
      const firstList = matchListLine(line);
      if (firstList) {
        const rootType = firstList.type;
        const rootIndent = firstList.indent;
        const items = [];
        while (i < lines.length) {
          const cur = lines[i];
          if (!cur.trim()) {
            if (i + 1 < lines.length && matchListLine(lines[i + 1])) {
              i += 1;
              continue;
            }
            break;
          }
          const m = matchListLine(cur);
          if (m) {
            if (m.indent > rootIndent && items.length) {
              items[items.length - 1].sub.push(m);
            } else if (m.type === rootType || m.indent <= rootIndent) {
              if (m.type !== rootType && m.indent <= rootIndent) break;
              items.push({ text: m.text, sub: [] });
            }
            i += 1;
          } else if (items.length && /^\s{2,}\S/.test(cur)) {
            if (items[items.length - 1].sub.length) {
              items[items.length - 1].sub[items[items.length - 1].sub.length - 1].text += ` ${cur.trim()}`;
            } else {
              items[items.length - 1].text += ` ${cur.trim()}`;
            }
            i += 1;
          } else {
            break;
          }
        }
        const itemsHtml = items.map((item) => {
          let subHtml = '';
          if (item.sub.length) {
            const subTag = item.sub[0].type;
            subHtml = `<${subTag} class="md-list md-list--sub">${item.sub.map((s) => `<li>${renderInlineMarkdown(s.text)}</li>`).join('')}</${subTag}>`;
          }
          return `<li>${renderInlineMarkdown(item.text)}${subHtml}</li>`;
        }).join('');
        out.push(`<${rootType} class="md-list">${itemsHtml}</${rootType}>`);
        continue;
      }
      const paraLines = [];
      while (i < lines.length) {
        const cur = lines[i];
        const t = cur.trim();
        if (!t || /^\u0000FENCE\d+\u0000$/.test(t) || /^(#{1,4})\s+/.test(t) || /^([-*_]){3,}$/.test(t) || t.startsWith('>') || matchListLine(cur)) {
          break;
        }
        if (t.includes('|') && i + 1 < lines.length && isTableSep(lines[i + 1])) break;
        paraLines.push(t);
        i += 1;
      }
      if (paraLines.length) {
        out.push(`<p class="md-p">${paraLines.map(renderInlineMarkdown).join('<br>')}</p>`);
      } else {
        i += 1;
      }
    }
    return `<div class="md-prose">${out.join('')}</div>`;
  }

  const numberFormat = new Intl.NumberFormat('zh-CN');

  function formatNumber(value) {
    const number = Number(value);
    return Number.isFinite(number) ? numberFormat.format(number) : '0';
  }

  function pad2(value) {
    return String(value).padStart(2, '0');
  }

  function formatTime(value, compact = false) {
    const millis = Number(value);
    if (!Number.isFinite(millis) || millis <= 0) return '—';
    const date = new Date(millis);
    if (Number.isNaN(date.getTime())) return '—';
    const datePart = `${date.getFullYear()}-${pad2(date.getMonth() + 1)}-${pad2(date.getDate())}`;
    const timePart = `${pad2(date.getHours())}:${pad2(date.getMinutes())}`;
    return compact ? `${datePart.slice(5)} ${timePart}` : `${datePart} ${timePart}:${pad2(date.getSeconds())}`;
  }

  function formatClock(value) {
    const date = new Date(Number(value));
    if (Number.isNaN(date.getTime())) return '—';
    return `${pad2(date.getHours())}:${pad2(date.getMinutes())}:${pad2(date.getSeconds())}`;
  }

  function compactTimeParts(value) {
    const text = formatTime(value, true);
    if (!text || text === '—') return { date: '—', time: '' };
    const [date, time = ''] = text.split(' ');
    return { date, time };
  }

  function isMobileSidebar() {
    return typeof window.matchMedia === 'function' && window.matchMedia('(max-width: 959px)').matches;
  }

  function isoTime(value) {
    const date = new Date(Number(value));
    return Number.isNaN(date.getTime()) ? '' : date.toISOString();
  }

  function shortenMiddle(value, max = 28) {
    const text = String(value ?? '');
    if (text.length <= max) return text;
    const left = Math.ceil((max - 1) / 2);
    const right = Math.floor((max - 1) / 2);
    return `${text.slice(0, left)}…${text.slice(-right)}`;
  }

  function errorMessage(error) {
    if (!error) return '未知错误';
    if (typeof error === 'string') return error;
    return error.message || String(error);
  }

  // 毫秒数转成人能读的时长，例如 20314106 毫秒 → 约 5 小时 38 分钟。
  function formatHumanDuration(milliseconds) {
    const ms = Number(milliseconds);
    if (!Number.isFinite(ms) || ms < 0) return '—';
    if (ms < 1000) return `${Math.round(ms)} 毫秒`;
    const totalSeconds = Math.round(ms / 1000);
    const days = Math.floor(totalSeconds / 86400);
    const hours = Math.floor((totalSeconds % 86400) / 3600);
    const minutes = Math.floor((totalSeconds % 3600) / 60);
    const seconds = totalSeconds % 60;
    const parts = [];
    if (days) parts.push(`${days} 天`);
    if (hours) parts.push(`${hours} 小时`);
    if (minutes) parts.push(`${minutes} 分钟`);
    if (!parts.length) parts.push(`${seconds} 秒`);
    else if (!days && !hours && !minutes) parts.push(`${seconds} 秒`);
    else if (seconds && !days && !hours) parts.push(`${seconds} 秒`);
    return `约 ${parts.join(' ')}`;
  }

  // 人话视图里把「已连续 20314106 毫秒无心跳进展」这类原始毫秒换成可读时长；原始值留进技术信息。
  function humanizeDurations(value) {
    return String(value ?? '').replace(/(\d[\d,]*)\s*(?:毫秒|ms\b)/g, (match, digits) => {
      const ms = Number(String(digits).replace(/,/g, ''));
      if (!Number.isFinite(ms) || ms < 1000) return match;
      return formatHumanDuration(ms);
    });
  }

  function clipText(value, max = 64) {
    const text = String(value ?? '').replace(/\s+/g, ' ').trim();
    if (text.length <= max) return text;
    return `${text.slice(0, Math.max(0, max - 1))}…`;
  }

  /* ------------------------------------------------------------------ */
  /* SSE 局部更新：记录并恢复焦点与文本划选                              */
  /* ------------------------------------------------------------------ */

  function cssEscape(value) {
    const text = String(value ?? '');
    if (typeof CSS !== 'undefined' && CSS && typeof CSS.escape === 'function') return CSS.escape(text);
    return text.replace(/["\\]/g, '\\$&');
  }

  function elementPathSelector(node) {
    if (!(node instanceof Element)) return '';
    const parts = [];
    let current = node;
    while (current && current !== document.body) {
      if (current.id) {
        parts.unshift(`#${cssEscape(current.id)}`);
        return parts.join(' > ');
      }
      const parent = current.parentElement;
      if (!parent) return '';
      parts.unshift(`${current.tagName.toLowerCase()}:nth-child(${Array.from(parent.children).indexOf(current) + 1})`);
      current = parent;
    }
    if (current === document.body) parts.unshift('body');
    return parts.join(' > ');
  }

  function elementSelectors(node) {
    const selectors = [];
    if (!(node instanceof Element)) return selectors;
    if (node.id) selectors.push(`#${cssEscape(node.id)}`);
    const path = elementPathSelector(node);
    if (path) selectors.push(path);
    const dataAction = node.getAttribute('data-action');
    if (dataAction) {
      const dataset = node.dataset || {};
      let selector = `[data-action="${cssEscape(dataAction)}"]`;
      for (const key of ['packageId', 'decisionId', 'resolution', 'initiativeId', 'scope', 'view', 'column', 'tab', 'sessionSeq', 'field', 'bridgeEnd', 'panelBridge', 'resolvedFilter', 'harnessAction']) {
        if (dataset[key] === undefined || dataset[key] === '') continue;
        const attr = `data-${key.replace(/[A-Z]/g, (ch) => `-${ch.toLowerCase()}`)}`;
        selector += `[${attr}="${cssEscape(dataset[key])}"]`;
      }
      selectors.push(selector);
    }
    return selectors;
  }

  function locateElementBySelectors(selectors, tagName) {
    for (const selector of selectors || []) {
      let node = null;
      try {
        node = document.querySelector(selector);
      } catch (error) {
        node = null;
      }
      if (node && (!tagName || node.tagName === tagName)) return node;
    }
    return null;
  }

  function textNodeAnchor(node, offset) {
    if (!node) return null;
    if (node.nodeType === Node.TEXT_NODE) {
      const parent = node.parentElement;
      if (!parent) return null;
      const childIndex = Array.prototype.indexOf.call(parent.childNodes, node);
      return { selectors: elementSelectors(parent), childIndex, offset, kind: 'text' };
    }
    if (node.nodeType === Node.ELEMENT_NODE) {
      return { selectors: elementSelectors(node), childIndex: offset, offset, kind: 'child' };
    }
    return null;
  }

  function locateTextAnchor(anchor) {
    if (!anchor) return null;
    for (const selector of anchor.selectors || []) {
      let parent = null;
      try {
        parent = document.querySelector(selector);
      } catch (error) {
        parent = null;
      }
      if (!parent) continue;
      if (anchor.kind === 'text') {
        const child = parent.childNodes[anchor.childIndex];
        if (child && child.nodeType === Node.TEXT_NODE && child.length >= anchor.offset) {
          return { node: child, offset: anchor.offset };
        }
      } else if (parent.childNodes.length >= anchor.childIndex) {
        return { node: parent, offset: Math.min(anchor.childIndex, parent.childNodes.length) };
      }
    }
    return null;
  }

  function captureInteractionState() {
    const snapshot = { active: null, selection: null };
    const active = document.activeElement;
    if (active instanceof Element && active !== document.body && active !== document.documentElement) {
      const info = { selectors: elementSelectors(active), tag: active.tagName };
      if (typeof active.selectionStart === 'number' && typeof active.selectionEnd === 'number') {
        info.selectionStart = active.selectionStart;
        info.selectionEnd = active.selectionEnd;
        info.selectionDirection = active.selectionDirection || 'none';
      }
      snapshot.active = info;
    }
    const selection = typeof window.getSelection === 'function' ? window.getSelection() : null;
    if (selection && selection.rangeCount > 0 && !selection.isCollapsed) {
      const range = selection.getRangeAt(0);
      const anchor = textNodeAnchor(range.startContainer, range.startOffset);
      const focus = textNodeAnchor(range.endContainer, range.endOffset);
      if (anchor && focus) snapshot.selection = { anchor, focus };
    }
    return snapshot;
  }

  function restoreInteractionState(snapshot) {
    if (!snapshot) return;
    if (snapshot.active) {
      const target = locateElementBySelectors(snapshot.active.selectors, snapshot.active.tag);
      if (target) {
        if (document.activeElement !== target && typeof target.focus === 'function') {
          try {
            target.focus({ preventScroll: true });
          } catch (error) {
            try {
              target.focus();
            } catch (innerError) {
              /* ignore focus errors */
            }
          }
        }
        if (typeof snapshot.active.selectionStart === 'number' && typeof target.setSelectionRange === 'function') {
          try {
            target.setSelectionRange(
              snapshot.active.selectionStart,
              snapshot.active.selectionEnd,
              snapshot.active.selectionDirection || 'none',
            );
          } catch (error) {
            /* ignore selection range errors */
          }
        }
      }
    }
    if (snapshot.selection) {
      const anchor = locateTextAnchor(snapshot.selection.anchor);
      const focus = locateTextAnchor(snapshot.selection.focus);
      const selection = typeof window.getSelection === 'function' ? window.getSelection() : null;
      if (anchor && focus && selection) {
        try {
          if (typeof selection.setBaseAndExtent === 'function') {
            selection.setBaseAndExtent(anchor.node, anchor.offset, focus.node, focus.offset);
          } else if (typeof document.createRange === 'function') {
            const range = document.createRange();
            range.setStart(anchor.node, anchor.offset);
            range.setEnd(focus.node, focus.offset);
            selection.removeAllRanges();
            selection.addRange(range);
          }
        } catch (error) {
          /* the DOM shape changed; leave the selection untouched */
        }
      }
    }
  }

  function withPreservedInteraction(task) {
    const snapshot = captureInteractionState();
    try {
      return task();
    } finally {
      restoreInteractionState(snapshot);
    }
  }

  function setInnerHtmlIfChanged(node, html) {
    if (!node) return false;
    const value = String(html ?? '');
    if (node.__ahRenderHtml === value) return false;
    withPreservedInteraction(() => {
      node.innerHTML = value;
    });
    node.__ahRenderHtml = value;
    return true;
  }

  /* ------------------------------------------------------------------ */
  /* 双席 Token 账本（累计消耗 ≠ 当前上下文水位）                         */
  /* ------------------------------------------------------------------ */

  function formatTokenCompact(value) {
    const n = Math.max(0, Number(value) || 0);
    if (n >= 1e9) return `${(n / 1e9).toFixed(2)}B`;
    if (n >= 1e6) return `${(n / 1e6).toFixed(2)}M`;
    if (n >= 1e3) return `${(n / 1e3).toFixed(1)}K`;
    return formatNumber(n);
  }

  function usageOfInitiative(initiativeId) {
    return state.usage && state.usage[initiativeId] ? state.usage[initiativeId] : null;
  }

  const EMPTY_USAGE_SUMMARY = {
    input_tokens: 0,
    output_tokens: 0,
    cache_read_tokens: 0,
    cache_write_tokens: 0,
    total_tokens: 0,
    cache_hit_rate: 0,
    context_peak_tokens: 0,
    turns_count: 0,
    entries: 0,
  };

  function usageSeatSummary(usage, seat) {
    const bySeat = usage && usage.by_seat && typeof usage.by_seat === 'object' ? usage.by_seat : null;
    const entry = bySeat && bySeat[seat] ? bySeat[seat] : null;
    return entry || EMPTY_USAGE_SUMMARY;
  }

  function usageForPackage(usage, packageId) {
    const list = usage && Array.isArray(usage.by_work_package) ? usage.by_work_package : [];
    return list.find((item) => Number(item.work_package_id) === Number(packageId)) || null;
  }

  function formatCacheRate(summary) {
    if (!summary || Number(summary.entries) <= 0) return '—';
    const rate = Number(summary.cache_hit_rate);
    if (!Number.isFinite(rate)) return '—';
    return `${(rate * 100).toFixed(1)}%`;
  }

  function repoShortName(repoPath) {
    const raw = String(repoPath || '').trim().replace(/[\\/]+$/, '');
    if (!raw) return '—';
    const parts = raw.split(/[\\/]/).filter(Boolean);
    return parts.length ? parts[parts.length - 1] : raw;
  }

  function usageBucketsText(summary) {
    const s = summary || EMPTY_USAGE_SUMMARY;
    return `输入 ${formatNumber(s.input_tokens || 0)} · 输出 ${formatNumber(s.output_tokens || 0)} · 缓存读 ${formatNumber(s.cache_read_tokens || 0)} · 缓存写 ${formatNumber(s.cache_write_tokens || 0)}`;
  }

  async function loadAllUsage(initiatives) {
    const nextUsage = {};
    const nextErrors = {};
    const ids = (Array.isArray(initiatives) ? initiatives : [])
      .map((item) => Number(item && item.id))
      .filter((id) => Number.isFinite(id) && id > 0);
    await Promise.all(ids.map(async (id) => {
      try {
        nextUsage[id] = await api(`/api/initiatives/${encodeURIComponent(String(id))}/usage`);
      } catch (error) {
        nextErrors[id] = errorMessage(error);
      }
    }));
    return { usage: nextUsage, errors: nextErrors };
  }

  async function refreshUsage(initiativeId) {
    const id = Number(initiativeId);
    if (!Number.isFinite(id) || id <= 0) return null;
    try {
      const usage = await api(`/api/initiatives/${encodeURIComponent(String(id))}/usage`);
      state.usage[id] = usage;
      delete state.usageErrors[id];
      return usage;
    } catch (error) {
      state.usageErrors[id] = errorMessage(error);
      return null;
    }
  }

  function findInitiative(id) {
    const base = state.initiatives.find((item) => item.id === id) || null;
    if (!base) return null;
    const cached = state.initiativeDetails[id];
    if (cached && cached.blueprint_version === base.blueprint_version && cached.blueprint_markdown !== undefined) {
      return { ...base, blueprint_markdown: cached.blueprint_markdown };
    }
    return base;
  }

  async function ensureInitiativeDetail(initiativeId, { force = false } = {}) {
    const id = Number(initiativeId);
    if (!Number.isFinite(id) || id <= 0) return null;
    const base = state.initiatives.find((item) => item.id === id);
    const cached = state.initiativeDetails[id];
    if (!force && cached && (!base || cached.blueprint_version === base.blueprint_version) && cached.blueprint_markdown !== undefined) {
      return cached;
    }
    if (state.initiativeDetailsLoading[id]) return state.initiativeDetailsLoading[id];
    const pending = api(`/api/initiatives/${encodeURIComponent(String(id))}`)
      .then((detail) => {
        if (detail && typeof detail === 'object') {
          state.initiativeDetails[id] = detail;
        }
        return detail;
      })
      .catch(() => null)
      .finally(() => {
        delete state.initiativeDetailsLoading[id];
        if (state.selectedInitiativeDetailId === id || (state.selectedPackageId !== null && (findPackage(state.selectedPackageId)?.initiative_id === id))) {
          renderDrawer();
        }
      });
    state.initiativeDetailsLoading[id] = pending;
    return pending;
  }

  function findPackage(id) {
    return state.packages.find((item) => item.id === id) || null;
  }

  function findDecision(id) {
    return state.decisions.find((item) => item.id === id) || null;
  }

  function initiativeCode(id) {
    const initiative = findInitiative(id);
    return initiative ? initiative.code : `#${id}`;
  }

  function initiativeMainMergeStatus(initiative) {
    if (initiative && initiative.main_merge_status === 'merged') return 'merged';
    if (initiative && initiative.main_merge_status === 'pending') return 'pending';
    if (initiative && initiative.status === 'COMPLETED' && hasText(initiative.base_branch) && initiative.base_branch === initiative.integration_branch) {
      return 'merged';
    }
    return 'unknown';
  }

  function initiativeStatusLabel(statusOrInitiative) {
    if (statusOrInitiative && typeof statusOrInitiative === 'object') {
      if (statusOrInitiative.status === 'COMPLETED') {
        const merge = initiativeMainMergeStatus(statusOrInitiative);
        if (merge === 'merged') return MERGE_STATE_LABELS.main;
        if (merge === 'pending') return MERGE_STATE_LABELS.pending;
        return MERGE_STATE_LABELS.closed;
      }
      return INITIATIVE_STATUS[statusOrInitiative.status] || statusOrInitiative.status || '未知';
    }
    return INITIATIVE_STATUS[statusOrInitiative] || statusOrInitiative || '未知';
  }

  function initiativeStatusBadge(initiative) {
    if (initiative && initiative.status === 'COMPLETED') {
      const merge = initiativeMainMergeStatus(initiative);
      if (merge === 'merged') {
        return `<span class="badge badge--ok" data-initiative-status="COMPLETED" data-main-merge="merged" title="集成分支 ${esc(initiative.integration_branch)} 已合入主干（${esc(initiative.base_branch)}）">已合入主干</span>`;
      }
      if (merge === 'pending') {
        return `<span class="badge badge--warn" data-initiative-status="COMPLETED" data-main-merge="pending" title="集成分支 ${esc(initiative.integration_branch)} 仍有提交未合入主干（${esc(initiative.base_branch)}），请本地验收后手动合入">已收口 · 待合入主干</span>`;
      }
      return `<span class="badge badge--info" data-initiative-status="COMPLETED" data-main-merge="unknown" title="需求单已收口（未检测到本地分支状态，可能已清理或仓库不可访问）">已收口</span>`;
    }
    return tokenPill(initiative ? initiative.status : '');
  }

  function seatLabel(seat) {
    return SEAT_LABELS[seat] || seat || '席位';
  }

  function actorLabel(actor) {
    return ACTOR_LABELS[actor] || actor || '未知来源';
  }

  function statusPill(status) {
    const label = STATUS[status] || status;
    return `<span class="status-pill status-pill--${esc(String(status).toLowerCase())}" data-status="${esc(status)}" title="${esc(label)}">${esc(label)}</span>`;
  }

  function tokenPill(value) {
    const text = String(value ?? '');
    if (Object.prototype.hasOwnProperty.call(STATUS, text)) return statusPill(text);
    if (Object.prototype.hasOwnProperty.call(INITIATIVE_STATUS, text)) {
      const tone = { ACTIVE: 'badge--ok', PAUSED: 'badge--warn', COMPLETED: 'badge--info', CANCELLED: '' }[text] || '';
      return `<span class="badge ${tone}" data-initiative-status="${esc(text)}">${esc(INITIATIVE_STATUS[text])}</span>`;
    }
    if (Object.prototype.hasOwnProperty.call(SESSION_STATUS, text)) {
      return `<span class="status-pill status-pill--session-${esc(text.toLowerCase())}" data-session-status="${esc(text)}">${esc(SESSION_STATUS[text])}</span>`;
    }
    if (text === 'OPEN') return '<span class="badge badge--warn" data-decision-status="OPEN">待裁决</span>';
    if (text === 'RESOLVED') return '<span class="badge badge--ok" data-decision-status="RESOLVED">已批复</span>';
    return `<span class="chip">${esc(text)}</span>`;
  }

  // Token 水位三段预警：75% 琥珀 / 95% 橙红 / 100% 轮转徽标。
  function tokenLevel(used) {
    const ratio = TOKEN_THRESHOLD > 0 ? Math.max(0, Number(used) || 0) / TOKEN_THRESHOLD : 0;
    if (ratio >= 1) return 'rotate';
    if (ratio >= 0.95) return 'critical';
    if (ratio >= 0.75) return 'warn';
    return 'normal';
  }

  const TOKEN_LEVEL_LABELS = {
    warn: '临近轮转',
    critical: '即将轮转',
    rotate: '应轮转',
  };

  function activeDelivery(status) {
    return ACTIVE_DELIVERY.has(status);
  }

  // 与后端 Hub::occupies_delivery_slot 同一口径：在途、待裁决/暂停但阻塞前仍占槽。
  function occupiesDeliverySlot(pkg) {
    if (activeDelivery(pkg.status)) return true;
    if (pkg.status === 'BLOCKED_ON_HUMAN') return activeDelivery(pkg.blocked_from);
    if (pkg.status === 'PAUSED') {
      if (activeDelivery(pkg.paused_from)) return true;
      if (pkg.paused_from === 'BLOCKED_ON_HUMAN') return activeDelivery(pkg.blocked_from);
    }
    return false;
  }

  /* ------------------------------------------------------------------ */
  /* API 与 SSE                                                          */
  /* ------------------------------------------------------------------ */

  async function api(path, options = {}) {
    let response;
    try {
      response = await fetch(path, {
        method: options.method || 'GET',
        headers: options.body !== undefined ? { 'Content-Type': 'application/json' } : undefined,
        body: options.body !== undefined ? JSON.stringify(options.body) : undefined,
        cache: 'no-store',
      });
    } catch (error) {
      throw new Error('无法连接 Agent Hub，请确认服务仍在运行。');
    }
    let text = '';
    try {
      text = await response.text();
    } catch (error) {
      throw new Error('读取响应失败，请重试。');
    }
    let data = null;
    if (text) {
      try {
        data = JSON.parse(text);
      } catch (error) {
        data = null;
      }
    }
    if (!response.ok) {
      const detail = data && data.error && data.error.message ? data.error.message : `请求失败（HTTP ${response.status}）`;
      const failure = new Error(detail);
      failure.status = response.status;
      failure.code = data && data.error ? data.error.code : '';
      throw failure;
    }
    return data;
  }

  function setConnection(kind, label) {
    const wasLive = sse.kind === 'live';
    sse.kind = kind;
    if (kind === 'live') {
      sse.lostSince = 0;
    } else if (wasLive || !sse.lostSince) {
      sse.lostSince = Date.now();
    }
    const indicator = $('#sse-indicator');
    const text = $('#sse-label');
    if (indicator) indicator.className = `connection connection--${kind}`;
    if (text) text.textContent = label;
    applyStaleBanner();
  }

  // SSE 断线超过阈值时显示全局「数据可能过期」横幅；恢复 live 后立即收起。
  function applyStaleBanner() {
    const banner = $('#stale-banner');
    if (!banner) return;
    const stale = Boolean(
      state.booted
      && sse.kind !== 'live'
      && sse.lostSince > 0
      && Date.now() - sse.lostSince >= SSE_STALE_THRESHOLD_MS,
    );
    if (!stale) {
      banner.hidden = true;
      return;
    }
    const text = $('#stale-banner-text');
    if (text) {
      const stamp = state.lastLoadedAt ? formatClock(state.lastLoadedAt) : '—';
      text.textContent = `数据可能过期（上次更新 ${stamp}）`;
    }
    banner.hidden = false;
  }

  function connectSse() {
    if (sse.source) return;
    if (typeof EventSource === 'undefined') {
      setConnection('offline', '不支持 SSE');
      return;
    }
    if (typeof navigator !== 'undefined' && navigator.onLine === false) {
      scheduleReconnect();
      return;
    }
    setConnection(sse.attempt > 0 ? 'reconnecting' : 'connecting', sse.attempt > 0 ? '重连中' : '连接中');
    const query = sse.cursor > 0 ? `&after_id=${encodeURIComponent(String(sse.cursor))}` : '';
    let source;
    try {
      source = new EventSource(`/api/events?client=dashboard${query}`);
    } catch (error) {
      scheduleReconnect();
      return;
    }
    sse.source = source;

    source.onopen = () => {
      if (sse.source !== source) return;
      const wasReconnect = sse.openedOnce || sse.attempt > 0;
      sse.openedOnce = true;
      sse.attempt = 0;
      setConnection('live', '实时已连接');
      if (wasReconnect) {
        // 断线重连后以全量快照对账，随后以事件流增量保持最新。
        refreshAll();
      }
    };

    source.onmessage = (message) => {
      if (sse.source !== source) return;
      let event;
      try {
        event = JSON.parse(message.data);
      } catch (error) {
        return;
      }
      const id = Number(event && event.id);
      if (Number.isFinite(id)) {
        if (id <= sse.cursor) return;
        // 事件 ID 不连续 = 中间丢过事件，下一拍回退全量快照，不能带着空洞增量 patch。
        if (sse.cursor > 0 && id > sse.cursor + 1) pendingSseFull = true;
        sse.cursor = id;
      }
      pendingSseEvents.push(event);
      renderFooter();
      scheduleEventRefresh();
    };

    // 纯内存瞬时事件：没有 id、不进游标；只把订阅快照原地合入 state.status 并立刻刷新桥接徽标，零额外请求。
    source.addEventListener('subscribers_changed', (message) => {
      if (sse.source !== source) return;
      applySubscribersSnapshot(message && message.data);
    });

    source.onerror = () => {
      if (sse.source !== source) return;
      try {
        source.close();
      } catch (error) {
        /* ignore */
      }
      sse.source = null;
      scheduleReconnect();
    };
  }

  function applySubscribersSnapshot(raw) {
    let payload = null;
    try {
      payload = typeof raw === 'string' ? JSON.parse(raw) : raw;
    } catch (error) {
      return;
    }
    const byClient = payload && typeof payload === 'object' ? payload.sse_subscribers_by_client : null;
    if (!byClient || typeof byClient !== 'object' || Array.isArray(byClient)) return;
    if (!state.status || typeof state.status !== 'object') return;
    // 原地合入：保留 state.status 的其余字段与对象引用，徽标判断只依赖这两个字段。
    const total = Number(payload.sse_subscribers);
    if (Number.isFinite(total)) state.status.sse_subscribers = total;
    state.status.sse_subscribers_by_client = byClient;
    renderBridgeBadge();
  }

  function scheduleReconnect() {
    if (sse.source) return;
    if (sse.timer) clearTimeout(sse.timer);
    const bases = [1000, 2000, 4000, 8000, 15000];
    const base = bases[Math.min(sse.attempt, bases.length - 1)];
    sse.attempt = Math.min(sse.attempt + 1, 30);
    const delay = base + Math.floor(Math.random() * 250);
    const offline = typeof navigator !== 'undefined' && navigator.onLine === false;
    if (offline) {
      setConnection('offline', '网络离线 · 等待恢复');
    } else {
      setConnection('reconnecting', `重连中 · ${Math.max(1, Math.round(delay / 1000))}s`);
    }
    sse.timer = setTimeout(() => {
      sse.timer = null;
      connectSse();
    }, delay);
  }

  function scheduleEventRefresh() {
    if (eventRefreshTimer !== null) clearTimeout(eventRefreshTimer);
    eventRefreshTimer = setTimeout(() => {
      eventRefreshTimer = null;
      flushSseEvents();
    }, 250);
  }

  async function flushSseEvents() {
    const events = pendingSseEvents.splice(0);
    const full = pendingSseFull;
    pendingSseFull = false;
    if (!state.booted) return;
    if (full) {
      await refreshAll();
      return;
    }
    if (!events.length) return;
    try {
      await applyEventPatch(events);
    } catch (error) {
      await refreshAll();
    }
  }

  async function applyEventPatch(events) {
    const patchable = events.every((event) => event
      && PATCHABLE_EVENT_TYPES.has(event.event_type)
      && Number.isInteger(Number(event.work_package_id))
      && Number(event.work_package_id) > 0);
    if (!patchable) {
      await refreshAll();
      return;
    }
    const seq = ++refreshSeq;
    const types = new Set(events.map((event) => event.event_type));
    const packageIds = [...new Set(events.map((event) => Number(event.work_package_id)))];
    const wantsDecisions = [...types].some((type) => DECISION_EVENT_TYPES.has(type));
    const requests = [api('/api/status')];
    for (const id of packageIds) requests.push(api(`/api/work-packages/${id}`));
    if (wantsDecisions) requests.push(api('/api/decisions?status=OPEN'));
    const results = await Promise.all(requests);
    if (seq !== refreshSeq) return;

    state.status = results[0];
    for (let index = 0; index < packageIds.length; index += 1) {
      const fresh = results[index + 1];
      const at = state.packages.findIndex((pkg) => pkg.id === packageIds[index]);
      if (at >= 0) state.packages[at] = fresh;
      else state.packages.push(fresh);
    }
    if (wantsDecisions) {
      const latest = results[results.length - 1];
      state.decisions = Array.isArray(latest) ? latest : [];
      if (state.activeDecisionId !== null && !state.decisions.some((item) => item.id === state.activeDecisionId)) {
        state.activeDecisionId = null;
      }
    }
    state.lastLoadedAt = Date.now();
    if (state.selectedPackageId !== null && !state.packages.some((item) => item.id === state.selectedPackageId)) {
      closeDrawer();
    }

    const currentPackageId = state.selectedPackageId;
    const currentInitiativeId = state.selectedInitiativeDetailId;
    const touchesSelectedPackage = currentPackageId !== null && packageIds.includes(currentPackageId);
    const touchesSelectedInitiative = currentInitiativeId !== null && packageIds.some((id) => {
      const pkg = findPackage(id);
      return Boolean(pkg && pkg.initiative_id === currentInitiativeId);
    });
    withPreservedInteraction(() => {
      renderStatus();
      renderInitiatives();
      renderBoard();
      if (wantsDecisions) renderInbox();
      // 与当前打开的工作包 / 需求单无关的 SSE 事件不重绘抽屉，保留其中的焦点与文本划选。
      if (touchesSelectedPackage || touchesSelectedInitiative) renderDrawer();
      renderFooter();
    });
    if (state.selectedPackageId !== null && (packageIds.includes(state.selectedPackageId) || types.has('session_registered') || types.has('session_rotated'))) {
      refreshDetail(state.selectedPackageId);
    }
  }

  /* ------------------------------------------------------------------ */
  /* 数据刷新                                                            */
  /* ------------------------------------------------------------------ */

  function showBootLoading() {
    $('#boot').hidden = false;
    $('#boot-loading').hidden = false;
    $('#boot-error').hidden = true;
  }

  function showBootError(error) {
    $('#boot').hidden = false;
    $('#boot-loading').hidden = true;
    $('#boot-error').hidden = false;
    $('#boot-error-text').textContent = errorMessage(error);
  }

  function showSyncError(error) {
    const banner = $('#sync-banner');
    if (!banner) return;
    $('#sync-banner-text').textContent = `刷新失败：${errorMessage(error)}。正在显示上一次数据。`;
    banner.hidden = false;
  }

  function clearSyncError() {
    const banner = $('#sync-banner');
    if (banner) banner.hidden = true;
  }

  function closeDrawer() {
    const dialog = $('#detail-drawer');
    const hadSelection = state.selectedPackageId !== null || state.selectedInitiativeDetailId !== null;
    state.selectedPackageId = null;
    state.selectedInitiativeDetailId = null;
    state.detail = null;
    state.detailTab = 'overview';
    detailSeq += 1;
    if (dialog) {
      dialog.dataset.packageId = '';
      dialog.dataset.initiativeId = '';
      if (dialog.open) dialog.close();
    }
    if (hadSelection) renderBoard();
  }

  async function refreshAll(options = {}) {
    const seq = ++refreshSeq;
    try {
      const [status, initiatives, packages, decisions] = await Promise.all([
        api('/api/status'),
        api('/api/initiatives'),
        api('/api/work-packages'),
        api('/api/decisions?status=OPEN'),
      ]);
      if (seq !== refreshSeq) return false;

      state.status = status;
      state.initiatives = Array.isArray(initiatives) ? initiatives : [];
      state.packages = Array.isArray(packages) ? packages : [];
      state.decisions = Array.isArray(decisions) ? decisions : [];
      state.lastLoadedAt = Date.now();

      reconcileInitiativeSelection();
      if (state.selectedPackageId !== null && !state.packages.some((item) => item.id === state.selectedPackageId)) {
        closeDrawer();
      }
      if (state.activeDecisionId !== null && !state.decisions.some((item) => item.id === state.activeDecisionId)) {
        state.activeDecisionId = null;
      }

      // 双席 Token 账本逐需求单读取；单个失败不拖垮主看板，仅在该处提示。
      const usageResult = await loadAllUsage(state.initiatives);
      if (seq !== refreshSeq) return false;
      state.usage = usageResult.usage;
      state.usageErrors = usageResult.errors;

      if (!state.booted) {
        state.booted = true;
        // 首屏快照刚到手就记为最近一次自动刷新：页面加载期紧跟而来的 focus 不再重复拉一轮。
        lastAutoRefreshAt = Date.now();
        $('#boot').hidden = true;
        $('#app').hidden = false;
      }
      if (options.bootstrap && !sse.initialized) {
        sse.initialized = true;
        const latest = Number(status && status.latest_event_id);
        sse.cursor = Number.isFinite(latest) && latest > 0 ? latest : 0;
        connectSse();
      }
      clearSyncError();
      renderAll();
      if (state.selectedPackageId !== null) refreshDetail(state.selectedPackageId);
      consumePendingDeepLink();
      return true;
    } catch (error) {
      if (seq !== refreshSeq) return false;
      if (!state.booted) {
        showBootError(error);
      } else {
        showSyncError(error);
        if (options.manual) toast(`刷新失败：${errorMessage(error)}`, 'error');
      }
      return false;
    } finally {
      if (options.manual) {
        const button = $('#refresh-btn');
        if (button) button.removeAttribute('aria-busy');
      }
    }
  }

  async function refreshDetail(packageId) {
    const seq = ++detailSeq;
    const pkg = findPackage(packageId);
    if (pkg && pkg.initiative_id) {
      ensureInitiativeDetail(pkg.initiative_id);
    }
    try {
      const [timeline, sessionsResponse, handoffs] = await Promise.all([
        api(`/api/work-packages/${packageId}/timeline`),
        api(`/api/work-packages/${packageId}/sessions`),
        api(`/api/work-packages/${packageId}/handoffs`),
      ]);
      if (seq !== detailSeq || state.selectedPackageId !== packageId) return;
      state.detail = {
        packageId,
        timeline: Array.isArray(timeline) ? timeline : [],
        sessions: sessionsResponse && Array.isArray(sessionsResponse.sessions) ? sessionsResponse.sessions : [],
        shouldRotate: Boolean(sessionsResponse && sessionsResponse.should_rotate),
        handoffs: Array.isArray(handoffs) ? handoffs : [],
        error: null,
      };
      renderDrawer();
    } catch (error) {
      if (seq !== detailSeq || state.selectedPackageId !== packageId) return;
      if (state.detail && state.detail.packageId === packageId && Array.isArray(state.detail.timeline)) {
        state.detail = { ...state.detail, error: errorMessage(error) };
      } else {
        state.detail = { packageId, error: errorMessage(error) };
      }
      renderDrawer();
    }
  }

  async function retryBoot() {
    if (!sse.initialized) {
      await loadInitial();
      return;
    }
    showBootLoading();
    await refreshAll();
  }

  async function loadInitial() {
    showBootLoading();
    // 首屏只发一次 /api/status：refreshAll 的快照里已经带回 latest_event_id，SSE 随后连接。
    await refreshAll({ bootstrap: true });
  }

  /* ------------------------------------------------------------------ */
  /* 渲染：全局状态与需求单                                              */
  /* ------------------------------------------------------------------ */

  function renderFooter() {
    const meta = $('#footer-meta');
    if (!meta) return;
    const stamp = state.lastLoadedAt ? ` · 上次刷新 ${formatClock(state.lastLoadedAt)}` : '';
    meta.textContent = `事件游标 #${sse.cursor}${stamp}`;
    applyStaleBanner();
  }

  function renderStatus() {
    const summary = state.status || {};
    const paused = Boolean(summary.globally_paused);

    const banner = $('#global-banner');
    if (banner) banner.hidden = !paused;

    const tile = $('#global-control-tile');
    if (tile) tile.classList.toggle('is-paused', paused);
    const stateText = $('#global-state-text');
    if (stateText) stateText.textContent = paused ? '全局已急停' : '运行中';
    const stateNote = $('#global-state-note');
    if (stateNote) stateNote.textContent = paused ? '自动流转冻结中' : '自动流转开启';
    const controlButton = $('#global-control-btn');
    if (controlButton) {
      const nextAction = paused ? 'global-resume' : 'global-pause';
      if (controlButton.dataset.action !== nextAction || controlButton.__ahControlAction !== nextAction) {
        controlButton.dataset.action = nextAction;
        controlButton.className = `btn control-btn ${paused ? 'btn--primary' : 'btn--danger'}`;
        controlButton.innerHTML = paused
          ? `${ICONS.play}<span>恢复运行</span><span class="keycap">RESUME</span>`
          : `${ICONS.pause}<span>全局急停</span><span class="keycap">PAUSE</span>`;
        controlButton.__ahControlAction = nextAction;
      }
    }

    const initiativeCounts = summary.initiatives || {};
    $('#stat-initiatives-value').textContent = formatNumber(initiativeCounts.active || 0);
    const countParts = [`共 ${formatNumber(initiativeCounts.total || 0)} 个`];
    if (initiativeCounts.paused) countParts.push(`暂停 ${formatNumber(initiativeCounts.paused)}`);
    if (initiativeCounts.completed) countParts.push(`已收口 ${formatNumber(initiativeCounts.completed)}`);
    if (initiativeCounts.cancelled) countParts.push(`已取消 ${formatNumber(initiativeCounts.cancelled)}`);
    $('#stat-initiatives-note').textContent = initiativeCounts.total ? countParts.join(' · ') : '暂无需求单';

    const decisionCounts = summary.decisions || {};
    const openHuman = Number.isFinite(Number(decisionCounts.open_human))
      ? Number(decisionCounts.open_human)
      : Number(decisionCounts.open || 0);
    const openArchitect = Number.isFinite(Number(decisionCounts.open_architect))
      ? Number(decisionCounts.open_architect)
      : 0;
    const resolvedCount = Number.isFinite(Number(decisionCounts.resolved))
      ? Number(decisionCounts.resolved)
      : 0;
    $('#stat-decisions-value').textContent = formatNumber(openHuman);
    const decisionNoteParts = [];
    if (openArchitect > 0) {
      decisionNoteParts.push(`<span class="kpi-architect-note">审阅席 ${formatNumber(openArchitect)} · </span>`);
    }
    decisionNoteParts.push(`<button type="button" class="kpi-inline-btn" data-action="open-resolved-decisions" title="查看已批裁决历史，可按层级、类型与结果过滤">已批 ${formatNumber(resolvedCount)}</button>`);
    const decisionNote = $('#stat-decisions-note');
    if (decisionNote) decisionNote.innerHTML = decisionNoteParts.join('');

    const openInitiatives = state.initiatives.filter((item) => item.status === 'ACTIVE' || item.status === 'PAUSED');
    const openIds = new Set(openInitiatives.map((item) => item.id));
    const capacity = openInitiatives.reduce((sum, item) => sum + (Number(item.max_concurrency) || 0), 0);
    const occupied = state.packages.filter((item) => openIds.has(item.initiative_id) && occupiesDeliverySlot(item)).length;
    $('#stat-occupancy-value').textContent = formatNumber(occupied);
    $('#stat-occupancy-total').textContent = formatNumber(capacity);
    const meter = $('#stat-occupancy-meter');
    if (meter) {
      meter.setAttribute('aria-valuemax', String(Math.max(capacity, 0)));
      meter.setAttribute('aria-valuenow', String(Math.min(occupied, Math.max(capacity, 0))));
      meter.classList.toggle('is-saturated', capacity > 0 && occupied >= capacity);
      const fill = meter.querySelector('span');
      if (fill) fill.style.width = `${capacity > 0 ? Math.min(100, (occupied / capacity) * 100) : 0}%`;
    }
    $('#stat-occupancy-note').textContent = `并发上限 ${formatNumber(capacity)}`;
    renderBridgeBadge();
  }

  function bridgeClientCount(summary, client) {
    if (!summary || typeof summary !== 'object') return null;
    const byClient = summary.sse_subscribers_by_client;
    if (!byClient || typeof byClient !== 'object'
      || !Object.prototype.hasOwnProperty.call(byClient, client)) {
      return null;
    }
    const raw = byClient[client];
    if (raw === null || raw === undefined || raw === '') return null;
    const count = Number(raw);
    if (!Number.isFinite(count)) return null;
    return Math.max(0, Math.trunc(count));
  }

  function bridgeClientKind(summary, client) {
    const count = bridgeClientCount(summary, client);
    if (count === null) return 'unknown';
    return count > 0 ? 'online' : 'offline';
  }

  function bridgeBadgeKind(summary) {
    const ends = BRIDGE_ENDS.map((end) => {
      const count = bridgeClientCount(summary, end.client);
      return {
        ...end,
        count,
        kind: count === null ? 'unknown' : (count > 0 ? 'online' : 'offline'),
      };
    });
    if (ends.some((end) => end.kind === 'online')) return 'online';
    // 只有已配置为交付席的端离线才标红；未配置且 0 连接保持中性灰。
    const seatsKnown = Boolean(state.deliverySeats && Array.isArray(state.deliverySeats.tech_leads));
    const selected = selectedDeliverySeatSet();
    if (seatsKnown && ends.some((end) => end.kind === 'offline' && selected.has(end.seat))) return 'offline';
    return 'unknown';
  }

  function bridgeBadgeDetail(summary) {
    const ends = BRIDGE_ENDS.map((end) => {
      const count = bridgeClientCount(summary, end.client);
      return {
        ...end,
        count,
        kind: count === null ? 'unknown' : (count > 0 ? 'online' : 'offline'),
      };
    });
    const dsh = ends[0].kind;
    const pi = ends[1].kind;
    const codex = ends[2].kind;
    const claude = ends[3].kind;
    const label = (kind) => (kind === 'online' ? '在线' : kind === 'offline' ? '离线' : '未知');
    return { ends, dsh, pi, codex, claude, text: `DSH ${label(dsh)} · Pi ${label(pi)} · Codex ${label(codex)} · Claude ${label(claude)}` };
  }

  function bridgeEndTitle(end) {
    const stateKind = end.displayKind || end.kind;
    if (stateKind === 'online') return `${end.short} 桥接在线（${formatNumber(end.count || 0)} 个连接）`;
    if (stateKind === 'offline') return `${end.short} 桥接已配置为交付席但当前离线（0 个连接）`;
    if (stateKind === 'idle') return `${end.short} 桥接未配置为交付席（0 个连接）`;
    return `${end.short} 桥接状态未知`;
  }

  function selectedDeliverySeatSet() {
    return new Set(
      state.deliverySeats && Array.isArray(state.deliverySeats.tech_leads)
        ? state.deliverySeats.tech_leads
        : [],
    );
  }

  // 0 连接且未配置为交付席 → idle（中性灰）；只有已配置的交付席离线才 offline（红）。
  function bridgeEndDisplayState(end, selected, seatsKnown) {
    if (end.kind === 'online') return 'online';
    if (end.kind === 'unknown' || !seatsKnown) return 'unknown';
    return selected.has(end.seat) ? 'offline' : 'idle';
  }

  function bridgeEndAriaLabel(end, displayKind, seatsKnown) {
    const count = end.count === null ? '连接数未知' : `${formatNumber(end.count)} 个连接`;
    if (displayKind === 'online') return `${end.short} 桥接在线，${count}`;
    if (displayKind === 'offline') return `${end.short} 桥接离线（已配置为交付席），0 个连接`;
    if (displayKind === 'idle') return `${end.short} 桥接未配置为交付席，0 个连接`;
    if (end.count === null) return `${end.short} 桥接状态未知`;
    if (!seatsKnown) return `${end.short} 桥接状态未知（已选执行端确认中），${count}`;
    return `${end.short} 桥接状态未知，${count}`;
  }

  function renderBridgeBadge() {
    const badge = $('#bridge-badge');
    if (!badge) return;
    const kind = bridgeBadgeKind(state.status);
    const detail = bridgeBadgeDetail(state.status);
    const label = $('#bridge-badge-label');
    badge.className = `bridge-badge bridge-badge--${kind}`;
    badge.dataset.dshBridge = detail.dsh;
    badge.dataset.piBridge = detail.pi;
    badge.dataset.codexBridge = detail.codex;
    badge.dataset.claudeBridge = detail.claude;
    if (label) label.textContent = detail.text;
    updateHarnessBridgeBadge();
    const seatsKnown = Boolean(state.deliverySeats && Array.isArray(state.deliverySeats.tech_leads));
    const selected = selectedDeliverySeatSet();
    const ends = detail.ends.map((end) => ({
      ...end,
      displayKind: bridgeEndDisplayState(end, selected, seatsKnown),
    }));
    // 首屏与 /api/harness/seats 返回前先把各端渲染成「未知」占位，不隐藏已选执行端。
    const visible = ends.filter((end) => !seatsKnown || selected.has(end.seat) || end.kind === 'online');
    const items = $('#bridge-badge-items');
    if (items) {
      const html = visible.map((end) => `<span class="bridge-end bridge-end--${end.displayKind}" data-bridge-end="${esc(end.client)}" data-bridge-kind="${end.displayKind}" role="img" aria-label="${esc(bridgeEndAriaLabel(end, end.displayKind, seatsKnown))}" title="${esc(bridgeEndTitle(end))}"><span class="bridge-end-dot" aria-hidden="true"></span><span class="bridge-end-name">${esc(end.short)}</span><span class="bridge-end-count">${end.count === null ? '—' : esc(formatNumber(end.count))}</span></span>`).join('');
      setInnerHtmlIfChanged(items, html);
    }
    badge.classList.toggle('has-chips', visible.length > 0);
    const counts = detail.ends.filter((end) => end.count !== null).map((end) => `${end.short} 连接 ${formatNumber(end.count)} 个`);
    const statusText = detail.ends.map((end) => `${end.short} 桥接${end.kind === 'online' ? '在线' : end.kind === 'offline' ? '离线' : '未知'}`).join(' · ');
    badge.title = kind === 'unknown'
      ? `${statusText}：当前服务端未返回按客户端统计（sse_subscribers_by_client）`
      : `${statusText}${counts.length ? ` · ${counts.join('，')}` : ''}`;
  }

  function updateDeliverySeatsFromStatus(status) {
    const seats = status && status.seats && typeof status.seats === 'object' ? status.seats : null;
    if (!seats) return;
    const leads = Array.isArray(seats.tech_leads)
      ? seats.tech_leads
      : (seats.tech_lead ? [seats.tech_lead] : []);
    if (!leads.length) return;
    state.deliverySeats = { tech_leads: leads.slice() };
    renderBridgeBadge();
  }

  async function loadDeliverySeats() {
    try {
      const payload = await harnessApi('/api/harness/seats');
      if (payload && payload.seats) updateDeliverySeatsFromStatus(payload);
    } catch (error) {
      /* 顶部徽标回退为仅展示当前在线端 */
    }
  }

  /* 悬浮窗回退模式（WP-V06-06）：panel.html 复用 app.js，只渲染四端在线连接数，不启动主看板逻辑。
     正常 /panel 由 panel.js 声明归属，start() 会跳过本管线；这里只在 panel.js 缺席时兜底。 */
  function panelBridgeEndHtml(end) {
    const seatsKnown = Boolean(state.deliverySeats && Array.isArray(state.deliverySeats.tech_leads));
    const selected = selectedDeliverySeatSet();
    const displayKind = bridgeEndDisplayState(end, selected, seatsKnown);
    const countText = end.count === null ? '—' : formatNumber(end.count);
    const ariaLabel = bridgeEndAriaLabel(end, displayKind, seatsKnown);
    return `<span class="panel-bridge-end panel-bridge-end--${displayKind}" data-panel-bridge="${esc(end.client)}" data-bridge-kind="${displayKind}" role="img" aria-label="${esc(ariaLabel)}" title="${esc(bridgeEndTitle({ ...end, displayKind }))}"><span class="panel-bridge-end-dot" aria-hidden="true"></span><span class="panel-bridge-end-name">${esc(end.short)}</span><span class="panel-bridge-end-count">${esc(countText)}</span></span>`;
  }

  function renderPanelBridgeBadge(summary, failed) {
    const cluster = $('#panel-bridge-cluster');
    if (!cluster) return;
    const detail = bridgeBadgeDetail(summary);
    const seatsKnown = Boolean(state.deliverySeats && Array.isArray(state.deliverySeats.tech_leads));
    const selected = selectedDeliverySeatSet();
    const displayEnds = detail.ends.map((end) => ({
      ...end,
      displayKind: bridgeEndDisplayState(end, selected, seatsKnown),
    }));
    const html = displayEnds.map((end) => panelBridgeEndHtml(end)).join('');
    // aria-live 区域只在端状态或计数真实变化时写 DOM，避免每 5 秒重复播报。
    if (cluster.__ahBridgeHtml !== html) {
      cluster.innerHTML = html;
      cluster.__ahBridgeHtml = html;
    }
    const nextTitle = failed
      ? '读取四端桥接连接数失败：正在重试'
      : displayEnds.map((end) => bridgeEndTitle(end)).join(' · ');
    if (cluster.title !== nextTitle) cluster.title = nextTitle;
  }

  function startPanelBridgeBadge() {
    const cluster = $('#panel-bridge-cluster');
    if (!cluster) return;
    renderPanelBridgeBadge(null, false);
    let lastSummary = null;
    loadDeliverySeats().then(() => {
      if (document.getElementById('panel-bridge-cluster')) renderPanelBridgeBadge(lastSummary, false);
    });
    let polling = false;
    async function refresh() {
      if (polling || document.hidden) return;
      polling = true;
      try {
        const status = await harnessApi('/api/status');
        if (status && typeof status === 'object') lastSummary = status;
        if (document.getElementById('panel-bridge-cluster')) renderPanelBridgeBadge(status, false);
      } catch (error) {
        if (document.getElementById('panel-bridge-cluster')) renderPanelBridgeBadge(lastSummary, true);
      } finally {
        polling = false;
      }
    }
    refresh();
    setInterval(refresh, 5000);
    document.addEventListener('visibilitychange', () => {
      if (!document.hidden) refresh();
    });
    window.addEventListener('focus', refresh);
  }

  /* 需求单范围：进行中 = ACTIVE + PAUSED，已结束 = COMPLETED + CANCELLED。 */
  function scopeOfInitiative(initiative) {
    if (ACTIVE_INITIATIVE_STATUSES.has(initiative.status)) return 'active';
    if (CLOSED_INITIATIVE_STATUSES.has(initiative.status)) return 'closed';
    return 'all';
  }

  function scopeLabel() {
    const scope = INITIATIVE_SCOPES.find((item) => item.key === state.initiativeScope);
    return scope ? scope.label : '全部';
  }

  function harnessIdLabel(harnessId) {
    return HARNESS_FALLBACK_LABELS[harnessId] || String(harnessId || '') || '执行端';
  }

  function initiativeProfileBound(initiative) {
    return Boolean(initiative && (hasText(initiative.profile_name) || hasText(initiative.profile_id)));
  }

  function initiativeProfileName(initiative) {
    if (!initiative) return '未绑定编队';
    if (hasText(initiative.profile_name)) return String(initiative.profile_name).trim();
    if (hasText(initiative.profile_id)) return String(initiative.profile_id).trim();
    return '未绑定编队';
  }

  function initiativeRoutingSummary(initiative) {
    if (!initiative) return '';
    const parts = [];
    if (hasText(initiative.architect_harness)) parts.push(`审阅席 ${harnessIdLabel(initiative.architect_harness)}`);
    if (Array.isArray(initiative.delivery_harnesses) && initiative.delivery_harnesses.length) {
      const deliveries = initiative.delivery_harnesses.map((id) => harnessIdLabel(id)).join(' / ');
      parts.push(`交付席 ${deliveries}`);
    }
    return parts.join(' · ');
  }

  function initiativeProfileBinding(initiative) {
    const summary = initiativeRoutingSummary(initiative);
    const name = initiativeProfileName(initiative);
    return initiativeProfileBound(initiative)
      ? `绑定编队：${name}${summary ? `（${summary}）` : ''}`
      : '未绑定编队（兼容旧路由：不限制交付席）';
  }

  function initiativeProfileTitle(initiative) {
    return `${initiativeProfileBinding(initiative)} · 点击切换本单编队或覆盖交付席`;
  }

  function inScopeInitiatives() {
    if (state.initiativeScope === 'all') return state.initiatives.slice();
    return state.initiatives.filter((item) => scopeOfInitiative(item) === state.initiativeScope);
  }

  function initiativeScopeCounts() {
    const counts = {};
    for (const scope of INITIATIVE_SCOPES) {
      counts[scope.key] = scope.key === 'all'
        ? state.initiatives.length
        : state.initiatives.filter((item) => scopeOfInitiative(item) === scope.key).length;
    }
    return counts;
  }

  // 看板 / 列表可见的工作包：选中具体需求单就只看它；否则看当前范围内的需求单（「全部」= 历史行为）。
  function visiblePackages() {
    if (state.filter !== null) return state.packages.filter((item) => item.initiative_id === state.filter);
    if (state.initiativeScope === 'all') return state.packages;
    return state.packages.filter((item) => {
      const initiative = findInitiative(item.initiative_id);
      return Boolean(initiative) && scopeOfInitiative(initiative) === state.initiativeScope;
    });
  }

  // 保证选中的需求单在当前范围可见：被收口 / 取消时跟随切到「已结束」；被删除则回到本范围全部。
  function reconcileInitiativeSelection() {
    if (state.filter === null) return;
    const selected = findInitiative(state.filter);
    if (!selected) {
      state.filter = null;
      return;
    }
    if (state.initiativeScope !== 'all' && scopeOfInitiative(selected) !== state.initiativeScope) {
      state.initiativeScope = scopeOfInitiative(selected);
      applyAutoViewForStatus(selected.status);
    }
  }

  function autoViewRule(status) {
    if (CLOSED_INITIATIVE_STATUSES.has(status)) {
      return { view: 'list', hint: '已结束需求单自动切到列表视图，可随时手动切换' };
    }
    if (ACTIVE_INITIATIVE_STATUSES.has(status)) {
      return { view: 'board', hint: '进行中需求单自动切回看板视图，可随时手动切换' };
    }
    return null;
  }

  function applyAutoViewForStatus(status) {
    const rule = autoViewRule(status);
    if (!rule) return false;
    if (state.viewMode === rule.view) return false;
    state.viewMode = rule.view;
    state.viewAutoHint = rule.hint;
    state.completedExpanded = false;
    return true;
  }

  function setInitiativeScope(scope) {
    if (!INITIATIVE_SCOPES.some((item) => item.key === scope) || state.initiativeScope === scope) return;
    state.initiativeScope = scope;
    // 具体需求单不跨范围保留：切段即回到该范围的全部需求单。
    state.filter = null;
    state.completedExpanded = false;
    state.viewAutoHint = '';
    if (scope === 'closed') applyAutoViewForStatus('COMPLETED');
    else if (scope === 'active') applyAutoViewForStatus('ACTIVE');
    renderAll();
  }

  // 深链落到范围外、或被别的筛选挡住的需求单时，自动切到它所在分组并选中，保证工作区可见。
  function revealInitiative(initiative, select) {
    if (!initiative) return false;
    const outOfScope = state.initiativeScope !== 'all' && scopeOfInitiative(initiative) !== state.initiativeScope;
    const blockedByFilter = state.filter !== null && state.filter !== initiative.id;
    if (!outOfScope && !blockedByFilter && !(select && state.filter !== initiative.id)) return false;
    if (outOfScope) state.initiativeScope = scopeOfInitiative(initiative);
    if (state.filter !== initiative.id) {
      state.filter = initiative.id;
      state.completedExpanded = false;
    }
    applyAutoViewForStatus(initiative.status);
    renderInitiatives();
    renderBoard();
    return true;
  }

  function sortInitiatives(list) {
    const rank = (item) => {
      const index = INITIATIVE_ORDER.indexOf(item.status);
      return index === -1 ? INITIATIVE_ORDER.length : index;
    };
    return list.slice().sort((a, b) => rank(a) - rank(b) || Number(b.id) - Number(a.id));
  }

  function initiativePackageStats() {
    const totals = new Map();
    const done = new Map();
    for (const pkg of state.packages) {
      countAll(totals, pkg.initiative_id);
      if (pkg.status === 'DONE') countAll(done, pkg.initiative_id);
    }
    return { totals, done };
  }

  function initiativeProgress(initiative, stats = initiativePackageStats()) {
    const total = Number(stats.totals.get(initiative.id) || 0);
    const done = Number(stats.done.get(initiative.id) || 0);
    return { done, total, percent: total > 0 ? Math.round((done / total) * 100) : 0 };
  }

  function initiativeMatchesQuery(initiative, query) {
    const needle = String(query ?? '').trim().toLowerCase();
    if (!needle) return true;
    return [initiative.code, initiative.title, initiative.repo_path]
      .some((value) => String(value ?? '').toLowerCase().includes(needle));
  }

  function persistSidebarCollapsed() {
    try {
      localStorage.setItem(SIDEBAR_COLLAPSED_KEY, state.sidebarCollapsed ? '1' : '0');
    } catch (error) {
      /* preference still applies for this page */
    }
  }

  function initSidebarState() {
    try {
      state.sidebarCollapsed = localStorage.getItem(SIDEBAR_COLLAPSED_KEY) === '1';
    } catch (error) {
      state.sidebarCollapsed = false;
    }
    renderSidebarState();
  }

  function renderSidebarState() {
    const app = $('#app');
    if (!app) return;
    const mobile = isMobileSidebar();
    const open = mobile ? state.sidebarMobileOpen : !state.sidebarCollapsed;
    app.classList.toggle('is-sidebar-collapsed', state.sidebarCollapsed);
    app.classList.toggle('is-sidebar-mobile-open', mobile && state.sidebarMobileOpen);
    const sidebar = $('#initiative-sidebar');
    if (sidebar) {
      sidebar.setAttribute('aria-hidden', String(!open));
      sidebar.inert = !open;
    }
    const scrim = $('#sidebar-scrim');
    if (scrim) scrim.hidden = !(mobile && state.sidebarMobileOpen);
    const toggle = $('#sidebar-toggle-btn');
    if (toggle) {
      const actionLabel = mobile
        ? (open ? '关闭需求单侧边栏' : '打开需求单侧边栏')
        : (open ? '收起需求单侧边栏' : '展开需求单侧边栏');
      const label = `${actionLabel}（Ctrl+B）`;
      toggle.setAttribute('aria-expanded', String(open));
      toggle.setAttribute('aria-label', label);
      toggle.title = label;
    }
  }

  function focusSidebarSearch() {
    const search = $('#initiative-search');
    if (search) search.focus({ preventScroll: true });
  }

  function setSidebarMobileOpen(open) {
    if (!isMobileSidebar()) return;
    state.sidebarMobileOpen = Boolean(open);
    renderSidebarState();
    if (state.sidebarMobileOpen) {
      focusSidebarSearch();
    } else {
      const toggle = $('#sidebar-toggle-btn');
      if (toggle) toggle.focus({ preventScroll: true });
    }
  }

  function closeSidebarDrawer() {
    if (!isMobileSidebar() || !state.sidebarMobileOpen) return;
    setSidebarMobileOpen(false);
  }

  function toggleInitiativeSidebar() {
    if (isMobileSidebar()) {
      setSidebarMobileOpen(!state.sidebarMobileOpen);
      return;
    }
    state.sidebarCollapsed = !state.sidebarCollapsed;
    persistSidebarCollapsed();
    renderSidebarState();
    if (state.sidebarCollapsed) {
      const toggle = $('#sidebar-toggle-btn');
      if (toggle) toggle.focus({ preventScroll: true });
    } else {
      focusSidebarSearch();
    }
  }

  function renderInitiatives() {
    renderSidebarState();
    renderInitiativeScope();
    const stats = initiativePackageStats();
    renderSidebarGroupSummary(stats);
    renderInitiativeList(stats);
    renderInitiativeToolbar();
  }

  // 分段器只建一次骨架，之后原地更新选中态与计数，避免重绘打断焦点。
  function renderInitiativeScope() {
    const seg = $('#initiative-scope-seg');
    if (!seg) return;
    if (seg.dataset.built !== '1') {
      seg.innerHTML = INITIATIVE_SCOPES.map((scope) => `<button type="button" class="segmented-btn" data-action="set-initiative-scope" data-scope="${scope.key}" aria-pressed="false" title="只显示${scope.label}的需求单">
          <span class="segmented-label">${scope.label}</span>
          <span class="segmented-count" title="${scope.label}需求单数量">0</span>
        </button>`).join('');
      seg.dataset.built = '1';
    }
    const counts = initiativeScopeCounts();
    for (const button of Array.from(seg.querySelectorAll('[data-scope]'))) {
      const active = button.dataset.scope === state.initiativeScope;
      button.classList.toggle('is-active', active);
      button.setAttribute('aria-pressed', String(active));
      const count = button.querySelector('.segmented-count');
      if (count) count.textContent = formatNumber(counts[button.dataset.scope]);
    }
    const search = $('#initiative-search');
    if (search && document.activeElement !== search && search.value !== state.initiativeSearch) {
      search.value = state.initiativeSearch;
    }
  }

  function renderSidebarGroupSummary(stats = initiativePackageStats()) {
    const host = $('#sidebar-group-summary');
    if (!host) return;
    const scoped = inScopeInitiatives();
    let total = 0;
    let done = 0;
    for (const initiative of scoped) {
      const progress = initiativeProgress(initiative, stats);
      total += progress.total;
      done += progress.done;
    }
    const selected = state.filter === null;
    const label = scopeLabel();
    const summaryLabel = state.initiativeScope === 'all' ? '全部需求' : `全部${label}`;
    const html = `<button type="button" class="sidebar-summary-btn${selected ? ' is-selected' : ''}" data-action="filter-initiative" data-initiative-id="all" aria-pressed="${selected}" title="显示「${esc(label)}」分组内全部需求单">
      <span class="sidebar-summary-label">${esc(summaryLabel)}</span>
      <span class="sidebar-summary-meta"><span class="sidebar-summary-count"><strong>${formatNumber(scoped.length)}</strong> 个</span><span class="sidebar-summary-sep" aria-hidden="true">·</span><span class="mono">${formatNumber(done)}/${formatNumber(total)}</span></span>
    </button>`;
    setInnerHtmlIfChanged(host, html);
  }

  function renderInitiativeList(stats = initiativePackageStats()) {
    const list = $('#initiative-list');
    if (!list) return;
    const query = state.initiativeSearch.trim().toLowerCase();
    const label = scopeLabel();
    const matched = sortInitiatives(inScopeInitiatives().filter((item) => initiativeMatchesQuery(item, query)));
    if (!matched.length) {
      const rawQuery = state.initiativeSearch.trim();
      const emptyHtml = query
        ? `<div class="initiative-list-empty" data-initiative-id="__empty"><p class="initiative-list-empty-text">未找到与「${esc(rawQuery)}」匹配的需求单（0 个）</p><button type="button" class="btn btn--xs initiative-clear-search" data-action="clear-initiative-search">清除搜索</button></div>`
        : `<div class="initiative-list-empty" data-initiative-id="__empty">「${esc(label)}」暂无需求单</div>`;
      patchKeyedChildren(list, [{ key: '__empty', html: emptyHtml }], 'data-initiative-id');
      return;
    }
    const entries = matched.map((initiative) => {
      const selected = state.filter === initiative.id;
      const progress = initiativeProgress(initiative, stats);
      const statusKey = esc(String(initiative.status || '').toLowerCase());
      const statusText = esc(initiativeStatusLabel(initiative));
      const percent = Math.max(0, Math.min(100, progress.percent));
      const usage = usageOfInitiative(initiative.id);
      const profileBound = initiativeProfileBound(initiative);
      const profileLine = `<span class="initiative-item-profile${profileBound ? '' : ' is-unbound'}" title="${esc(initiativeProfileBinding(initiative))}">${ICONS.layers}<span>${esc(initiativeProfileName(initiative))}</span></span>`;
      const totalTokens = Number(usage && usage.total ? usage.total.total_tokens : 0);
      // 侧栏隐藏 0 Token 噪声：没有账本累计消耗就不占一行。
      const tokenLine = usage && totalTokens > 0
        ? `<span class="initiative-item-tokens" title="累计消耗 ${esc(formatNumber(usage.total && usage.total.total_tokens))} Token（非当前上下文水位）· 审阅席 ${esc(formatNumber(usageSeatSummary(usage, 'architect').total_tokens))} · 交付席 ${esc(formatNumber(usageSeatSummary(usage, 'lead').total_tokens))} · 缓存命中率 ${esc(formatCacheRate(usage.total))}">${esc(formatTokenCompact(usage.total && usage.total.total_tokens))} Token</span>`
        : '';
      const html = `<button type="button" class="initiative-item${selected ? ' is-selected' : ''} initiative-item--${statusKey}" data-action="filter-initiative" data-initiative-id="${initiative.id}" aria-pressed="${selected}" title="${esc(initiative.title)} · ${statusText} · ${esc(initiative.repo_path || '')}">
        <span class="initiative-item-line">
          <span class="initiative-status-dot initiative-status-dot--${statusKey}" title="${statusText}" aria-hidden="true"></span>
          <span class="sr-only">需求单状态：${statusText}</span>
          <span class="initiative-item-code">${esc(initiative.code)}</span>
          <span class="initiative-item-progress" title="已完成 / 全部工作包">${formatNumber(progress.done)}/${formatNumber(progress.total)}</span>
        </span>
        <span class="initiative-item-title">${esc(initiative.title)}</span>
        ${profileLine}
        ${tokenLine}
        <span class="initiative-item-meter" aria-hidden="true"><span style="width:${percent}%"></span></span>
      </button>`;
      return { key: initiative.id, html };
    });
    patchKeyedChildren(list, entries, 'data-initiative-id');
  }

  function wireInitiativeSidebar() {
    const search = $('#initiative-search');
    if (search) {
      search.value = state.initiativeSearch;
      search.addEventListener('input', () => {
        state.initiativeSearch = search.value;
        renderInitiativeList();
      });
    }
    const scrim = $('#sidebar-scrim');
    if (scrim) scrim.addEventListener('click', closeSidebarDrawer);
    window.addEventListener('resize', () => {
      if (!isMobileSidebar() && state.sidebarMobileOpen) state.sidebarMobileOpen = false;
      renderSidebarState();
    });
  }

  function renderInitiativeToolbar() {
    const toolbar = $('#initiative-toolbar');
    if (!toolbar) return;
    const initiative = state.filter === null ? null : findInitiative(state.filter);
    if (!initiative) {
      toolbar.hidden = true;
      toolbar.dataset.initiativeId = '';
      if (toolbar.__ahInitiativeToolbarHtml !== '') {
        toolbar.innerHTML = '';
        toolbar.__ahInitiativeToolbarHtml = '';
      }
      return;
    }
    toolbar.hidden = false;
    const activeStatus = initiative.status === 'ACTIVE';
    const canCancel = initiative.status === 'ACTIVE' || initiative.status === 'PAUSED';
    const lockLabel = initiative.blueprint_locked ? '已锁定' : '未锁定';
    const reasonInactive = activeStatus ? '' : '需求单不在进行中';
    const usage = usageOfInitiative(initiative.id);
    const totalSummary = usage && usage.total ? usage.total : EMPTY_USAGE_SUMMARY;
    const busy = Boolean(state.usageSyncBusy[initiative.id]);
    // 工具条「待裁决」只统计当前选中需求单的 OPEN 裁决，并区分待主人拍板 / 审阅席处置中。
    const relevantDecisions = state.decisions.filter((decision) => {
      const pkg = findPackage(decision.work_package_id);
      return Boolean(pkg && pkg.initiative_id === initiative.id);
    });
    const humanDecisionCount = relevantDecisions.filter((decision) => decisionTier(decision) === 'HUMAN').length;
    const architectDecisionCount = relevantDecisions.filter((decision) => decisionTier(decision) === 'ARCHITECT').length;
    const decisionCount = relevantDecisions.length;
    const decisionTone = decisionCount === 0 ? 'clear' : (humanDecisionCount > 0 ? 'alert' : 'warn');
    const decisionIcon = decisionCount === 0 ? ICONS.check : ICONS.warning;
    const decisionLabel = decisionCount === 0
      ? '0 待裁决'
      : `待主人拍板 ${formatNumber(humanDecisionCount)} · 审阅席处置中 ${formatNumber(architectDecisionCount)}`;
    const decisionTitle = decisionCount === 0
      ? '当前需求单五类红线均无待批事项，点击仍可展开查看'
      : `当前需求单：待主人拍板 ${humanDecisionCount} 条 · 审阅席处置中 ${architectDecisionCount} 条；点击展开或收起待裁决收件箱`;
    const html = `
      <div class="initiative-row initiative-row--top">
        <div class="initiative-identity">
          <span class="code-tag">${esc(initiative.code)}</span>
          <button type="button" class="initiative-title-btn" data-action="open-initiative-detail" data-initiative-id="${initiative.id}" title="点击查看需求说明、目标、项目路径与蓝图文档：${esc(initiative.title)}">
            <strong class="initiative-title">${esc(initiative.title)}</strong>
          </button>
          ${initiativeStatusBadge(initiative)}
        </div>
        <div class="initiative-actions">
          <button type="button" class="btn btn--sm initiative-doc-btn" data-action="open-initiative-detail" data-initiative-id="${initiative.id}" title="查看需求说明、项目仓库与完整蓝图文档">${ICONS.doc}<span>需求蓝图</span></button>
          <button type="button" class="btn btn--sm btn--primary" data-action="add-package" data-initiative-id="${initiative.id}" ${activeStatus ? '' : 'disabled'} title="${activeStatus ? '向该需求单添加工作包' : esc(reasonInactive)}">+ 添加工作包</button>
          <button type="button" class="btn btn--sm" data-action="complete-initiative" data-initiative-id="${initiative.id}" ${activeStatus ? '' : 'disabled'} title="${activeStatus ? '收口需求单' : esc(reasonInactive)}">收口完成</button>
          <div class="initiative-more-wrap">
            <button type="button" class="icon-btn initiative-more-btn" data-action="toggle-initiative-more" aria-haspopup="menu" aria-expanded="${state.initiativeMoreOpen ? 'true' : 'false'}" aria-label="更多需求单操作" title="更多需求单操作">${ICONS.more}</button>
            <div class="initiative-more-menu" role="menu"${state.initiativeMoreOpen ? '' : ' hidden'}>
              <button type="button" class="initiative-more-item" role="menuitem" data-action="open-initiative-detail" data-initiative-id="${initiative.id}">查看需求详情与蓝图</button>
              <button type="button" class="initiative-more-item initiative-more-item--danger" role="menuitem" data-action="cancel-initiative" data-initiative-id="${initiative.id}" ${canCancel ? '' : 'disabled'} title="${canCancel ? '取消需求单' : '需求单已到终态'}">取消需求单</button>
              <button type="button" class="initiative-more-item" role="menuitem" data-action="cleanup-initiative" data-initiative-id="${initiative.id}" title="兜底清理残留 worktree / 临时分支">兜底清理</button>
              <button type="button" class="initiative-more-item" role="menuitem" data-action="cleanup-dsh-sessions" data-initiative-id="${initiative.id}" ${canCancel ? 'disabled' : ''} title="${canCancel ? '需求单完结（已完成或已取消）后可批量清理 DSH 会话' : '向在线 DSH 桥接发送归档或删除指令，清理本需求单关联会话'}">清理 DSH 会话</button>
            </div>
          </div>
        </div>
      </div>
      <div class="initiative-row initiative-row--meta">
        <div class="initiative-facts">
          <button type="button" class="initiative-fact initiative-fact--repo initiative-fact--btn" data-action="copy-text" data-copy="${esc(initiative.repo_path || '')}" title="点击复制完整仓库路径：${esc(initiative.repo_path || '')}">${ICONS.folder}<span class="mono">${esc(initiative.repo_path || repoShortName(initiative.repo_path))}</span></button>
          <span class="initiative-fact-sep" aria-hidden="true">·</span>
          <span class="initiative-fact" title="${esc(initiative.base_branch)} → ${esc(initiative.integration_branch)}">${ICONS.branch}<span class="mono">${esc(initiative.base_branch)} → ${esc(initiative.integration_branch)}</span></span>
          <span class="initiative-fact-sep" aria-hidden="true">·</span>
          ${canCancel
            ? `<button type="button" class="initiative-fact initiative-fact--btn" data-action="edit-max-concurrency" data-initiative-id="${initiative.id}" title="点击调整该需求单的并发上限">并发 <strong>${formatNumber(initiative.max_concurrency)}</strong></button>`
            : `<span class="initiative-fact">并发 <strong>${formatNumber(initiative.max_concurrency)}</strong></span>`}
          <span class="initiative-fact-sep" aria-hidden="true">·</span>
          <button type="button" class="initiative-fact initiative-fact--btn initiative-profile-capsule" data-action="edit-initiative-profile" data-initiative-id="${initiative.id}" title="${esc(initiativeProfileTitle(initiative))}">${ICONS.layers}<span>编队 <strong>${esc(initiativeProfileName(initiative))}</strong></span></button>
          <span class="initiative-fact-sep" aria-hidden="true">·</span>
          <button type="button" class="initiative-fact initiative-fact--btn" data-action="open-initiative-detail" data-initiative-id="${initiative.id}" title="点击查看完整蓝图正文">蓝图 <strong>v${formatNumber(initiative.blueprint_version)}</strong> · ${esc(lockLabel)}</button>
        </div>
        <div class="initiative-telemetry">
          <div class="usage-capsule">
            <button type="button" class="usage-capsule-main" data-action="toggle-usage-panel" aria-expanded="${state.usagePanelOpen ? 'true' : 'false'}" aria-controls="usage-panel-${initiative.id}" title="点击展开或收起双席 Token 账本明细">
              <span class="usage-capsule-k">Token 累计</span>
              <strong class="mono">${esc(formatTokenCompact(totalSummary.total_tokens || 0))}</strong>
              <span class="usage-capsule-sep" aria-hidden="true">·</span>
              <span class="usage-capsule-more">明细</span>
              <span class="usage-capsule-caret" aria-hidden="true">${ICONS.chevronDown}</span>
            </button>
            <button type="button" class="usage-capsule-sync" data-action="sync-architect-usage" data-initiative-id="${initiative.id}"${busy ? ' disabled aria-busy="true"' : ''} title="同步审阅席 Token（只读扫描 Antigravity 日志）" aria-label="同步审阅席 Token">${ICONS.refresh}</button>
          </div>
          <button type="button" class="decision-capsule decision-capsule--${decisionTone}" data-action="toggle-inbox-from-pill" data-human-count="${humanDecisionCount}" data-architect-count="${architectDecisionCount}" aria-expanded="${state.inboxExpanded ? 'true' : 'false'}" title="${esc(decisionTitle)}"><span class="decision-capsule-icon" aria-hidden="true">${decisionIcon}</span><span>${decisionLabel}</span></button>
        </div>
      </div>
      ${renderInitiativeUsagePanel(initiative)}`;
    if (toolbar.__ahInitiativeToolbarHtml === html && toolbar.dataset.initiativeId === String(initiative.id)) return;
    withPreservedInteraction(() => {
      toolbar.innerHTML = html;
    });
    toolbar.__ahInitiativeToolbarHtml = html;
    toolbar.dataset.initiativeId = String(initiative.id);
  }

  function usageSeatHtml(label, seatKey, summary) {
    const s = summary || EMPTY_USAGE_SUMMARY;
    const buckets = usageBucketsText(s);
    return `<div class="usage-metric usage-metric--seat usage-metric--${seatKey}">
      <span class="usage-label">${esc(label)}</span>
      <strong title="${esc(buckets)}">${formatNumber(s.total_tokens || 0)}</strong>
      <span class="usage-sub" title="${esc(buckets)}">${esc(buckets)}</span>
    </div>`;
  }

  function renderInitiativeUsagePanel(initiative) {
    const usage = usageOfInitiative(initiative.id);
    const busy = Boolean(state.usageSyncBusy[initiative.id]);
    const syncButton = `<button type="button" class="btn btn--xs usage-sync-btn" data-action="sync-architect-usage" data-initiative-id="${initiative.id}"${busy ? ' disabled aria-busy="true"' : ''} title="只读解析审阅席日志，把 Token 消耗幂等写入双席账本">同步审阅席 Token</button>`;
    const closeButton = `<button type="button" class="btn btn--xs btn--ghost" data-action="close-usage-panel" aria-label="收起 Token 账本">收起 ✕</button>`;
    const hiddenAttr = state.usagePanelOpen ? '' : ' hidden';
    if (!usage) {
      const error = state.usageErrors && state.usageErrors[initiative.id];
      return `<section id="usage-panel-${initiative.id}" class="usage-panel usage-panel--empty" aria-label="双席 Token 账本"${hiddenAttr}>
        <div class="usage-head">
          <strong class="usage-title">双席 Token 账本</strong>
          <span class="usage-hint">累计消耗（4 桶合计）≠ 当前上下文水位</span>
          ${syncButton}
          ${closeButton}
        </div>
        <p class="usage-note">${error ? `读取 Token 账本失败：${esc(error)}` : '正在读取双席 Token 账本…'}</p>
      </section>`;
    }
    const total = usage.total || EMPTY_USAGE_SUMMARY;
    const architect = usageSeatSummary(usage, 'architect');
    const lead = usageSeatSummary(usage, 'lead');
    const overhead = usage.initiative_overhead || EMPTY_USAGE_SUMMARY;
    const byWp = Array.isArray(usage.by_work_package) ? usage.by_work_package : [];
    const wpRowsHtml = byWp.map((item) => {
      const wpTotal = item.total || EMPTY_USAGE_SUMMARY;
      const wpArch = item.architect || EMPTY_USAGE_SUMMARY;
      const wpLead = item.lead || EMPTY_USAGE_SUMMARY;
      return `<tr>
        <td class="mono">${esc(item.work_package_code || `#${item.work_package_id}`)}</td>
        <td class="mono usage-num">${esc(formatTokenCompact(wpArch.total_tokens || 0))}</td>
        <td class="mono usage-num">${esc(formatTokenCompact(wpLead.total_tokens || 0))}</td>
        <td class="mono usage-num">${esc(formatCacheRate(wpTotal))}</td>
        <td class="mono usage-num">${esc(formatTokenCompact(wpTotal.context_peak_tokens || 0))}</td>
        <td class="mono usage-num"><strong>${esc(formatTokenCompact(wpTotal.total_tokens || 0))}</strong></td>
      </tr>`;
    }).join('');
    return `<section id="usage-panel-${initiative.id}" class="usage-panel" aria-label="双席 Token 账本"${hiddenAttr}>
      <div class="usage-head">
        <strong class="usage-title">双席 Token 账本</strong>
        <span class="usage-hint" title="账本累计 4 桶 Token 是历次会话累计消耗；当前上下文水位是活跃会话此刻的上下文占用，两者口径不同，不能相加或混用。">累计消耗（4 桶合计）≠ 当前上下文水位</span>
        ${syncButton}
        ${closeButton}
      </div>
      <div class="usage-grid">
        <div class="usage-metric usage-metric--total">
          <span class="usage-label">累计消耗 · 4 桶合计</span>
          <strong title="${esc(usageBucketsText(total))}">${formatNumber(total.total_tokens || 0)}</strong>
          <span class="usage-sub" title="${esc(usageBucketsText(total))}">${esc(usageBucketsText(total))}</span>
        </div>
        ${usageSeatHtml('审阅席', 'architect', architect)}
        ${usageSeatHtml('交付席', 'lead', lead)}
        <div class="usage-metric">
          <span class="usage-label">缓存命中率</span>
          <strong>${esc(formatCacheRate(total))}</strong>
          <span class="usage-sub">缓存读 ÷（输入 + 缓存读 + 缓存写）</span>
        </div>
        <div class="usage-metric">
          <span class="usage-label">公共开销（需求级）</span>
          <strong title="${esc(usageBucketsText(overhead))}">${formatNumber(overhead.total_tokens || 0)}</strong>
          <span class="usage-sub">未归到具体 WP · 累计计入总计</span>
        </div>
        <div class="usage-metric">
          <span class="usage-label">峰值上下文水位</span>
          <strong>${formatNumber(total.context_peak_tokens || 0)}</strong>
          <span class="usage-sub">历次会话峰值，非累计消耗</span>
        </div>
      </div>
      ${byWp.length ? `<div class="usage-wp-table-wrap">
        <table class="usage-wp-table">
          <thead><tr><th>工作包</th><th class="usage-num">审阅席</th><th class="usage-num">交付席</th><th class="usage-num">缓存命中率</th><th class="usage-num">峰值上下文</th><th class="usage-num">合计</th></tr></thead>
          <tbody>${wpRowsHtml}</tbody>
        </table>
      </div>` : ''}
    </section>`;
  }

  function countAll(map, key) {
    map.set(key, (map.get(key) || 0) + 1);
  }

  // keyed 局部更新：仅替换标记变化的卡片，未变化的节点原样复用，避免整块 innerHTML 重绘。
  function patchKeyedChildren(parent, entries, keyAttr) {
    const existing = new Map();
    for (const node of Array.from(parent.children)) {
      const key = node.getAttribute(keyAttr);
      if (key !== null) existing.set(key, node);
      else node.remove();
    }
    const wanted = new Set();
    const nodes = [];
    for (const entry of entries) {
      const key = String(entry.key);
      wanted.add(key);
      const html = String(entry.html).trim();
      let node = existing.get(key) || null;
      if (!node || node.__ahRenderHtml !== html) {
        const template = document.createElement('template');
        template.innerHTML = html;
        const fresh = template.content.firstElementChild;
        if (!fresh) continue;
        fresh.__ahRenderHtml = html;
        if (node && node.parentNode === parent) node.replaceWith(fresh);
        else parent.appendChild(fresh);
        node = fresh;
      }
      nodes.push(node);
    }
    for (const [key, node] of existing) {
      if (!wanted.has(key) && node.parentNode === parent) node.remove();
    }
    const current = Array.from(parent.children).filter((node) => node.hasAttribute(keyAttr));
    if (current.length !== nodes.length || current.some((node, index) => node !== nodes[index])) {
      for (const node of nodes) parent.appendChild(node);
    }
  }

  function decisionCardElement(id) {
    if (id === null || id === undefined) return null;
    for (const card of document.querySelectorAll('#inbox-list .decision-card')) {
      if (Number(card.dataset.decisionId) === Number(id)) return card;
    }
    return null;
  }

  /* ------------------------------------------------------------------ */
  /* 渲染：两级裁决收件箱（人话视图）                                    */
  /* ------------------------------------------------------------------ */

  function decisionTier(decision) {
    return decision && String(decision.owner_tier || '').trim().toUpperCase() === 'ARCHITECT' ? 'ARCHITECT' : 'HUMAN';
  }

  function splitDecisions() {
    const human = [];
    const architect = [];
    for (const decision of state.decisions) {
      if (decisionTier(decision) === 'ARCHITECT') architect.push(decision);
      else human.push(decision);
    }
    return { human, architect };
  }

  function decisionBrief(decision) {
    const brief = decision && decision.human_brief;
    if (!brief || typeof brief !== 'object' || Array.isArray(brief)) return null;
    return brief;
  }

  function adviceLabelFor(decision) {
    // 审阅席主动升级并填写 human_brief、审阅席上报蓝图越界时，意见来自审阅席；
    // 其余（门禁熔断/合入冲突/审阅打回/高风险等）是系统自动生成的提示，不能冒充审阅席建议。
    if (decisionTier(decision) === 'ARCHITECT') return '系统提示';
    const brief = decisionBrief(decision);
    if (brief || decision.kind === 'BLUEPRINT_BOUNDARY') return '审阅席建议';
    return '系统提示';
  }

  function normalizeOptionEffects(value) {
    const effects = [];
    if (!value) return effects;
    if (Array.isArray(value)) {
      for (const item of value) {
        if (typeof item === 'string' && item.trim()) {
          effects.push({ option: '', effect: item.trim() });
        } else if (item && typeof item === 'object') {
          const option = hasText(item.option) ? item.option : (hasText(item.label) ? item.label : (hasText(item.name) ? item.name : ''));
          const effect = hasText(item.effect)
            ? item.effect
            : (hasText(item.consequence) ? item.consequence : (hasText(item.description) ? item.description : (hasText(item.detail) ? item.detail : '')));
          if (option || effect) effects.push({ option: option.trim(), effect: effect.trim() });
        }
      }
      return effects;
    }
    if (typeof value === 'object') {
      for (const [option, effect] of Object.entries(value)) {
        if (hasText(effect)) effects.push({ option: String(option), effect });
        else if (effect !== null && effect !== undefined) {
          effects.push({ option: String(option), effect: typeof effect === 'object' ? JSON.stringify(effect) : String(effect) });
        }
      }
    }
    return effects;
  }

  function decisionActionLabel(action, adviceLabel) {
    if (action === 'ACCEPT_ADVICE') return `采纳${adviceLabel}`;
    return ACTION_LABELS[action] || action;
  }

  // 把后端给出的备选方案文字映射到对应的批复动作；无法映射时保留为只读说明，不伪造动作。
  function inferActionForOption(optionText, actions, usedActions) {
    const text = String(optionText || '').toLowerCase();
    const canUse = (action) => actions.includes(action) && !usedActions.has(action);
    if (canUse('CANCEL_WORK_PACKAGE') && /取消|终止|cancel/.test(text)) return 'CANCEL_WORK_PACKAGE';
    if (canUse('UPDATE_BLUEPRINT') && /蓝图|blueprint/.test(text)) return 'UPDATE_BLUEPRINT';
    if (canUse('APPROVE_HIGH_RISK') && /放行|approve|approval|release/.test(text)) return 'APPROVE_HIGH_RISK';
    const negativeReset = /(不重置|不清零|无需重置|保留.{0,8}(计数|重试))/.test(text);
    if (canUse('RESET_RETRIES_AND_CONTINUE') && /(重置|清零|reset)/.test(text) && !negativeReset) return 'RESET_RETRIES_AND_CONTINUE';
    if (canUse('DIRECTIVE') && /批示|指令|directive|补充要求|补充意见/.test(text)) return 'DIRECTIVE';
    if (canUse('ACCEPT_ADVICE') && /(采纳|建议|accept|按建议|返回上一阶段|返回合入阶段|返回开发|继续处理|保留)/.test(text)) return 'ACCEPT_ADVICE';
    return null;
  }

  function decisionActionButtonHtml(action, decision, context) {
    const label = decisionActionLabel(action, context.adviceLabel);
    const recommended = context.recommendedAction === action;
    const tag = recommended ? ' <span class="recommended-tag">推荐</span>' : '';
    const classes = `${decisionActionClass(action, recommended)}${recommended ? ' is-recommended' : ''}`;
    const disabled = !context.actionsEnabled;
    const disabledAttr = disabled
      ? ' disabled title="审阅席优先处置：需先点「由主人接管裁决」后，才能以主人身份执行此动作"'
      : '';
    return `<button type="button" class="${classes}" data-action="resolve-decision" data-decision-id="${decision.id}" data-resolution="${esc(action)}"${recommended ? ' data-recommended="true"' : ''}${disabledAttr}>${esc(label)}${tag}</button>`;
  }

  // F6：备选方案与动作按钮一一对应并带后果说明；推荐动作在未接管时也展示（禁用执行）。
  function renderDecisionPlan(decision, brief, context) {
    const actions = DECISION_ACTIONS[decision.kind] || [];
    const effects = normalizeOptionEffects(brief && brief.option_effects);
    const options = Array.isArray(decision.options)
      ? decision.options.filter((item) => typeof item === 'string' && item.trim() !== '')
      : [];
    const usedActions = new Set();
    const usedEffects = new Set();
    const rows = [];
    const buttonFor = (action) => decisionActionButtonHtml(action, decision, context);
    const consequenceFor = (action, effectText) => (
      hasText(effectText) ? effectText : (ACTION_CONSEQUENCES[action] || '')
    );
    for (const rawOption of options) {
      const optionText = humanizeDurations(rawOption);
      const matched = effects.find((item) => item.option === rawOption || item.option === rawOption.trim() || item.option === optionText);
      if (matched) usedEffects.add(matched);
      const action = inferActionForOption(rawOption, actions, usedActions);
      if (action) usedActions.add(action);
      const effectText = matched && hasText(matched.effect) ? humanizeDurations(matched.effect) : '';
      const consequence = consequenceFor(action, effectText);
      const consequenceHtml = hasText(consequence) ? `<span class="option-effect">后果：${esc(consequence)}</span>` : '';
      rows.push(`<li class="decision-option-row${action ? '' : ' decision-option-row--note'}"${action ? ` data-option-action="${esc(action)}"` : ''}>
        <div class="decision-option-copy"><span class="option-label">${esc(optionText)}</span>${consequenceHtml}</div>
        <div class="decision-option-action">${action ? buttonFor(action) : '<span class="option-note">该备选方案没有直接对应的批复动作，可在下方其他处置动作中选择。</span>'}</div>
      </li>`);
    }
    for (const item of effects) {
      if (usedEffects.has(item)) continue;
      if (!item.option && !item.effect) continue;
      const action = item.option ? inferActionForOption(item.option, actions, usedActions) : null;
      if (action) usedActions.add(action);
      const optionText = hasText(item.option) ? humanizeDurations(item.option) : '';
      const effectText = hasText(item.effect) ? humanizeDurations(item.effect) : '';
      const consequence = consequenceFor(action, effectText);
      const copy = [
        optionText ? `<span class="option-label">${esc(optionText)}</span>` : '',
        hasText(consequence) ? `<span class="option-effect">${optionText ? '后果：' : ''}${esc(consequence)}</span>` : '',
      ].join('');
      rows.push(`<li class="decision-option-row${action ? '' : ' decision-option-row--note'}"${action ? ` data-option-action="${esc(action)}"` : ''}>
        <div class="decision-option-copy">${copy}</div>
        <div class="decision-option-action">${action ? buttonFor(action) : ''}</div>
      </li>`);
    }
    const remainingActions = actions.filter((action) => !usedActions.has(action));
    const extraHtml = remainingActions.length
      ? `<div class="decision-block decision-extra-actions">
          <span class="field-label">${rows.length ? '其他处置动作' : '处置动作与后果'}</span>
          <ul class="decision-action-list">${remainingActions.map((action) => `<li class="decision-action-row" data-option-action="${esc(action)}">
            <div class="decision-option-copy"><span class="option-label">${esc(decisionActionLabel(action, context.adviceLabel))}</span><span class="option-effect">后果：${esc(ACTION_CONSEQUENCES[action] || '')}</span></div>
            <div class="decision-option-action">${buttonFor(action)}</div>
          </li>`).join('')}</ul>
        </div>`
      : '';
    if (!rows.length) return extraHtml;
    return `<div class="decision-block decision-options"><span class="field-label">${effects.length ? '选项后果说明' : '备选方案与后果'}</span><ul class="options-list decision-option-list">${rows.join('')}</ul></div>${extraHtml}`;
  }

  function renderInbox() {
    const section = $('#inbox');
    const list = $('#inbox-list');
    const badge = $('#inbox-count');
    const summary = $('#inbox-banner-summary');
    const icon = $('#inbox-banner-icon');
    const toggle = $('#inbox-toggle');
    const toggleLabel = $('#inbox-toggle-label');
    const decisions = state.decisions;
    const { human, architect } = splitDecisions();
    const total = decisions.length;
    const expanded = Boolean(state.inboxExpanded);
    if (badge) {
      badge.textContent = String(human.length);
      badge.classList.toggle('is-zero', human.length === 0);
      badge.classList.toggle('is-alert', human.length > 0);
      badge.title = `待主人拍板 ${human.length} 条 · 审阅席处置中 ${architect.length} 条`;
    }
    if (section) {
      section.hidden = total === 0 && !expanded;
      section.classList.toggle('inbox--clear', total === 0);
      section.classList.toggle('inbox--open', total > 0);
      section.classList.toggle('inbox--has-human', human.length > 0);
      section.classList.toggle('inbox--has-architect', architect.length > 0);
      section.classList.toggle('is-expanded', expanded);
    }
    if (icon) icon.innerHTML = total ? ICONS.warning : ICONS.check;
    if (summary) {
      if (!total) {
        summary.textContent = '五类红线均无待批事项 · 一切正常';
      } else {
        const parts = [];
        if (human.length) parts.push(`${human.length} 条待主人拍板`);
        if (architect.length) parts.push(`${architect.length} 条审阅席处置中`);
        const first = human.length ? human[0] : architect[0];
        const kind = (DECISION_KINDS[first.kind] && DECISION_KINDS[first.kind].label) || first.kind || '红线';
        const pkg = findPackage(first.work_package_id);
        summary.textContent = `${parts.join(' · ')} · 最新：${kind}${pkg ? `（${pkg.code}）` : ''}`;
      }
    }
    if (toggle) toggle.setAttribute('aria-expanded', expanded ? 'true' : 'false');
    if (toggleLabel) toggleLabel.textContent = expanded ? '收起' : (total ? '展开裁决' : '展开');
    if (!list) return;
    list.hidden = !expanded;
    // 收起的收件箱不重绘隐藏的裁决卡；展开或 J/K 切换时再按需 patch。
    if (!expanded) return;

    const humanList = $('#inbox-human-list');
    const architectList = $('#inbox-architect-list');
    const humanCount = $('#inbox-human-count');
    const architectCount = $('#inbox-architect-count');
    const architectToggle = $('#inbox-architect-toggle');
    const architectToggleLabel = $('#inbox-architect-toggle-label');
    const architectGroup = $('#inbox-architect-group');
    const humanGroup = $('#inbox-human-group');
    const humanEmpty = $('#inbox-human-empty');
    // F17：human 为 0 时不渲染醒目红色组头，折叠为中性单行，避免压过真实审阅席事项。
    if (humanGroup) humanGroup.hidden = human.length === 0;
    if (humanEmpty) {
      humanEmpty.hidden = human.length > 0;
      humanEmpty.textContent = !total
        ? '目前没有待裁决单，五类红线均无待批事项。'
        : '当前没有需要主人拍板的事项；审阅席正在自行处置技术事项，无需主人介入。';
    }
    if (humanCount) humanCount.textContent = formatNumber(human.length);
    if (architectCount) architectCount.textContent = formatNumber(architect.length);
    if (humanList) {
      if (!decisions.length) {
        if (humanList.childElementCount) humanList.innerHTML = '';
      } else if (!human.length) {
        if (humanList.childElementCount) humanList.innerHTML = '';
      } else {
        patchKeyedChildren(
          humanList,
          human.map((decision) => ({ key: decision.id, html: renderDecisionCard(decision) })),
          'data-decision-id',
        );
      }
    }
    const architectExpanded = Boolean(state.architectInboxExpanded) && architect.length > 0;
    if (architectToggle) {
      architectToggle.setAttribute('aria-expanded', architectExpanded ? 'true' : 'false');
      architectToggle.disabled = !architect.length;
    }
    if (architectGroup) architectGroup.classList.toggle('is-expanded', architectExpanded);
    if (architectToggleLabel) architectToggleLabel.textContent = architect.length ? (architectExpanded ? '收起' : '展开') : '无';
    if (architectList) {
      architectList.hidden = !architectExpanded;
      if (architectExpanded) {
        patchKeyedChildren(
          architectList,
          architect.map((decision) => ({ key: decision.id, html: renderDecisionCard(decision) })),
          'data-decision-id',
        );
      } else if (!architect.length) {
        architectList.innerHTML = '<div class="inbox-empty"><span>审阅席当前没有待处置的技术事项。</span></div>';
      }
    }
  }

  function setInboxExpanded(next) {
    state.inboxExpanded = Boolean(next);
    renderInbox();
  }

  function toggleArchitectInbox() {
    state.architectInboxExpanded = !state.architectInboxExpanded;
    renderInbox();
    const button = $('#inbox-architect-toggle');
    if (button) button.focus({ preventScroll: true });
  }

  function toggleOwnerTakeover(decisionId) {
    const id = Number(decisionId);
    if (!Number.isFinite(id)) return;
    const decision = findDecision(id);
    if (!decision || decisionTier(decision) !== 'ARCHITECT') return;
    if (state.ownerTakeover.has(id)) state.ownerTakeover.delete(id);
    else {
      state.ownerTakeover.add(id);
      state.architectInboxExpanded = true;
    }
    state.inboxExpanded = true;
    renderInbox();
    const card = decisionCardElement(id);
    if (card) {
      const target = card.querySelector('[data-action="resolve-decision"]:not(:disabled)') || card.querySelector('[data-action="takeover-decision"]');
      if (target) target.focus({ preventScroll: true });
    }
  }

  function decisionActionClass(action, recommended = false) {
    if (recommended) return 'btn btn--sm btn--primary';
    if (action === 'RESET_RETRIES_AND_CONTINUE' || action === 'UPDATE_BLUEPRINT' || action === 'APPROVE_HIGH_RISK') {
      return 'btn btn--sm btn--primary';
    }
    if (action === 'CANCEL_WORK_PACKAGE') return 'btn btn--sm btn--danger-ghost';
    return 'btn btn--sm';
  }

  function renderDecisionCard(decision) {
    const kind = DECISION_KINDS[decision.kind] || { label: decision.kind || '未知红线' };
    const kindClass = String(decision.kind || 'unknown').toLowerCase();
    const tier = decisionTier(decision);
    const pkg = findPackage(decision.work_package_id);
    const packageTitle = pkg ? `${pkg.code} · ${pkg.title}` : `工作包 #${decision.work_package_id}`;
    const actions = DECISION_ACTIONS[decision.kind] || [];
    const rawBackground = hasText(decision.background) ? decision.background : '未提供阻塞背景。';
    const background = humanizeDurations(rawBackground);
    const adviceLabel = adviceLabelFor(decision);
    const advice = humanizeDurations(
      hasText(decision.architect_advice)
        ? decision.architect_advice
        : (adviceLabel === '审阅席建议' ? '审阅席尚未给出建议。' : '系统尚未给出提示。'),
    );
    const brief = decisionBrief(decision);
    const briefHtml = brief
      ? `<div class="decision-brief">
          <div class="decision-block"><span class="field-label">发生了什么</span><p>${esc(hasText(brief.summary) ? humanizeDurations(brief.summary) : background)}</p></div>
          <div class="decision-block"><span class="field-label">影响范围</span><p>${esc(hasText(brief.impact) ? humanizeDurations(brief.impact) : '未说明影响范围。')}</p></div>
          <div class="decision-block"><span class="field-label">为什么需要你拍板</span><p>${esc(hasText(brief.why_human) ? humanizeDurations(brief.why_human) : '需要主人确认后才能继续。')}</p></div>
        </div>`
      : `<div class="decision-block"><span class="field-label">阻塞背景</span><p>${esc(background)}</p></div>`;
    const rawEvidence = hasText(decision.raw_evidence)
      ? `<details class="decision-raw"><summary>原始证据</summary><pre class="code-block">${esc(decision.raw_evidence)}</pre></details>`
      : '';
    // 「推荐」只来自后端 recommended_action；没有该字段或不在当前按钮集合里就不渲染任何徽标。
    const recommendedAction = typeof decision.recommended_action === 'string' && actions.includes(decision.recommended_action)
      ? decision.recommended_action
      : null;
    const takeover = tier === 'ARCHITECT' && state.ownerTakeover.has(decision.id);
    const actionsEnabled = tier !== 'ARCHITECT' || takeover;
    const planHtml = renderDecisionPlan(decision, brief, { adviceLabel, recommendedAction, actionsEnabled });
    const packageButton = pkg
      ? `<button type="button" class="decision-package" data-action="open-package" data-package-id="${pkg.id}" title="打开工作包详情">${esc(packageTitle)}</button>`
      : `<span class="decision-package">${esc(packageTitle)}</span>`;

    const active = state.activeDecisionId === decision.id;
    const tierBadge = tier === 'HUMAN'
      ? '<span class="tier-badge tier-badge--human" title="需要主人拍板">待主人拍板</span>'
      : '<span class="tier-badge tier-badge--architect" title="审阅席优先在权限内处置">审阅席处置中</span>';
    const footerHtml = tier === 'ARCHITECT' && !takeover
      ? `<div class="decision-takeover">
          <p class="decision-tier-note">该事项由审阅席优先处置，通常无需主人介入；如审阅席未及时处理，可由主人直接接管裁决。下方动作当前仅预览、不可执行。</p>
          <div class="decision-action-group">
            <button type="button" class="btn btn--sm btn--warn-ghost" data-action="takeover-decision" data-decision-id="${decision.id}" aria-expanded="false">由主人接管裁决</button>
          </div>
        </div>`
      : `${takeover ? `<div class="decision-takeover">
          <p class="decision-tier-note decision-tier-note--takeover">已切换为主人接管：批复会以主人身份提交并写入裁决记录。</p>
          <div class="decision-action-group">
            <button type="button" class="btn btn--xs" data-action="takeover-decision" data-decision-id="${decision.id}" aria-expanded="true">交还审阅席</button>
          </div>
        </div>` : ''}`;
    const techLines = [
      `decision_id: ${decision.id}`,
      `code: ${decision.code}`,
      `kind: ${decision.kind}`,
      `owner_tier: ${decision.owner_tier || tier}`,
      `status: ${decision.status || 'OPEN'}`,
      `work_package_id: ${decision.work_package_id}`,
      `recommended_action: ${decision.recommended_action || 'null'}`,
      `trigger_source: ${decision.trigger_source || 'null'}`,
      `escalated_from_tier: ${decision.escalated_from_tier || 'null'}`,
      `created_at: ${formatTime(decision.created_at)}`,
      `background: ${rawBackground}`,
      `options: ${JSON.stringify(Array.isArray(decision.options) ? decision.options : [])}`,
      ...(brief ? [`human_brief: ${JSON.stringify(brief, null, 2)}`] : []),
      ...(hasText(decision.raw_evidence) ? ['raw_evidence:', decision.raw_evidence] : []),
    ];
    const techInfoHtml = renderTechInfoDetails(techLines.join('\n'));
    return `<article class="decision-card kind-${esc(kindClass)}${active ? ' is-active' : ''}${tier === 'ARCHITECT' ? ' decision-card--architect' : ' decision-card--human'}" data-decision-id="${decision.id}" data-owner-tier="${tier}" tabindex="-1">
      <header class="decision-head">
        <div class="decision-heading">
          ${tierBadge}
          <span class="kind-badge">${esc(kind.label)}</span>
          <span class="decision-code">${esc(decision.code)}</span>
        </div>
        ${packageButton}
      </header>
      ${briefHtml}
      ${planHtml}
      <div class="decision-block decision-advice">
        <span class="field-label">${esc(adviceLabel)}</span>
        <p>${esc(advice)}</p>
      </div>
      ${rawEvidence}
      ${techInfoHtml}
      <footer class="decision-actions">
        <span class="decision-meta">创建于 ${esc(formatTime(decision.created_at))}</span>
        ${footerHtml}
      </footer>
    </article>`;
  }

  /* ------------------------------------------------------------------ */
  /* 渲染：WBS 看板                                                      */
  /* ------------------------------------------------------------------ */

  function boardColumnItems(column, visible) {
    const items = visible
      .filter((item) => column.statuses.includes(item.status))
      .slice();
    if (column.key === 'done') {
      return items.sort((a, b) => Number(b.updated_at || 0) - Number(a.updated_at || 0) || Number(b.id) - Number(a.id));
    }
    return items.sort((a, b) => column.statuses.indexOf(a.status) - column.statuses.indexOf(b.status) || a.id - b.id);
  }

  // 「进行中」为 0 但还有已结束需求单时，看板区显示轻量空态，不把历史工作包灌满右列。
  function scopeEmptyState() {
    return state.booted
      && state.initiativeScope === 'active'
      && state.filter === null
      && state.initiatives.length > 0
      && inScopeInitiatives().length === 0;
  }

  function renderScopeEmpty() {
    const host = $('#scope-empty');
    const scroll = $('#board-scroll');
    const list = $('#list-view');
    const empty = scopeEmptyState();
    if (empty) {
      const closedCount = initiativeScopeCounts().closed;
      const note = $('#scope-empty-note');
      if (note) note.textContent = `已有 ${formatNumber(closedCount)} 个需求单收口或取消，历史工作包已归入「已结束」。`;
      const button = $('#scope-empty-closed');
      if (button) button.textContent = `查看已结束 (${formatNumber(closedCount)})`;
    }
    if (host) host.hidden = !empty;
    if (scroll) scroll.hidden = empty;
    if (list) list.hidden = empty;
    return empty;
  }

  function renderWorkspaceViewControls() {
    for (const button of Array.from(document.querySelectorAll('#view-switch [data-view]'))) {
      const active = button.dataset.view === state.viewMode;
      button.classList.toggle('is-active', active);
      button.setAttribute('aria-pressed', String(active));
    }
    const hint = $('#view-auto-hint');
    if (hint) {
      hint.textContent = state.viewAutoHint || '';
      hint.hidden = !state.viewAutoHint;
    }
  }

  function setWorkspaceView(view, automatic = false, hint = '') {
    if (!VIEW_MODES.some((item) => item.key === view)) return;
    state.viewMode = view;
    state.viewAutoHint = automatic ? hint : '';
    renderBoard();
  }

  function renderDoneCard(pkg) {
    const selected = state.selectedPackageId === pkg.id;
    const cancelled = pkg.status === 'CANCELLED';
    const initiative = findInitiative(pkg.initiative_id);
    // 工作包完成态只表示已合入集成分支；当需求单已检测到合入主干时升级为「已合入主干」。
    const mergedToMain = Boolean(initiative && initiativeMainMergeStatus(initiative) === 'merged');
    const sameBranch = Boolean(initiative && hasText(initiative.base_branch) && initiative.base_branch === initiative.integration_branch);
    const time = compactTimeParts(pkg.updated_at);
    const stamp = formatTime(pkg.updated_at);
    const statusText = cancelled ? '已取消' : (mergedToMain ? MERGE_STATE_LABELS.main : MERGE_STATE_LABELS.integration);
    const markTitle = cancelled
      ? '已取消'
      : (mergedToMain
        ? (sameBranch
          ? `${MERGE_STATE_LABELS.main}（需求单基准分支与集成分支同名）`
          : `${MERGE_STATE_LABELS.main}（集成分支已合入 ${initiative.base_branch}）`)
        : `${MERGE_STATE_LABELS.integration}；主人本地验收后手动合入主干（main）才算${MERGE_STATE_LABELS.main}`);
    return `<article class="pkg-card pkg-card--done${cancelled ? ' pkg-card--cancelled' : ''}${selected ? ' is-selected' : ''}" data-action="open-package" data-package-id="${pkg.id}" tabindex="0" aria-label="打开工作包 ${esc(pkg.code)}：${esc(pkg.title)} · ${statusText}">
      <span class="done-mark" title="${esc(markTitle)}">${cancelled ? ICONS.close : ICONS.check}</span>
      <span class="pkg-code">${esc(pkg.code)}</span>
      <div class="done-main">
        <h4 class="done-title" title="${esc(pkg.title)}">${esc(pkg.title)}</h4>
        <span class="done-state${cancelled ? ' is-cancelled' : (mergedToMain ? ' is-merged' : '')}" title="${esc(markTitle)}">${esc(statusText)}</span>
      </div>
      <time class="done-time" datetime="${esc(isoTime(pkg.updated_at))}" title="更新于 ${esc(stamp)}"><span>${esc(time.date)}</span><span>${esc(time.time)}</span></time>
    </article>`;
  }

  function isListGroupExpanded(initiative, index) {
    const key = String(initiative.id);
    if (Object.prototype.hasOwnProperty.call(state.groupExpanded, key)) {
      return Boolean(state.groupExpanded[key]);
    }
    return index === 0 || ACTIVE_INITIATIVE_STATUSES.has(initiative.status);
  }

  function visibleListGroups() {
    if (state.filter !== null) {
      const selected = findInitiative(state.filter);
      return selected ? [selected] : [];
    }
    return sortInitiatives(inScopeInitiatives());
  }

  function renderListRow(pkg) {
    const selected = state.selectedPackageId === pkg.id;
    const stamp = formatTime(pkg.updated_at);
    const usage = usageOfInitiative(pkg.initiative_id);
    const wpUsage = usageForPackage(usage, pkg.id);
    const wpTotalTokens = Number(wpUsage && wpUsage.total ? wpUsage.total.total_tokens : 0);
    const tokenStat = wpUsage && wpTotalTokens > 0
      ? `<span class="list-row-usage" title="账本累计消耗 ${esc(formatNumber(wpUsage.total && wpUsage.total.total_tokens))} Token（非当前上下文水位）· 审阅席 ${esc(formatNumber(wpUsage.architect && wpUsage.architect.total_tokens))} · 交付席 ${esc(formatNumber(wpUsage.lead && wpUsage.lead.total_tokens))} · 缓存命中率 ${esc(formatCacheRate(wpUsage.total))} · 峰值上下文 ${esc(formatNumber(wpUsage.total && wpUsage.total.context_peak_tokens))}">累计 <strong>${esc(formatTokenCompact(wpUsage.total && wpUsage.total.total_tokens))}</strong> · 审阅席 ${esc(formatTokenCompact(wpUsage.architect && wpUsage.architect.total_tokens))} / 交付席 ${esc(formatTokenCompact(wpUsage.lead && wpUsage.lead.total_tokens))} · 缓存命中 ${esc(formatCacheRate(wpUsage.total))}</span>`
      : '';
    return `<article class="list-row${selected ? ' is-selected' : ''}" data-action="open-package" data-package-id="${pkg.id}" tabindex="0" role="button" aria-label="打开工作包 ${esc(pkg.code)}：${esc(pkg.title)}">
      <span class="list-row-code">${esc(pkg.code)}</span>
      <h4 class="list-row-title" title="${esc(pkg.title)}">${esc(pkg.title)}</h4>
      ${statusPill(pkg.status)}
      <span class="list-row-stats">
        <span class="list-row-stat">推进轮 <strong>${formatNumber(pkg.review_round || 0)}</strong></span>
        <span class="list-row-stat${pkg.gate_failures ? ' is-warn' : ''}">门禁失败 <strong>${formatNumber(pkg.gate_failures || 0)}</strong></span>
        ${tokenStat}
      </span>
      <time class="list-row-updated" datetime="${esc(isoTime(pkg.updated_at))}" title="更新于 ${esc(stamp)}">${esc(formatTime(pkg.updated_at, true))}</time>
      <span class="list-row-chevron" aria-hidden="true">›</span>
    </article>`;
  }

  function renderListView(visible) {
    const list = $('#list-view');
    if (!list) return;
    const stats = initiativePackageStats();
    const groups = visibleListGroups();
    if (!groups.length) {
      list.innerHTML = '<div class="list-empty">当前分组暂无需求单</div>';
      return;
    }
    list.innerHTML = groups.map((initiative, index) => {
      const expanded = isListGroupExpanded(initiative, index);
      const progress = initiativeProgress(initiative, stats);
      const percent = Math.max(0, Math.min(100, progress.percent));
      const statusKey = esc(String(initiative.status || '').toLowerCase());
      const statusText = esc(initiativeStatusLabel(initiative));
      const packages = visible
        .filter((pkg) => pkg.initiative_id === initiative.id)
        .slice()
        .sort((a, b) => Number(a.id) - Number(b.id));
      return `<section class="list-group${expanded ? ' is-expanded' : ''}" data-initiative-id="${initiative.id}">
        <button type="button" class="list-group-head" data-action="toggle-list-group" data-initiative-id="${initiative.id}" aria-expanded="${expanded}" aria-controls="list-group-packages-${initiative.id}">
          <span class="list-group-caret" aria-hidden="true">${ICONS.chevronDown}</span>
          <span class="initiative-status-dot initiative-status-dot--${statusKey}" title="${statusText}" aria-hidden="true"></span>
          <span class="sr-only">需求单状态：${statusText}</span>
          <span class="list-group-code">${esc(initiative.code)}</span>
          <span class="list-group-title" title="${esc(initiative.title)}">${esc(initiative.title)}</span>
          <span class="list-group-progress" title="已完成 / 全部工作包"><span class="list-group-meter" aria-hidden="true"><span style="width:${percent}%"></span></span><span>${formatNumber(progress.done)}/${formatNumber(progress.total)}</span></span>
          <span class="list-group-branch" title="集成分支 ${esc(initiative.integration_branch || '—')}">${esc(initiative.integration_branch || '—')}</span>
          <span class="list-group-updated" title="更新于 ${esc(formatTime(initiative.updated_at))}">${esc(formatTime(initiative.updated_at, true))}</span>
        </button>
        <div class="list-group-body" id="list-group-packages-${initiative.id}"${expanded ? '' : ' hidden'}>
          ${packages.length ? packages.map(renderListRow).join('') : '<div class="list-empty list-empty--group">该需求单暂无工作包</div>'}
        </div>
      </section>`;
    }).join('');
  }

  function toggleListGroup(initiativeId) {
    const initiative = findInitiative(initiativeId);
    if (!initiative) return;
    const groups = visibleListGroups();
    const index = groups.findIndex((item) => item.id === initiativeId);
    state.groupExpanded[String(initiativeId)] = !isListGroupExpanded(initiative, index);
    renderBoard();
    const button = document.querySelector(`#list-view [data-action="toggle-list-group"][data-initiative-id="${initiativeId}"]`);
    if (button) button.focus({ preventScroll: true });
  }

  function toggleCompletedPreview() {
    state.completedExpanded = !state.completedExpanded;
    renderBoard();
    const button = $('#board [data-action="toggle-done-column"]');
    if (button) button.focus({ preventScroll: true });
  }

  function initAutoCollapseEmpty() {
    try {
      const stored = localStorage.getItem(AUTO_COLLAPSE_EMPTY_KEY);
      state.autoCollapseEmpty = stored === '1';
    } catch (error) {
      state.autoCollapseEmpty = false;
    }
  }

  function isColumnCollapsed(columnKey, itemCount) {
    if (state.expandedColumns.has(columnKey)) return false;
    if (state.collapsedColumns.has(columnKey)) return true;
    return state.autoCollapseEmpty && itemCount === 0;
  }

  function toggleColumn(columnKey) {
    if (!COLUMNS.some((column) => column.key === columnKey)) return;
    const items = boardColumnItems(COLUMNS.find((column) => column.key === columnKey), visiblePackages());
    if (isColumnCollapsed(columnKey, items.length)) {
      state.collapsedColumns.delete(columnKey);
      state.expandedColumns.add(columnKey);
    } else {
      state.expandedColumns.delete(columnKey);
      state.collapsedColumns.add(columnKey);
    }
    renderBoard();
  }

  function toggleEmptyColumns() {
    const visible = visiblePackages();
    const emptyKeys = COLUMNS
      .filter((column) => boardColumnItems(column, visible).length === 0)
      .map((column) => column.key);
    if (!emptyKeys.length) return;
    const anyCollapsed = emptyKeys.some((key) => isColumnCollapsed(key, 0));
    for (const key of emptyKeys) {
      if (anyCollapsed) {
        state.collapsedColumns.delete(key);
        state.expandedColumns.add(key);
      } else {
        state.expandedColumns.delete(key);
        state.collapsedColumns.add(key);
      }
    }
    state.autoCollapseEmpty = !anyCollapsed;
    try {
      localStorage.setItem(AUTO_COLLAPSE_EMPTY_KEY, state.autoCollapseEmpty ? '1' : '0');
    } catch (error) {
      /* ignore storage failure */
    }
    renderBoard();
  }

  function boardProgressText(visible) {
    const done = visible.filter((pkg) => pkg.status === 'DONE' || pkg.status === 'CANCELLED').length;
    const inDev = visible.filter((pkg) => pkg.status === 'IN_DEV' || pkg.status === 'GATE_CHECKING').length;
    const review = visible.filter((pkg) => pkg.status === 'IN_REVIEW' || pkg.status === 'MERGING').length;
    const blocked = visible.filter((pkg) => pkg.status === 'BLOCKED_ON_HUMAN').length;
    const parts = [`已合入集成分支 ${done}/${visible.length}`];
    if (inDev) parts.push(`${inDev} 开发中`);
    if (review) parts.push(`${review} 待审阅`);
    if (blocked) parts.push(`${blocked} 待裁决`);
    return parts.join(' · ');
  }

  function ensureEmptyColumnsButton(emptyKeys, collapsedCount, listMode) {
    const actions = document.querySelector('.board-head-actions');
    if (!actions) return;
    let btn = $('#toggle-empty-cols-btn');
    if (!btn) {
      btn = document.createElement('button');
      btn.id = 'toggle-empty-cols-btn';
      btn.type = 'button';
      btn.className = 'btn btn--sm btn--ghost toggle-empty-cols-btn';
      btn.dataset.action = 'toggle-empty-columns';
      const viewSwitch = $('#view-switch');
      if (viewSwitch) actions.insertBefore(btn, viewSwitch);
      else actions.appendChild(btn);
    }
    if (listMode || !emptyKeys.length) {
      btn.hidden = true;
      return;
    }
    btn.hidden = false;
    btn.textContent = collapsedCount > 0 ? `已收起 ${collapsedCount} 个空列` : `收起 ${emptyKeys.length} 个空列`;
    btn.title = collapsedCount > 0 ? '点击展开所有空列' : '点击收起所有空列以释放横向空间';
  }

  function renderBoard() {
    const board = $('#board');
    const list = $('#list-view');
    const scroll = $('#board-scroll');
    if (!board || !list) return;
    renderWorkspaceViewControls();
    const filterInitiative = state.filter === null ? null : findInitiative(state.filter);
    const visible = visiblePackages();
    const scopeEmpty = renderScopeEmpty();
    const listMode = state.viewMode === 'list';
    if (scroll) scroll.hidden = scopeEmpty || listMode;
    if (list) list.hidden = scopeEmpty || !listMode;

    const title = $('#board-title');
    if (title) title.textContent = listMode ? 'WBS 列表' : 'WBS 看板';
    const filterLabel = $('#board-filter-label');
    if (filterLabel) {
      filterLabel.textContent = filterInitiative ? boardProgressText(visible) : `${scopeLabel()}需求单`;
    }
    const meta = $('#board-meta');
    if (meta) {
      meta.textContent = `${formatNumber(visible.length)} 个工作包${state.filter === null ? ` · ${formatNumber(inScopeInitiatives().length)} 个需求单` : ''}`;
    }
    const columnCounts = new Map();
    const emptyKeys = [];
    let collapsedEmptyCount = 0;
    for (const column of COLUMNS) {
      const items = boardColumnItems(column, visible);
      columnCounts.set(column.key, items);
      if (!items.length) {
        emptyKeys.push(column.key);
        if (isColumnCollapsed(column.key, 0)) collapsedEmptyCount += 1;
      }
    }
    ensureEmptyColumnsButton(emptyKeys, collapsedEmptyCount, scopeEmpty || listMode);
    if (scopeEmpty) return;
    if (listMode) {
      renderListView(visible);
      return;
    }

    board.style.gridTemplateColumns = COLUMNS
      .map((column) => (isColumnCollapsed(column.key, (columnCounts.get(column.key) || []).length) ? COLLAPSED_COLUMN_WIDTH : 'minmax(210px, 1fr)'))
      .join(' ');
    let columns = new Map();
    for (const columnEl of board.querySelectorAll(':scope > .board-column')) {
      if (columnEl.dataset.column) columns.set(columnEl.dataset.column, columnEl);
    }
    if (columns.size !== COLUMNS.length) {
      // 只有首帧（或列结构变化）才建列骨架；之后一律按 data-package-id 局部 patch。
      board.innerHTML = COLUMNS.map((column) => `<section class="board-column board-column--${column.key}" data-column="${column.key}" aria-labelledby="column-title-${column.key}">
        <header class="column-head">
          <div class="column-title-row">
            <span class="column-mark" aria-hidden="true"></span>
            <h3 class="column-title" id="column-title-${column.key}">${column.title}</h3>
            <span class="column-count" title="该列工作包数量">0</span>
            <button type="button" class="column-collapse-btn" data-action="toggle-column" data-column="${column.key}" aria-expanded="true" aria-label="折叠${column.title}列" title="折叠${column.title}列">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m15 6-6 6 6 6"/></svg>
            </button>
          </div>
          <div class="column-statuses">${column.statuses.map((status) => STATUS[status] || status).join(' · ')}</div>
        </header>
        <div class="column-body"></div>
        ${column.key === 'done' ? '<div class="column-done-footer" hidden></div>' : ''}
      </section>`).join('');
      columns = new Map();
      for (const columnEl of board.querySelectorAll(':scope > .board-column')) {
        columns.set(columnEl.dataset.column, columnEl);
      }
    }

    for (const column of COLUMNS) {
      const columnEl = columns.get(column.key);
      if (!columnEl) continue;
      const items = columnCounts.get(column.key) || [];
      const collapsed = isColumnCollapsed(column.key, items.length);
      columnEl.classList.toggle('is-collapsed', collapsed);
      const count = columnEl.querySelector('.column-count');
      if (count) count.textContent = String(items.length);
      const collapse = columnEl.querySelector('.column-collapse-btn');
      if (collapse) {
        const label = collapsed ? `展开${column.title}列` : `折叠${column.title}列`;
        collapse.setAttribute('aria-expanded', String(!collapsed));
        collapse.setAttribute('aria-label', label);
        collapse.title = label;
      }
      const body = columnEl.querySelector('.column-body');
      if (!body) continue;
      const doneFooter = columnEl.querySelector('.column-done-footer');
      if (!items.length) {
        body.innerHTML = '<div class="column-empty">该列暂无工作包</div>';
        if (doneFooter) {
          doneFooter.innerHTML = '';
          doneFooter.hidden = true;
        }
        continue;
      }
      if (body.querySelector(':scope > .column-empty')) body.innerHTML = '';
      if (column.key === 'done') {
        const shown = state.completedExpanded ? items : items.slice(0, COMPLETED_PREVIEW_LIMIT);
        patchKeyedChildren(
          body,
          shown.map((pkg) => ({ key: pkg.id, html: renderDoneCard(pkg) })),
          'data-package-id',
        );
        if (doneFooter) {
          const remaining = Math.max(0, items.length - COMPLETED_PREVIEW_LIMIT);
          const expand = remaining > 0
            ? `<button type="button" class="btn btn--xs" data-action="toggle-done-column" aria-expanded="${state.completedExpanded}">${state.completedExpanded ? `收起至最新 ${COMPLETED_PREVIEW_LIMIT} 项` : `展开其余 ${formatNumber(remaining)} 项`}</button>`
            : '';
          doneFooter.innerHTML = `${expand}<button type="button" class="btn btn--xs" data-action="set-workspace-view" data-view="list">切到列表查看全部</button>`;
          doneFooter.hidden = false;
        }
      } else {
        patchKeyedChildren(
          body,
          items.map((pkg) => ({ key: pkg.id, html: renderPackageCard(pkg) })),
          'data-package-id',
        );
      }
    }
  }

  function renderPackageCard(pkg) {
    const initiative = findInitiative(pkg.initiative_id);
    const isPaused = pkg.status === 'PAUSED';
    const isTerminal = pkg.status === 'DONE' || pkg.status === 'CANCELLED';
    const selected = state.selectedPackageId === pkg.id;
    const deps = Array.isArray(pkg.depends_on) ? pkg.depends_on : [];
    const dependencyHtml = deps.length
      ? `<span class="pkg-deps-label">前置依赖</span>${deps.map((code) => `<span class="dep-chip">${esc(code)}</span>`).join('')}`
      : '<span class="pkg-deps-label">无前置依赖</span>';

    let control = '';
    if (!isTerminal) {
      if (isPaused) {
        const canResume = initiative && initiative.status === 'ACTIVE';
        control = `<button type="button" class="btn btn--xs ${canResume ? 'btn--primary' : 'btn--ghost-danger'}" data-action="resume-package" data-package-id="${pkg.id}" ${canResume ? '' : 'disabled'} title="${canResume ? '恢复该工作包' : '需先恢复所属需求单'}">${ICONS.play}恢复</button>`;
      } else {
        control = `<button type="button" class="btn btn--xs btn--danger-ghost" data-action="pause-package" data-package-id="${pkg.id}" title="暂停该工作包（5 秒内可撤销；不是全局急停）">${ICONS.pause}暂停</button>`;
      }
    }

    const pauseSource = pkg.status === 'PAUSED' && STATUS[pkg.paused_from]
      ? `<span class="pkg-substate">暂停自「${esc(STATUS[pkg.paused_from])}」</span>`
      : '';
    const riskBadge = pkg.is_high_risk
      ? `<span class="risk-badge">${ICONS.warning}高风险${pkg.high_risk_released ? ' · 已放行' : ''}</span>`
      : '';

    const showInitiativeCode = state.filter === null;
    const footerHtml = showInitiativeCode || control
      ? `<div class="pkg-foot">${showInitiativeCode ? `<span class="pkg-initiative" title="所属需求单">${esc(initiative ? initiative.code : `#${pkg.initiative_id}`)}</span>` : '<span class="pkg-foot-spacer"></span>'}${control}</div>`
      : '';

    return `<article class="pkg-card ${pkg.is_high_risk ? 'pkg-card--risk' : ''} ${selected ? 'is-selected' : ''}" data-action="open-package" data-package-id="${pkg.id}" tabindex="0" aria-label="打开工作包 ${esc(pkg.code)}：${esc(pkg.title)}">
      <div class="pkg-top">
        <span class="pkg-code">${esc(pkg.code)}</span>
        ${statusPill(pkg.status)}
      </div>
      <h4 class="pkg-title" title="${esc(pkg.title)}">${esc(pkg.title)}</h4>
      ${riskBadge || pauseSource ? `<div class="pkg-tags">${riskBadge}${pauseSource}</div>` : ''}
      <div class="pkg-stats">
        <span class="pkg-stat">推进轮 <strong>${formatNumber(pkg.review_round || 0)}</strong></span>
        <span class="pkg-stat ${pkg.gate_failures ? 'is-warn' : ''}">门禁失败 <strong>${formatNumber(pkg.gate_failures || 0)}</strong></span>
        <span class="pkg-stat ${pkg.conflict_retries ? 'is-warn' : ''}">冲突重试 <strong>${formatNumber(pkg.conflict_retries || 0)}</strong></span>
      </div>
      <div class="pkg-deps">${dependencyHtml}</div>
      ${footerHtml}
    </article>`;
  }

  /* ------------------------------------------------------------------ */
  /* 渲染：工作包详情抽屉                                                */
  /* ------------------------------------------------------------------ */

  function renderDrawer() {
    const dialog = $('#detail-drawer');
    if (!dialog) return;
    if (state.selectedInitiativeDetailId !== null && state.selectedPackageId === null) {
      const initiative = findInitiative(state.selectedInitiativeDetailId);
      if (!initiative) {
        closeDrawer();
        return;
      }
      renderInitiativeDrawer(dialog, initiative);
      return;
    }
    const packageId = state.selectedPackageId;
    if (packageId === null) return;
    const pkg = findPackage(packageId);
    if (!pkg) {
      closeDrawer();
      return;
    }
    const activeTab = DRAWER_TAB_KEYS.has(state.detailTab) ? state.detailTab : 'overview';
    const initiative = findInitiative(pkg.initiative_id);
    if (activeTab === 'blueprint' && initiative && initiative.blueprint_markdown === undefined) {
      ensureInitiativeDetail(initiative.id);
    }
    const previous = $('#drawer-body');
    const sameView = dialog.open
      && dialog.dataset.packageId === String(packageId)
      && dialog.dataset.tab === activeTab;
    const previousScroll = sameView && previous ? previous.scrollTop : 0;
    const detail = state.detail && state.detail.packageId === packageId ? state.detail : null;

    let bodyContent;
    if (!detail) {
      bodyContent = '<div class="detail-skeleton" aria-label="正在加载工作包详情"><span></span><span></span><span></span><span></span></div>';
    } else if (detail.error && !Array.isArray(detail.timeline)) {
      bodyContent = detailErrorHtml(detail.error);
    } else {
      const errorBlock = detail.error ? detailErrorHtml(detail.error) : '';
      bodyContent = `${errorBlock}${renderDetailTab(activeTab, pkg, initiative, detail)}`;
    }

    const html = `${renderDrawerHeader(pkg, initiative)}${renderDrawerTabs(activeTab)}<div class="drawer-body" id="drawer-body" role="tabpanel" aria-labelledby="drawer-tab-${activeTab}" tabindex="-1">${bodyContent}</div>`;
    // 内容无变化时不重写抽屉 DOM，保留滚动位置、焦点与文本划选。
    if (dialog.__ahDrawerHtml === html
      && dialog.dataset.packageId === String(packageId)
      && dialog.dataset.initiativeId === ''
      && dialog.dataset.tab === activeTab) {
      return;
    }
    withPreservedInteraction(() => {
      dialog.innerHTML = html;
    });
    dialog.dataset.packageId = String(packageId);
    dialog.dataset.initiativeId = '';
    dialog.dataset.tab = activeTab;
    dialog.__ahDrawerHtml = html;
    const next = $('#drawer-body');
    if (next) next.scrollTop = previousScroll;
  }

  function renderInitiativeDrawer(dialog, initiative) {
    const previous = $('#drawer-body');
    const sameView = dialog.open && dialog.dataset.initiativeId === String(initiative.id) && !dialog.dataset.packageId;
    const previousScroll = sameView && previous ? previous.scrollTop : 0;
    const pkgs = state.packages.filter((p) => p.initiative_id === initiative.id);
    const doneCount = pkgs.filter((p) => p.status === 'DONE' || p.status === 'CANCELLED').length;
    const devCount = pkgs.filter((p) => p.status === 'IN_DEV' || p.status === 'GATE_CHECKING').length;
    const reviewCount = pkgs.filter((p) => p.status === 'IN_REVIEW' || p.status === 'MERGING').length;
    const usage = usageOfInitiative(initiative.id);
    const totalSummary = usage && usage.total ? usage.total : EMPTY_USAGE_SUMMARY;
    const canAdjustConcurrency = initiative.status === 'ACTIVE' || initiative.status === 'PAUSED';
    const isTerminalInit = initiative.status === 'COMPLETED' || initiative.status === 'CANCELLED';
    const syncBusy = Boolean(state.usageSyncBusy[initiative.id]);
    const initiativeTechInfo = [
      `initiative_id: ${initiative.id}`,
      `code: ${initiative.code}`,
      `status: ${initiative.status}`,
      `项目仓库地址 repo_path: ${initiative.repo_path || ''}`,
      `base_branch: ${initiative.base_branch || ''}`,
      `integration_branch: ${initiative.integration_branch || ''}`,
      `blueprint_version: ${initiative.blueprint_version}`,
      `profile_id: ${initiative.profile_id || ''}`,
      `delivery_harnesses: ${JSON.stringify(initiative.delivery_harnesses || [])}`,
    ].join('\n');
    const wpRows = pkgs.length
      ? pkgs.map((p) => `<button type="button" class="init-wp-row" data-action="open-package" data-package-id="${p.id}">
          <span class="mono init-wp-code">${esc(p.code)}</span>
          ${statusPill(p.status)}
          <span class="init-wp-title">${esc(p.title)}</span>
          <span class="mono init-wp-time">${esc(formatTime(p.updated_at, true))}</span>
        </button>`).join('')
      : '<p class="empty-note">尚未创建工作包。</p>';

    const html = `<header class="drawer-head">
      <div class="drawer-heading">
        <span class="eyebrow">需求单详情</span>
        <h2 id="drawer-title" class="drawer-title"><span class="mono">${esc(initiative.code)}</span> ${esc(initiative.title)}</h2>
        <div class="drawer-meta">
          ${initiativeStatusBadge(initiative)}
          <span class="badge ${initiative.blueprint_locked ? 'badge--accent' : 'badge--warn'}">蓝图 v${formatNumber(initiative.blueprint_version)} · ${initiative.blueprint_locked ? '已锁定' : '未锁定'}</span>
          <span>创建于 ${esc(formatTime(initiative.created_at))}</span>
          ${isTerminalInit ? `<button type="button" class="btn btn--xs btn--ghost init-meta-action" data-action="cleanup-dsh-sessions" data-initiative-id="${initiative.id}" title="批量归档或删除该需求单在 DSH 中产生的历史会话">清理 DSH 会话</button>` : ''}
        </div>
      </div>
      <button type="button" class="icon-btn drawer-close" data-action="close-drawer" aria-label="关闭需求详情" title="关闭（Esc）">${ICONS.close}</button>
    </header>
    <div class="drawer-body" id="drawer-body" tabindex="-1">
      <section class="detail-section" aria-label="需求元信息">
        <div class="init-meta-grid">
          <div class="init-meta-item init-meta-item--wide">
            <span class="field-label">项目仓库地址</span>
            <div class="init-meta-value-row">
              <code class="init-meta-code">${esc(initiative.repo_path || '未设置')}</code>
              ${hasText(initiative.repo_path) ? `<button type="button" class="copy-btn" data-action="copy-text" data-copy="${esc(initiative.repo_path)}" aria-label="复制项目路径" title="复制项目路径">${ICONS.copy}</button>` : ''}
            </div>
          </div>
          <div class="init-meta-item">
            <span class="field-label">分支流向</span>
            <code class="init-meta-code">${esc(initiative.base_branch)} → ${esc(initiative.integration_branch)}</code>
          </div>
          <div class="init-meta-item">
            <span class="field-label">并发上限 / 进度</span>
            <div class="init-meta-value-row">
              <span class="init-meta-strong">并发 ${formatNumber(initiative.max_concurrency)} · 完成 ${doneCount}/${pkgs.length}${devCount ? ` · 开发 ${devCount}` : ''}${reviewCount ? ` · 审阅 ${reviewCount}` : ''}</span>
              ${canAdjustConcurrency ? `<button type="button" class="btn btn--xs btn--ghost init-meta-action" data-action="edit-max-concurrency" data-initiative-id="${initiative.id}" title="调整并发上限">调整</button>` : ''}
            </div>
          </div>
          <div class="init-meta-item">
            <span class="field-label">累计消耗（双席）</span>
            <div class="init-meta-value-row">
              <span class="init-meta-strong mono">${esc(formatTokenCompact(totalSummary.total_tokens || 0))} Token · 缓存命中率 ${esc(formatCacheRate(usage ? totalSummary : null))}</span>
              <button type="button" class="btn btn--xs btn--ghost init-meta-action" data-action="sync-architect-usage" data-initiative-id="${initiative.id}"${syncBusy ? ' disabled aria-busy="true"' : ''} title="只读扫描 Antigravity 日志并同步审阅席 Token">${syncBusy ? '同步中…' : '同步'}</button>
            </div>
          </div>
          <div class="init-meta-item">
            <span class="field-label">最近更新</span>
            <span class="init-meta-strong mono">${esc(formatTime(initiative.updated_at))}</span>
          </div>
        </div>
      </section>
      ${renderBlueprintSection(initiative)}
      <section class="detail-section" aria-label="关联工作包">
        <div class="detail-section-head">
          <h3>关联工作包</h3>
          <span class="detail-count">${pkgs.length} 个</span>
        </div>
        <div class="init-wp-list">${wpRows}</div>
      </section>
      ${renderTechInfoDetails(initiativeTechInfo, '技术信息')}
    </div>`;
    if (dialog.__ahDrawerHtml === html
      && dialog.dataset.initiativeId === String(initiative.id)
      && !dialog.dataset.packageId
      && dialog.dataset.tab === '') {
      return;
    }
    withPreservedInteraction(() => {
      dialog.innerHTML = html;
    });
    dialog.dataset.packageId = '';
    dialog.dataset.initiativeId = String(initiative.id);
    dialog.dataset.tab = '';
    dialog.__ahDrawerHtml = html;
    const next = $('#drawer-body');
    if (next) next.scrollTop = previousScroll;
  }

  function detailErrorHtml(message) {
    return `<div class="detail-error"><strong>工作包详情加载失败</strong><span>${esc(message)}</span><button type="button" class="btn btn--sm" data-action="retry-detail">重试加载</button></div>`;
  }

  // 可复制的「技术信息」折叠区：默认人话视图只显示中文业务名，枚举码与内部字段名收在这里。
  function renderTechInfoDetails(text, label = '技术信息') {
    const content = String(text ?? '');
    if (!content) return '';
    const title = `${label}`;
    return `<details class="decision-tech wp-tech-info"><summary>${esc(title)}</summary><div class="decision-tech-body"><button type="button" class="btn btn--xs btn--ghost decision-tech-copy" data-action="copy-text" data-copy="${esc(content)}" title="复制${esc(title)}">${ICONS.copy}<span>复制${esc(title)}</span></button><pre class="code-block">${esc(content)}</pre></div></details>`;
  }

  function renderDrawerHeader(pkg, initiative) {
    return `<header class="drawer-head">
      <div class="drawer-heading">
        <span class="eyebrow">工作包详情</span>
        <h2 id="drawer-title" class="drawer-title"><span class="mono">${esc(pkg.code)}</span> ${esc(pkg.title)}</h2>
        <div class="drawer-meta">
          ${statusPill(pkg.status)}
          ${initiative ? `<span class="code-tag">${esc(initiative.code)}</span>` : ''}
          ${pkg.is_high_risk ? `<span class="badge badge--warn">高风险${pkg.high_risk_released ? ' · 已放行' : ''}</span>` : ''}
          <span>更新于 ${esc(formatTime(pkg.updated_at))}</span>
        </div>
      </div>
      <button type="button" class="icon-btn drawer-close" data-action="close-drawer" aria-label="关闭工作包详情" title="关闭（Esc）">${ICONS.close}</button>
    </header>`;
  }

  function renderDrawerTabs(activeTab) {
    return `<div class="drawer-tabs" role="tablist" aria-label="工作包详情分区">
      ${DRAWER_TABS.map((tab) => `<button type="button" role="tab" id="drawer-tab-${tab.key}" class="drawer-tab${tab.key === activeTab ? ' is-active' : ''}" data-action="drawer-tab" data-tab="${tab.key}" aria-selected="${tab.key === activeTab ? 'true' : 'false'}" aria-controls="drawer-body" tabindex="${tab.key === activeTab ? '0' : '-1'}">${tab.label}</button>`).join('')}
    </div>`;
  }

  function setDrawerTab(tab) {
    if (!DRAWER_TAB_KEYS.has(tab) || state.selectedPackageId === null) return;
    state.detailTab = tab;
    renderDrawer();
    const body = $('#drawer-body');
    if (body) body.scrollTop = 0;
    const button = document.getElementById(`drawer-tab-${tab}`);
    if (button) button.focus({ preventScroll: true });
  }

  function renderDetailTab(tab, pkg, initiative, detail) {
    switch (tab) {
      case 'blueprint':
        return renderBlueprintSection(initiative);
      case 'timeline':
        return renderTimelineSection(detail.timeline || []);
      case 'sessions':
        return renderSessionsSection(detail);
      case 'handoffs':
        return renderHandoffsSection(detail.handoffs || []);
      case 'overview':
      default:
        return renderOverviewSection(pkg, initiative);
    }
  }

  function renderPackageUsageSection(pkg) {
    const usage = usageOfInitiative(pkg.initiative_id);
    const busy = Boolean(state.usageSyncBusy[pkg.initiative_id]);
    const syncButton = `<button type="button" class="btn btn--xs usage-sync-btn" data-action="sync-architect-usage" data-initiative-id="${pkg.initiative_id}"${busy ? ' disabled aria-busy="true"' : ''} title="只读解析审阅席日志，把 Token 消耗幂等写入双席账本">${busy ? '同步中…' : '同步审阅席 Token'}</button>`;
    if (!usage) {
      const error = state.usageErrors && state.usageErrors[pkg.initiative_id];
      return `<section class="detail-section usage-detail" aria-label="双席 Token 账本">
        <div class="detail-section-head">
          <h3>双席 Token 账本</h3>
          <span class="badge">累计消耗 ≠ 当前上下文水位</span>
          ${syncButton}
        </div>
        <p class="empty-note">${error ? `读取 Token 账本失败：${esc(error)}` : '正在读取双席 Token 账本…'}</p>
      </section>`;
    }
    const wp = usageForPackage(usage, pkg.id);
    const total = wp && wp.total ? wp.total : EMPTY_USAGE_SUMMARY;
    const architect = wp && wp.architect ? wp.architect : EMPTY_USAGE_SUMMARY;
    const lead = wp && wp.lead ? wp.lead : EMPTY_USAGE_SUMMARY;
    const overhead = usage.initiative_overhead || EMPTY_USAGE_SUMMARY;
    const buckets = (summary) => esc(usageBucketsText(summary));
    return `<section class="detail-section usage-detail" aria-label="双席 Token 账本">
      <div class="detail-section-head">
        <h3>双席 Token 账本</h3>
        <span class="detail-count">${wp ? '已按工作包归因' : '暂无账本记录'}</span>
        ${syncButton}
      </div>
      <div class="usage-detail-grid usage-detail-grid--compact">
        <div class="usage-detail-card usage-detail-card--compact" title="${buckets(total)}">
          <span class="field-label">累计消耗</span>
          <strong class="usage-detail-total">${formatNumber(total.total_tokens || 0)}</strong>
          <span class="usage-detail-buckets">4 桶合计</span>
        </div>
        <div class="usage-detail-card usage-detail-card--compact" title="${buckets(architect)}">
          <span class="field-label">审阅席</span>
          <strong class="usage-detail-total">${formatNumber(architect.total_tokens || 0)}</strong>
          <span class="usage-detail-buckets">${formatNumber(architect.turns_count || 0)} 轮</span>
        </div>
        <div class="usage-detail-card usage-detail-card--compact" title="${buckets(lead)}">
          <span class="field-label">交付席</span>
          <strong class="usage-detail-total">${formatNumber(lead.total_tokens || 0)}</strong>
          <span class="usage-detail-buckets">${formatNumber(lead.turns_count || 0)} 轮</span>
        </div>
        <div class="usage-detail-card usage-detail-card--compact">
          <span class="field-label">缓存命中率</span>
          <strong class="usage-detail-total">${esc(formatCacheRate(total))}</strong>
          <span class="usage-detail-buckets">缓存读 ÷（输入 + 缓存读 + 缓存写）</span>
        </div>
      </div>
      <div class="usage-detail-foot">
        <span class="usage-foot-item">峰值上下文水位 <strong class="mono">${formatNumber(total.context_peak_tokens || 0)}</strong></span>
        <span class="usage-foot-sep" aria-hidden="true">·</span>
        <span class="usage-foot-item" title="${buckets(overhead)}">公共开销（需求级）<strong class="mono">${formatNumber(overhead.total_tokens || 0)}</strong></span>
        <span class="usage-foot-note">累计消耗 ≠ 当前上下文水位（实时水位见「会话链」）</span>
      </div>
    </section>`;
  }

  function renderOverviewSection(pkg, initiative) {
    const boundary = (value) => (hasText(value) ? renderMarkdown(value) : '<p class="empty-note">未填写。</p>');
    const gateCount = Number(pkg.gate_failures || 0);
    const conflictCount = Number(pkg.conflict_retries || 0);
    const pkgTechInfo = [
      `work_package_id: ${pkg.id}`,
      `code: ${pkg.code}`,
      `status: ${pkg.status}`,
      `verify_cmd: ${pkg.verify_cmd || 'null'}`,
      `scope:`,
      pkg.scope || '（空）',
      `non_goals:`,
      pkg.non_goals || '（空）',
      `branch_name: ${pkg.branch_name || 'null'}`,
      `worktree_path: ${pkg.worktree_path || 'null'}`,
      `depends_on: ${JSON.stringify(pkg.depends_on || [])}`,
    ].join('\n');
    const riskChip = pkg.is_high_risk
      ? `<span class="wp-kpi-sep" aria-hidden="true">·</span><span class="wp-kpi-item"><span class="badge badge--warn">${pkg.high_risk_released ? '高风险 · 已放行' : '高风险 · 待放行'}</span></span>`
      : '';
    const hasRuntime = hasText(pkg.branch_name) || hasText(pkg.worktree_path);
    const runtimeHtml = hasRuntime
      ? `<div class="wp-runtime-strip">
          <span class="wp-rt-item"><span class="wp-rt-k">分支</span><code>${esc(pkg.branch_name || '未绑定')}</code>${hasText(pkg.branch_name) ? `<button type="button" class="copy-btn wp-rt-copy" data-action="copy-text" data-copy="${esc(pkg.branch_name)}" title="复制临时分支" aria-label="复制临时分支">${ICONS.copy}</button>` : ''}</span>
          <span class="wp-rt-item"><span class="wp-rt-k">Worktree</span><code>${esc(pkg.worktree_path || '未创建')}</code>${hasText(pkg.worktree_path) ? `<button type="button" class="copy-btn wp-rt-copy" data-action="copy-text" data-copy="${esc(pkg.worktree_path)}" title="复制 Worktree 路径" aria-label="复制 Worktree 路径">${ICONS.copy}</button>` : ''}</span>
          <span class="wp-rt-item wp-rt-item--time"><span class="wp-rt-k">最后心跳</span><code>${esc(formatTime(pkg.last_heartbeat_at))}</code></span>
        </div>`
      : `<div class="wp-runtime-strip wp-runtime-strip--empty">
          <span>${pkg.status === 'DONE' || pkg.status === 'CANCELLED' ? '临时分支与 Worktree 已清理' : '尚未创建 Worktree'}</span>
          <span class="wp-kpi-sep" aria-hidden="true">·</span>
          <span>最后心跳 <code class="mono">${esc(formatTime(pkg.last_heartbeat_at))}</code></span>
        </div>`;
    const verifyBlock = hasText(pkg.verify_cmd)
      ? `<div class="verify-cmd-box">
          <div class="verify-cmd-head">
            <span class="field-label">验收命令</span>
            <button type="button" class="btn btn--xs btn--ghost verify-cmd-copy" data-action="copy-text" data-copy="${esc(pkg.verify_cmd)}" title="复制验收命令">${ICONS.copy}<span>复制</span></button>
          </div>
          <pre class="verify-cmd-pre"><code>${esc(pkg.verify_cmd)}</code></pre>
        </div>`
      : `<div class="verify-cmd-box verify-cmd-box--empty">
          <span class="field-label">验收命令</span>
          <span class="empty-note">未配置验收命令</span>
        </div>`;
    return `<section class="detail-section wp-overview" aria-label="工作包概况">
      ${hasText(pkg.description) ? `<div class="detail-description">${renderMarkdown(pkg.description)}</div>` : ''}
      <div class="wp-kpi-strip" role="group" aria-label="执行计数">
        <span class="wp-kpi-item"><span class="wp-kpi-k">推进轮</span><strong class="mono">${formatNumber(pkg.review_round || 0)}</strong></span>
        <span class="wp-kpi-sep" aria-hidden="true">·</span>
        <span class="wp-kpi-item"><span class="wp-kpi-k">门禁失败</span><strong class="mono${gateCount > 0 ? ' is-danger' : ''}">${formatNumber(gateCount)}</strong></span>
        <span class="wp-kpi-sep" aria-hidden="true">·</span>
        <span class="wp-kpi-item"><span class="wp-kpi-k">冲突重试</span><strong class="mono${conflictCount > 0 ? ' is-warn' : ''}">${formatNumber(conflictCount)}</strong></span>
        ${riskChip}
      </div>
      ${runtimeHtml}
      <div class="boundary-grid boundary-grid--pair">
        <div class="boundary-card boundary-card--scope"><span class="field-label">改动边界</span>${boundary(pkg.scope)}</div>
        <div class="boundary-card boundary-card--nongoals"><span class="field-label">禁止触碰</span>${boundary(pkg.non_goals)}</div>
      </div>
      ${verifyBlock}
      ${renderTechInfoDetails(pkgTechInfo)}
      ${renderPackageUsageSection(pkg)}
    </section>`;
  }

  function renderBlueprintSection(initiative) {
    if (!initiative) {
      return `<section class="detail-section" aria-label="蓝图">
        <div class="detail-section-head"><h3>所属需求单蓝图</h3></div>
        <p class="empty-note">未找到所属需求单，无法展示蓝图。</p>
      </section>`;
    }
    const loading = Boolean(state.initiativeDetailsLoading[initiative.id]) && initiative.blueprint_markdown === undefined;
    const locked = Boolean(initiative.blueprint_locked);
    const active = initiative.status === 'ACTIVE';
    const canEdit = !locked && active;
    const hasBp = hasText(initiative.blueprint_markdown);
    const canLock = canEdit && hasBp;
    let actions = '';
    if (!locked) {
      const disabledAttr = canEdit ? '' : 'disabled';
      const editTitle = canEdit ? '修订未锁定的蓝图' : '需求单不在进行中，不能修订蓝图';
      const lockTitle = canLock
        ? '锁定蓝图并进入调度'
        : (!active ? editTitle : '蓝图正文为空，请先编辑蓝图');
      actions = `<div class="section-actions">
        <button type="button" class="btn btn--sm btn--primary" data-action="edit-blueprint" data-initiative-id="${initiative.id}" ${disabledAttr} title="${esc(editTitle)}">${ICONS.edit}编辑蓝图</button>
        <button type="button" class="btn btn--sm" data-action="lock-blueprint" data-initiative-id="${initiative.id}" ${canLock ? '' : 'disabled'} title="${esc(lockTitle)}">${ICONS.lock}锁定蓝图</button>
      </div>`;
    }
    let bodyHtml;
    if (loading) {
      bodyHtml = '<div class="detail-skeleton" aria-label="正在加载蓝图正文"><span></span><span></span><span></span></div>';
    } else if (hasBp) {
      bodyHtml = state.blueprintRawMode
        ? `<pre class="blueprint-text">${esc(initiative.blueprint_markdown)}</pre>`
        : `<div class="blueprint-rendered">${renderMarkdown(initiative.blueprint_markdown)}</div>`;
    } else {
      bodyHtml = '<div class="blueprint-empty">（蓝图正文为空）</div>';
    }
    const bpTools = hasBp
      ? `<button type="button" class="btn btn--xs btn--ghost push-right" data-action="toggle-blueprint-raw" title="切换 Markdown 渲染 / 源码视图">${ICONS.code}<span>${state.blueprintRawMode ? '渲染视图' : '查看源码'}</span></button>
         <button type="button" class="btn btn--xs btn--ghost" data-action="copy-blueprint" data-initiative-id="${initiative.id}" title="复制蓝图 Markdown 原文">${ICONS.copy}<span>复制</span></button>`
      : `<span class="badge push-right">${esc(initiativeStatusLabel(initiative))}</span>`;
    return `<section class="detail-section" aria-label="所属需求单蓝图">
      <div class="detail-section-head">
        <h3>需求蓝图</h3>
        <span class="badge ${locked ? 'badge--accent' : 'badge--warn'}">${locked ? '已锁定 · 只读' : '未锁定 · 可修订'}</span>
        <span class="detail-count">${esc(initiative.code)} · v${formatNumber(initiative.blueprint_version)}</span>
        ${bpTools}
      </div>
      ${bodyHtml}
      ${actions}
    </section>`;
  }

  function renderTimelineSection(timeline) {
    const ordered = timeline.slice().sort((a, b) => Number(b.id) - Number(a.id));
    const items = ordered.length
      ? ordered.map(renderTimelineItem).join('')
      : '<p class="empty-note">这个工作包还没有时间轴事件。</p>';
    return `<section class="detail-section" aria-label="工作包时间轴">
      <div class="detail-section-head">
        <h3>时间轴</h3>
        <span class="detail-count">${ordered.length} 条</span>
        ${ordered.length ? '<span class="badge push-right">最新在前</span>' : ''}
      </div>
      <div class="timeline-list">${items}</div>
    </section>`;
  }

  function timelineAutoOpen(event) {
    const meta = EVENT_META[event.event_type] || [event.event_type || '事件', 'neutral'];
    return meta[1] === 'danger' || TIMELINE_OPEN_EVENT_TYPES.has(event.event_type);
  }

  function timelineSummaryText(event, payload) {
    const parts = [];
    if (payload.from !== undefined || payload.to !== undefined) {
      const from = STATUS[payload.from] || payload.from;
      const to = STATUS[payload.to] || payload.to;
      if (payload.from !== undefined && payload.to !== undefined) parts.push(`${from} → ${to}`);
      else parts.push(String(payload.from !== undefined ? from : to));
    }
    const candidates = [payload.summary, payload.comment, payload.detail, payload.reason, payload.title, payload.description, payload.message];
    const text = candidates.find((value) => hasText(value));
    if (hasText(text)) parts.push(clipText(humanizeDurations(text), 56));
    if (payload.failures !== undefined && payload.failures !== null) parts.push(`连续失败 ${formatNumber(payload.failures)}`);
    if (hasText(payload.work_package_code)) parts.push(payload.work_package_code);
    return parts.join(' · ');
  }

  // 长输出先截断展示，点击「展开查看全部」再看完整内容。
  function renderLongCodeBlock(text, limit = TIMELINE_TEXT_LIMIT) {
    const content = String(text ?? '');
    if (!content) return '<span class="empty-note">（无输出）</span>';
    if (content.length <= limit) return `<pre class="code-block">${esc(content)}</pre>`;
    const head = content.slice(0, limit);
    return `<pre class="code-block timeline-clipped">${esc(head)}…</pre><details class="inline-details timeline-more"><summary>展开查看全部（共 ${formatNumber(content.length)} 字符）</summary><pre class="code-block">${esc(content)}</pre></details>`;
  }

  function renderTimelineItem(event) {
    const meta = EVENT_META[event.event_type] || [event.event_type || '事件', 'neutral'];
    const payloadObject = event.payload && typeof event.payload === 'object' ? event.payload : {};
    const autoOpen = timelineAutoOpen(event);
    const excerpt = timelineSummaryText(event, payloadObject);
    let payload;
    try {
      payload = JSON.stringify(event.payload ?? {}, null, 2);
    } catch (error) {
      payload = String(event.payload);
    }
    const bodyHtml = renderTimelineBody(event);
    const hasRichBody = hasText(bodyHtml);
    return `<article class="timeline-item timeline-item--compact tone--${meta[1]}" data-event-id="${event.id}" data-event-type="${esc(event.event_type)}">
      <div class="timeline-rail" aria-hidden="true"><span class="timeline-dot"></span></div>
      <details class="timeline-card timeline-card--compact timeline-event"${autoOpen ? ' open' : ''}>
        <summary class="timeline-summary">
          <span class="timeline-title-line">
            <strong class="timeline-label">${esc(meta[0])}</strong>
            <span class="actor-pill actor-pill--${esc(event.actor || 'system')}">${esc(actorLabel(event.actor))}</span>
            ${excerpt ? `<span class="timeline-excerpt">${esc(excerpt)}</span>` : ''}
          </span>
          <time class="timeline-time" datetime="${esc(isoTime(event.created_at))}" title="${esc(formatTime(event.created_at))}">${esc(formatTime(event.created_at, true))}</time>
        </summary>
        <div class="timeline-expanded">
          ${hasRichBody ? `<div class="event-body event-body--compact">${bodyHtml}</div>` : ''}
          <details class="raw-payload raw-payload--compact"><summary>原始载荷</summary><pre class="code-block">${esc(payload)}</pre></details>
        </div>
      </details>
    </article>`;
  }

  function eventField(label, html) {
    return `<div class="event-field"><span class="field-label">${esc(label)}</span>${html}</div>`;
  }

  function renderTransition(payload) {
    if (payload.from === undefined && payload.to === undefined) return '';
    return `<div class="transition-line">${payload.from !== undefined ? tokenPill(payload.from) : ''}${payload.from !== undefined && payload.to !== undefined ? '<span class="transition-arrow">→</span>' : ''}${payload.to !== undefined ? tokenPill(payload.to) : ''}</div>`;
  }

  function renderTimelineBody(event) {
    const payload = event.payload && typeof event.payload === 'object' ? event.payload : {};
    const transition = renderTransition(payload);
    switch (event.event_type) {
      case 'submission_received':
        return transition + renderSubmission(payload);
      case 'gate_failed':
        return transition + renderGateFailed(payload);
      case 'gate_passed':
        return transition + renderGatePassed(payload);
      case 'review_rejected':
        return transition + renderReviewRejected(payload);
      case 'review_approved':
        return transition + renderReviewApproved(payload);
      case 'merge_conflict':
        return transition + renderMergeConflict(payload);
      case 'decision_created':
        return renderDecisionCreated(payload);
      case 'decision_resolved':
        return renderDecisionResolved(payload);
      case 'decision_escalated_to_human':
        return renderDecisionEscalated(payload);
      case 'blueprint_updated':
        return renderBlueprintUpdated(payload);
      default:
        return transition + renderGenericPayload(payload);
    }
  }

  function renderSubmission(payload) {
    const chunks = [];
    if (hasText(payload.summary)) chunks.push(`<p class="event-summary">${esc(payload.summary)}</p>`);
    const chips = [];
    if (typeof payload.passed === 'boolean') {
      chips.push(`<span class="chip ${payload.passed ? 'chip--ok' : 'chip--bad'}">${payload.passed ? '门禁通过' : '门禁未通过'}</span>`);
    }
    if (typeof payload.clean === 'boolean') {
      chips.push(`<span class="chip ${payload.clean ? 'chip--ok' : 'chip--bad'}">${payload.clean ? '工作区干净' : '工作区有未提交改动'}</span>`);
    }
    if (typeof payload.commit_count === 'number') {
      chips.push(`<span class="chip ${payload.commit_count > 0 ? '' : 'chip--bad'}">新提交 ${formatNumber(payload.commit_count)} 个</span>`);
    }
    if (chips.length) chunks.push(`<div class="evidence-chips">${chips.join('')}</div>`);

    const fields = [];
    const reasons = Array.isArray(payload.failure_reasons) ? payload.failure_reasons : [];
    if (reasons.length) {
      fields.push(eventField('失败原因', `<ul class="inline-list">${reasons.map((reason) => `<li class="chip chip--bad">${esc(reason)}</li>`).join('')}</ul>`));
    }
    fields.push(eventField('改动统计', hasText(payload.diff_stat) ? renderLongCodeBlock(payload.diff_stat) : '<p class="empty-note">没有改动统计。</p>'));
    if (hasText(payload.verify_cmd)) {
      fields.push(eventField('验收命令', `<code class="inline-code">${esc(payload.verify_cmd)}</code>`));
      const exit = payload.verify_exit_code;
      const exitHtml = exit === 0
        ? '<span class="chip chip--ok">0 · 通过</span>'
        : `<span class="chip chip--bad">${exit === null || exit === undefined ? '未记录退出码' : esc(String(exit))}</span>`;
      fields.push(eventField('退出码', exitHtml));
      fields.push(eventField('验收输出', hasText(payload.verify_output) ? renderLongCodeBlock(payload.verify_output) : '<p class="empty-note">（无输出）</p>'));
    } else {
      fields.push(eventField('验收命令', '<span class="empty-note">未配置验收命令。</span>'));
    }
    if (hasText(payload.diff_preview)) {
      fields.push(`<details class="inline-details"><summary>查看 diff 预览${payload.diff_truncated ? '（已截断）' : ''}</summary>${renderLongCodeBlock(payload.diff_preview)}</details>`);
    }
    chunks.push(`<div class="event-fields">${fields.join('')}</div>`);
    return chunks.join('');
  }

  function renderGateFailed(payload) {
    const chunks = [];
    if (hasText(payload.summary)) chunks.push(`<p class="event-summary">${esc(payload.summary)}</p>`);
    const chips = [];
    if (payload.failures !== undefined && payload.failures !== null) {
      chips.push(`<span class="chip chip--bad">连续失败 ${esc(formatNumber(payload.failures))}${payload.max_gate_retries !== undefined && payload.max_gate_retries !== null ? ` / ${esc(formatNumber(payload.max_gate_retries))}` : ''}</span>`);
    }
    if (chips.length) chunks.push(`<div class="evidence-chips">${chips.join('')}</div>`);
    return chunks.join('');
  }

  function renderGatePassed(payload) {
    const chunks = [];
    if (hasText(payload.summary)) chunks.push(`<p class="event-summary">${esc(payload.summary)}</p>`);
    const chips = [];
    if (payload.review_round !== undefined && payload.review_round !== null) chips.push(`<span class="chip chip--ok">进入第 ${esc(formatNumber(payload.next_round ?? payload.review_round))} 轮审阅</span>`);
    if (chips.length) chunks.push(`<div class="evidence-chips">${chips.join('')}</div>`);
    return chunks.join('');
  }

  function renderReviewRejected(payload) {
    const chunks = [];
    chunks.push(eventField('审阅意见', hasText(payload.comment) ? `<blockquote class="quote-block">${esc(payload.comment)}</blockquote>` : '<span class="empty-note">审阅席未填写意见。</span>'));
    const chips = [];
    if (payload.review_round !== undefined && payload.review_round !== null) chips.push(`<span class="chip">推进轮 ${esc(formatNumber(payload.review_round))}</span>`);
    if (payload.next_round !== undefined && payload.next_round !== null) chips.push(`<span class="chip chip--warn">进入下一轮：第 ${esc(formatNumber(payload.next_round))} 轮</span>`);
    if (payload.max_review_rounds !== undefined && payload.max_review_rounds !== null) chips.push(`<span class="chip">审阅轮上限 ${esc(formatNumber(payload.max_review_rounds))}</span>`);
    if (chips.length) chunks.push(`<div class="evidence-chips">${chips.join('')}</div>`);
    return chunks.join('');
  }

  function renderReviewApproved(payload) {
    const chunks = [];
    chunks.push(eventField('审阅意见', hasText(payload.comment) ? `<blockquote class="quote-block">${esc(payload.comment)}</blockquote>` : '<span class="empty-note">审阅席未填写意见。</span>'));
    const chips = [];
    if (payload.review_round !== undefined && payload.review_round !== null) chips.push(`<span class="chip">推进轮 ${esc(formatNumber(payload.review_round))}</span>`);
    if (payload.held_for_high_risk === true) chips.push('<span class="chip chip--warn">高风险变更待主人放行</span>');
    if (payload.held_for_high_risk === false) chips.push('<span class="chip chip--ok">审阅通过，进入合入</span>');
    if (chips.length) chunks.push(`<div class="evidence-chips">${chips.join('')}</div>`);
    return chunks.join('');
  }

  function renderMergeConflict(payload) {
    const chunks = [];
    if (hasText(payload.detail)) chunks.push(eventField('冲突详情', `<blockquote class="quote-block">${esc(payload.detail)}</blockquote>`));
    const chips = [];
    if (payload.conflict_retries !== undefined && payload.conflict_retries !== null) chips.push(`<span class="chip chip--bad">冲突重试 ${esc(formatNumber(payload.conflict_retries))}${payload.max_conflict_retries !== undefined && payload.max_conflict_retries !== null ? ` / ${esc(formatNumber(payload.max_conflict_retries))}` : ''}</span>`);
    if (chips.length) chunks.push(`<div class="evidence-chips">${chips.join('')}</div>`);
    return chunks.join('');
  }

  function renderDecisionCreated(payload) {
    const kind = DECISION_KINDS[payload.kind];
    const tier = String(payload.owner_tier || '').toUpperCase() === 'ARCHITECT' ? 'ARCHITECT' : 'HUMAN';
    const target = tier === 'ARCHITECT' ? '等待审阅席在权限内处置。' : '等待主人前往待裁决收件箱裁定。';
    const chunks = [`<p class="event-summary">已生成裁决单${hasText(payload.code) ? ` <code class="inline-code">${esc(payload.code)}</code>` : ''}，${target}</p>`];
    const chips = [];
    if (kind) chips.push(`<span class="chip chip--warn">${esc(kind.label)}</span>`);
    if (hasText(payload.owner_tier)) chips.push(`<span class="chip">${tier === 'ARCHITECT' ? '审阅席处置中' : '待主人拍板'}</span>`);
    if (payload.status !== undefined) chips.push(tokenPill(payload.status));
    if (chips.length) chunks.push(`<div class="evidence-chips">${chips.join('')}</div>`);
    return chunks.join('');
  }

  function renderDecisionResolved(payload) {
    const chunks = [];
    if (hasText(payload.code)) chunks.push(`<p class="event-summary">裁决单 <code class="inline-code">${esc(payload.code)}</code> 已批复。</p>`);
    const chips = [];
    if (hasText(payload.action)) chips.push(`<span class="chip chip--warn">${esc(ACTION_LABELS[payload.action] || payload.action)}</span>`);
    if (payload.status !== undefined) chips.push(`<span class="chip">批复后状态</span>${tokenPill(payload.status)}`);
    if (chips.length) chunks.push(`<div class="evidence-chips">${chips.join('')}</div>`);
    chunks.push(eventField('人工批示', hasText(payload.comment) ? `<blockquote class="quote-block">${esc(humanizeDurations(payload.comment))}</blockquote>` : '<span class="empty-note">未填写批示意见。</span>'));
    return chunks.join('');
  }

  function renderDecisionEscalated(payload) {
    const brief = payload && payload.human_brief && typeof payload.human_brief === 'object' && !Array.isArray(payload.human_brief)
      ? payload.human_brief
      : null;
    const chunks = [];
    if (hasText(payload.code)) {
      chunks.push(`<p class="event-summary">裁决单 <code class="inline-code">${esc(payload.code)}</code> 已由审阅席升级，等待主人拍板。</p>`);
    } else {
      chunks.push('<p class="event-summary">审阅席已把技术裁决升级给主人拍板。</p>');
    }
    if (brief) {
      const fields = [];
      if (hasText(brief.summary)) fields.push(eventField('发生了什么', `<p>${esc(humanizeDurations(brief.summary))}</p>`));
      if (hasText(brief.impact)) fields.push(eventField('影响范围', `<p>${esc(humanizeDurations(brief.impact))}</p>`));
      if (hasText(brief.why_human)) fields.push(eventField('为什么需要你拍板', `<p>${esc(humanizeDurations(brief.why_human))}</p>`));
      if (fields.length) chunks.push(`<div class="event-fields">${fields.join('')}</div>`);
    }
    const chips = [];
    const kind = DECISION_KINDS[payload.kind];
    if (kind) chips.push(`<span class="chip chip--warn">${esc(kind.label)}</span>`);
    if (hasText(payload.owner_tier)) {
      const tierText = String(payload.owner_tier).toUpperCase() === 'ARCHITECT' ? '审阅席处置中' : '待主人拍板';
      chips.push(`<span class="chip">层级：${tierText}</span>`);
    }
    if (hasText(payload.work_package_code)) chips.push(`<span class="chip">${esc(payload.work_package_code)}</span>`);
    if (chips.length) chunks.push(`<div class="evidence-chips">${chips.join('')}</div>`);
    return chunks.join('');
  }

  function renderBlueprintUpdated(payload) {
    const version = payload.version !== undefined ? `v${esc(String(payload.version))}` : '新版本';
    const via = hasText(payload.via_decision) ? `，经由裁决单 <code class="inline-code">${esc(payload.via_decision)}</code>` : '';
    return `<p class="event-summary">蓝图修订为 ${version}${via}。</p>`;
  }

  function renderPayloadValue(key, value) {
    if (value === null || value === undefined) return '<span class="empty-note">—</span>';
    if (typeof value === 'boolean') return `<span class="chip ${value ? 'chip--ok' : ''}">${value ? '是' : '否'}</span>`;
    if (typeof value === 'number') return `<span class="mono">${esc(formatNumber(value))}</span>`;
    if (typeof value === 'string') {
      if (key === 'kind' && DECISION_KINDS[value]) return `<span class="chip">${esc(DECISION_KINDS[value].label)}</span>`;
      if (key === 'action' && ACTION_LABELS[value]) return `<span class="chip">${esc(ACTION_LABELS[value])}</span>`;
      if (key === 'reason' && REASON_LABELS[value]) return `<span class="chip">${esc(REASON_LABELS[value])}</span>`;
      if (key === 'seat' && SEAT_LABELS[value]) return `<span class="chip">${esc(SEAT_LABELS[value])}</span>`;
      if (key === 'status' || key === 'from' || key === 'to') return tokenPill(value);
      if (value === '') return '<span class="empty-note">（空）</span>';
      const humanized = humanizeDurations(value);
      if (humanized.length > TIMELINE_TEXT_LIMIT) {
        return `<p class="event-summary">${esc(humanized.slice(0, TIMELINE_TEXT_LIMIT))}…</p><details class="inline-details timeline-more"><summary>展开查看全部（共 ${formatNumber(humanized.length)} 字符）</summary><pre class="code-block">${esc(humanized)}</pre></details>`;
      }
      if (humanized.length > 200 || humanized.includes('\n')) return `<p class="event-summary">${esc(humanized)}</p>`;
      return `<span>${esc(humanized)}</span>`;
    }
    if (Array.isArray(value)) {
      if (!value.length) return '<span class="empty-note">（无）</span>';
      if (value.every((item) => typeof item === 'string' || typeof item === 'number' || typeof item === 'boolean')) {
        return `<ul class="inline-list">${value.map((item) => `<li class="chip">${esc(String(item))}</li>`).join('')}</ul>`;
      }
      return renderLongCodeBlock(JSON.stringify(value, null, 2));
    }
    if (typeof value === 'object') return renderLongCodeBlock(JSON.stringify(value, null, 2));
    return esc(String(value));
  }

  function renderGenericPayload(payload) {
    const entries = Object.entries(payload).filter(([key]) => key !== 'from' && key !== 'to');
    if (!entries.length) return '';
    const inlineKvs = [];
    const blockFields = [];
    for (const [key, value] of entries) {
      const label = PAYLOAD_LABELS[key] || key;
      const isLong = (typeof value === 'string' && (value.length > 90 || value.includes('\n')))
        || (typeof value === 'object' && value !== null && !Array.isArray(value))
        || (Array.isArray(value) && value.length > 4);
      if (isLong) {
        blockFields.push(eventField(label, renderPayloadValue(key, value)));
      } else {
        inlineKvs.push(`<span class="tl-kv"><b>${esc(label)}</b><span>${renderPayloadValue(key, value)}</span></span>`);
      }
    }
    return `${inlineKvs.length ? `<div class="tl-kv-strip">${inlineKvs.join('')}</div>` : ''}${blockFields.length ? `<div class="event-fields">${blockFields.join('')}</div>` : ''}`;
  }

  function renderSessionsSection(detail) {
    const sessions = detail.sessions || [];
    const ordered = sessions.slice().sort((a, b) => Number(a.seq) - Number(b.seq));
    let rotateBadge;
    if (detail.shouldRotate) {
      rotateBadge = `<span class="badge badge--warn push-right" title="上下文用量或推进轮已达水位，后端建议轮转会话">${ICONS.warning}应轮转</span>`;
    } else {
      rotateBadge = '<span class="badge push-right" title="上下文用量与推进轮均未达水位，暂无需轮转">无需轮转</span>';
    }
    const items = ordered.length
      ? ordered.map(renderSessionCard).join('')
      : '<p class="empty-note">尚未登记会话。执行端注册后，会话链会出现在这里。</p>';
    return `<section class="detail-section" aria-label="会话链">
      <div class="detail-section-head">
        <h3>会话链</h3>
        <span class="detail-count">${ordered.length} 任</span>
        ${rotateBadge}
      </div>
      <div class="session-list">${items}</div>
    </section>`;
  }

  function renderSessionCard(session) {
    const active = session.status === 'ACTIVE';
    const tokenUsed = Math.max(0, Number(session.token_used) || 0);
    const rounds = Math.max(0, Number(session.rounds_in_session) || 0);
    const level = tokenLevel(tokenUsed);
    const overRounds = rounds >= ROUND_THRESHOLD;
    const over = active && (level === 'critical' || level === 'rotate' || overRounds);
    const percent = Math.max(0, Math.min(100, (tokenUsed / TOKEN_THRESHOLD) * 100));
    const percentText = percent >= 100 ? '100%+' : `${percent > 0 && percent < 10 ? percent.toFixed(1) : percent.toFixed(0)}%`;
    const status = session.status || 'ACTIVE';
    const seat = session.seat || '';
    const ended = session.ended_at ? `结束 ${formatTime(session.ended_at, true)}` : '尚未结束';
    const levelBadge = active && level !== 'normal'
      ? `<span class="token-badge token-badge--${level}" title="Token 水位 ${percentText}">${esc(TOKEN_LEVEL_LABELS[level])}</span>`
      : '';
    return `<article class="session-card ${active ? 'is-active' : ''} ${over ? 'is-over' : ''}">
      <header class="session-head">
        <span class="session-seq">第 ${esc(String(session.seq))} 任</span>
        <span class="status-pill status-pill--session-${esc(status.toLowerCase())}">${esc(SESSION_STATUS[status] || status)}</span>
        <span class="badge">${esc(seatLabel(seat))}</span>
        ${levelBadge}
        ${active && overRounds ? '<span class="session-note">已触及轮转阈值</span>' : ''}
        <span class="session-spacer"></span>
      </header>
      <div class="session-grid">
        <div class="copy-field">
          <span class="field-label">执行端</span>
          <div class="copy-line">
            <code>${esc(session.harness)}</code>
            <button type="button" class="copy-btn" data-action="copy-session" data-session-seq="${session.seq}" data-field="harness" aria-label="复制执行端" title="复制执行端">${ICONS.copy}</button>
          </div>
        </div>
        <div class="copy-field">
          <span class="field-label">会话 ID</span>
          <div class="copy-line">
            <code title="${esc(session.session_id)}">${esc(session.session_id)}</code>
            <button type="button" class="copy-btn" data-action="copy-session" data-session-seq="${session.seq}" data-field="session_id" aria-label="复制会话 ID" title="复制会话 ID">${ICONS.copy}</button>
          </div>
        </div>
      </div>
      <div class="token-row">
        <span class="field-label">Token 用量（阈值 ${formatNumber(TOKEN_THRESHOLD)}）</span>
        <span class="token-numbers"><strong>${formatNumber(tokenUsed)}</strong> / ${formatNumber(TOKEN_THRESHOLD)} · ${percentText}</span>
      </div>
      <div class="meter meter--token${active && level !== 'normal' ? ` is-${level}` : ''}" role="progressbar" aria-label="会话 Token 用量" aria-valuemin="0" aria-valuemax="${TOKEN_THRESHOLD}" aria-valuenow="${Math.min(tokenUsed, TOKEN_THRESHOLD)}">
        <span style="width:${percent.toFixed(2)}%"></span>
      </div>
      <div class="session-foot">
        <span>会话内推进轮 <strong class="mono">${formatNumber(rounds)}</strong> / ${ROUND_THRESHOLD}${overRounds ? ' · 已过线' : ''}</span>
        <span>开始 ${esc(formatTime(session.started_at, true))} · ${esc(ended)}</span>
      </div>
    </article>`;
  }

  function renderHandoffsSection(handoffs) {
    const ordered = handoffs.slice().sort((a, b) => Number(b.version) - Number(a.version));
    const items = ordered.length
      ? ordered.map((handoff, index) => renderHandoffCard(handoff, index === 0)).join('')
      : '<p class="empty-note">还没有历史接力单。达到上下文水位或轮数阈值后，前任会话会留下接力单。</p>';
    return `<section class="detail-section" aria-label="历史接力单">
      <div class="detail-section-head">
        <h3>历史接力单</h3>
        <span class="detail-count">${ordered.length} 份${ordered.length ? ' · 最新在前' : ''}</span>
      </div>
      <div class="handoff-list">${items}</div>
    </section>`;
  }

  function handoffField(label, value) {
    return `<div class="handoff-field"><span class="field-label">${esc(label)}</span>${hasText(value) ? renderMarkdown(value) : '<p class="empty-note">未填写。</p>'}</div>`;
  }

  function renderHandoffCard(handoff, open) {
    const files = Array.isArray(handoff.changed_files) ? handoff.changed_files : [];
    const filesHtml = files.length
      ? `<ul class="file-list">${files.map((file) => `<li>${esc(file)}</li>`).join('')}</ul>`
      : '<p class="empty-note">未填写。</p>';
    return `<details class="handoff-card" ${open ? 'open' : ''}>
      <summary>
        <span class="handoff-version">v${esc(String(handoff.version))}</span>
        <span>来源会话 <code title="${esc(handoff.source_session_id)}">${esc(shortenMiddle(handoff.source_session_id, 30))}</code></span>
        <span class="detail-count">${esc(formatTime(handoff.created_at, true))}</span>
        <span class="handoff-chevron" aria-hidden="true">${ICONS.chevronDown}</span>
      </summary>
      <div class="handoff-body">
        ${handoffField('进度摘要', handoff.progress_summary)}
        <div class="handoff-field"><span class="field-label">已改文件</span>${filesHtml}</div>
        ${handoffField('关键决策与取舍', handoff.key_decisions)}
        ${handoffField('剩余问题与风险', handoff.remaining_risks)}
        ${handoffField('下一步行动指引', handoff.next_actions)}
      </div>
    </details>`;
  }

  /* ------------------------------------------------------------------ */
  /* 空态：3 步启用引导                                                  */
  /* ------------------------------------------------------------------ */

  function onboardingHarnessLine() {
    if (onboarding.loading && !onboarding.loaded) return '正在探测执行端…';
    if (onboarding.error) return `执行端探测失败：${onboarding.error}`;
    if (!onboarding.status) return '正在探测执行端…';
    const harnesses = Array.isArray(onboarding.status.harnesses) ? onboarding.status.harnesses : [];
    const detected = harnesses.filter((item) => item && item.client_detected === true).length;
    const byId = new Map(harnesses.map((item) => [String(item.harness || ''), item]));
    const seats = onboarding.status.seats && typeof onboarding.status.seats === 'object' ? onboarding.status.seats : {};
    const seatName = (id) => {
      const item = byId.get(String(id || ''));
      return item && hasText(item.label) ? item.label : (hasText(id) ? id : '未选择');
    };
    return `已探测到 ${detected} / ${harnesses.length} 个执行端 · 审阅席：${seatName(seats.architect)} · 交付席：${seatName(seats.tech_lead)}`;
  }

  function renderOnboarding() {
    const host = $('#empty-onboarding');
    if (!host) return;
    const boardSection = $('#board-section');
    const empty = state.booted && state.initiatives.length === 0;
    host.hidden = !empty;
    if (boardSection) boardSection.hidden = empty;
    if (!empty) return;
    if (!onboarding.loaded && !onboarding.loading) loadOnboardingStatus();
    host.innerHTML = `<div class="onboarding-card">
      <div class="onboarding-head">
        <span class="eyebrow">开始使用</span>
        <h2 id="onboarding-title" class="onboarding-title">3 步启用 Agent Hub</h2>
        <p class="onboarding-lead">还没有需求单。先装配执行端，再建一张需求单，然后把开场 Prompt 交给审阅席。</p>
      </div>
      <ol class="onboarding-steps">
        <li class="onboarding-step">
          <span class="onboarding-step-no" aria-hidden="true">1</span>
          <div class="onboarding-step-body">
            <h3>装配执行端</h3>
            <p class="onboarding-probe"><span class="onboarding-probe-dot${onboarding.error ? ' is-error' : ''}" aria-hidden="true"></span><span>${esc(onboardingHarnessLine())}</span></p>
            <div class="onboarding-actions">
              <button type="button" class="btn btn--sm btn--primary" data-action="open-harness">打开执行端装配</button>
              <button type="button" class="btn btn--sm" data-action="refresh-onboarding">重新探测</button>
            </div>
          </div>
        </li>
        <li class="onboarding-step">
          <span class="onboarding-step-no" aria-hidden="true">2</span>
          <div class="onboarding-step-body">
            <h3>新建第一个需求单</h3>
            <p>写清目标、目标仓库、基准分支与验收标准；蓝图未锁定时仍可修订。</p>
            <div class="onboarding-actions">
              <button type="button" class="btn btn--sm btn--primary" data-action="new-initiative">新建需求单</button>
            </div>
          </div>
        </li>
        <li class="onboarding-step">
          <span class="onboarding-step-no" aria-hidden="true">3</span>
          <div class="onboarding-step-body">
            <h3>复制开场 Prompt</h3>
            <pre class="onboarding-prompt" id="onboarding-prompt">${esc(ONBOARDING_PROMPT)}</pre>
            <div class="onboarding-actions">
              <button type="button" class="btn btn--sm" data-action="copy-onboarding-prompt">复制开场 Prompt</button>
            </div>
          </div>
        </li>
      </ol>
    </div>`;
  }

  async function loadOnboardingStatus() {
    if (onboarding.loading) return;
    onboarding.loading = true;
    onboarding.error = null;
    renderOnboarding();
    try {
      onboarding.status = await api('/api/harness/status');
    } catch (error) {
      onboarding.error = errorMessage(error);
    } finally {
      onboarding.loading = false;
      onboarding.loaded = true;
    }
    renderOnboarding();
  }

  /* ------------------------------------------------------------------ */
  /* 全局渲染入口                                                        */
  /* ------------------------------------------------------------------ */

  function renderAll() {
    if (!state.booted) return;
    withPreservedInteraction(() => {
      renderStatus();
      renderInitiatives();
      renderOnboarding();
      renderInbox();
      renderBoard();
      renderDrawer();
      renderFooter();
    });
  }

  /* ------------------------------------------------------------------ */
  /* 模态弹窗与表单                                                      */
  /* ------------------------------------------------------------------ */

  function openModal(options) {
    const modal = $('#modal');
    if (!modal) return;
    if (modal.open) modal.close();
    const token = ++modalSeq;
    modal.dataset.token = String(token);
    const infoOnly = Boolean(options.infoOnly);
    const submitDisabled = Boolean(options.submitDisabled);
    modal.className = `modal${options.wide ? ' modal--wide' : ''}${infoOnly ? ' modal--info-only' : ''}`;
    const submitVariant = options.submitVariant === 'danger' ? 'btn--danger' : 'btn--primary';
    const submitAttrs = `${submitDisabled ? ' disabled' : ''}${submitDisabled && options.submitDisabledHint ? ` title="${esc(options.submitDisabledHint)}"` : ''}`;
    const footHtml = infoOnly
      ? `<button type="button" class="btn" data-modal-close>${esc(options.submitLabel || '关闭')}</button>`
      : `<button type="button" class="btn" data-modal-close>取消</button>
        <button type="submit" class="btn ${submitVariant}" id="modal-submit"${submitAttrs}>${esc(options.submitLabel || '确认')}</button>`;
    modal.innerHTML = `<form class="modal-form" id="modal-form" novalidate>
      <div class="modal-head">
        <div class="modal-head-copy">
          <h2 id="modal-title">${esc(options.title)}</h2>
          ${options.subtitle ? `<p class="modal-sub">${esc(options.subtitle)}</p>` : ''}
        </div>
        <button type="button" class="icon-btn" data-modal-close aria-label="关闭弹窗" title="关闭（Esc）">${ICONS.close}</button>
      </div>
      <div class="modal-body">
        <div id="modal-error" class="form-error" role="alert" tabindex="-1" hidden></div>
        ${options.body || ''}
      </div>
      <div class="modal-foot">
        ${footHtml}
      </div>
    </form>`;

    const form = modal.querySelector('#modal-form');
    const errorBox = modal.querySelector('#modal-error');
    const submitButton = modal.querySelector('#modal-submit');

    modal.querySelectorAll('[data-modal-close]').forEach((button) => {
      button.addEventListener('click', () => modal.close());
    });

    form.addEventListener('submit', async (event) => {
      event.preventDefault();
      if (infoOnly) {
        modal.close();
        return;
      }
      if (!submitButton || submitButton.disabled) return;
      errorBox.hidden = true;
      errorBox.textContent = '';
      submitButton.disabled = true;
      const originalLabel = submitButton.textContent;
      submitButton.textContent = '处理中…';
      try {
        await options.onSubmit(form);
        if (modal.open && modal.dataset.token === String(token)) modal.close();
      } catch (error) {
        if (modal.dataset.token !== String(token)) return;
        errorBox.textContent = errorMessage(error);
        errorBox.hidden = false;
        submitButton.disabled = false;
        submitButton.textContent = originalLabel;
        // F10：服务端错误滚入视野并聚焦错误框，而不是只写在可滚动 modal 顶部。
        try {
          errorBox.scrollIntoView({ block: 'nearest' });
        } catch (scrollError) {
          /* ignore scroll errors */
        }
        try {
          errorBox.focus({ preventScroll: true });
        } catch (focusError) {
          try {
            errorBox.focus();
          } catch (innerError) {
            /* ignore focus errors */
          }
        }
      }
    });

    if (!modal.open) modal.showModal();
    const first = modal.querySelector('[data-autofocus]')
      || modal.querySelector('.modal-body input:not([type="checkbox"]), .modal-body textarea, .modal-body select')
      || (infoOnly ? modal.querySelector('.modal-foot [data-modal-close]') : null);
    if (first) {
      try {
        first.focus({ preventScroll: true });
      } catch (error) {
        /* ignore focus errors */
      }
    }
  }

  function fieldLabelHtml(label, required, optional) {
    return `${esc(label)}${required ? ' <span class="required-star" aria-hidden="true">*</span>' : ''}${optional ? ' <span class="optional">可选</span>' : ''}`;
  }

  function textField(options) {
    const id = `f-${options.name}`;
    return `<div class="form-field">
      <label for="${id}">${fieldLabelHtml(options.label, options.required, options.optional)}</label>
      <input class="input${options.mono ? ' mono' : ''}" id="${id}" name="${options.name}" type="${options.type || 'text'}" value="${esc(options.value || '')}" placeholder="${esc(options.placeholder || '')}" ${options.required ? 'required' : ''} ${options.autofocus ? 'data-autofocus' : ''} ${options.attrs || ''} autocomplete="off">
      ${options.hint ? `<p class="form-hint">${esc(options.hint)}</p>` : ''}
    </div>`;
  }

  function textareaField(options) {
    const id = `f-${options.name}`;
    const sizeClass = options.blueprint ? ' textarea--blueprint' : (options.tall ? ' textarea--tall' : '');
    return `<div class="form-field">
      <label for="${id}">${fieldLabelHtml(options.label, options.required, options.optional)}</label>
      <textarea class="textarea${options.mono ? ' mono' : ''}${sizeClass}" id="${id}" name="${options.name}" rows="${options.rows || 3}" placeholder="${esc(options.placeholder || '')}" ${options.required ? 'required' : ''} ${options.autofocus ? 'data-autofocus' : ''}>${esc(options.value || '')}</textarea>
      ${options.hint ? `<p class="form-hint">${esc(options.hint)}</p>` : ''}
    </div>`;
  }

  function selectField(options) {
    const id = `f-${options.name}`;
    const items = options.options.map((item) => `<option value="${esc(item.value)}" ${String(item.value) === String(options.value) ? 'selected' : ''} ${item.disabled ? 'disabled' : ''}>${esc(item.label)}</option>`).join('');
    return `<div class="form-field">
      <label for="${id}">${fieldLabelHtml(options.label, options.required, options.optional)}</label>
      <select class="select" id="${id}" name="${options.name}" ${options.required ? 'required' : ''}>${items}</select>
      ${options.hint ? `<p class="form-hint">${esc(options.hint)}</p>` : ''}
    </div>`;
  }

  function checkboxField(options) {
    const id = `f-${options.name}`;
    return `<div class="check-field">
      <input type="checkbox" id="${id}" name="${options.name}" ${options.checked ? 'checked' : ''}>
      <label for="${id}">${esc(options.label)}${options.hint ? `<span class="form-hint">${esc(options.hint)}</span>` : ''}</label>
    </div>`;
  }

  function commentField(options = {}) {
    const required = Boolean(options.required);
    return textareaField({
      label: options.label || (required ? '批示内容' : '批示意见'),
      name: 'comment',
      required,
      optional: !required,
      placeholder: options.placeholder || (required ? '写明下一步的具体要求…' : '可补充说明，留档到裁决记录与时间轴。'),
      hint: required ? '指令批示必须填写，提交后写入裁决记录与时间轴。' : '可选，写入裁决记录与时间轴。',
      rows: required ? 4 : 3,
      autofocus: options.autofocus !== false,
    });
  }

  function formValue(form, name) {
    const field = form.elements.namedItem(name);
    if (!field) return '';
    if (field.type === 'checkbox') return Boolean(field.checked);
    return typeof field.value === 'string' ? field.value.trim() : '';
  }

  function requireValue(form, name, label) {
    const value = formValue(form, name);
    const field = form.elements.namedItem(name);
    if (typeof value !== 'string' || !value) {
      if (field && typeof field.focus === 'function') {
        field.focus();
        field.setAttribute('aria-invalid', 'true');
      }
      throw new Error(`请填写「${label}」。`);
    }
    if (field && typeof field.removeAttribute === 'function') field.removeAttribute('aria-invalid');
    return value;
  }

  function toast(message, tone = 'info', options = {}) {
    const region = $('#toasts');
    if (!region) return;
    while (region.children.length >= 4) region.firstElementChild.remove();
    const node = document.createElement('div');
    node.className = `toast toast--${tone}`;
    const text = document.createElement('span');
    text.className = 'toast-text';
    text.textContent = message;
    const close = document.createElement('button');
    close.type = 'button';
    close.className = 'toast-close';
    close.setAttribute('aria-label', '关闭提示');
    close.textContent = '×';
    close.addEventListener('click', () => node.remove());
    const children = [text];
    if (options.actionLabel && typeof options.onAction === 'function') {
      const actionButton = document.createElement('button');
      actionButton.type = 'button';
      actionButton.className = 'toast-action';
      actionButton.textContent = options.actionLabel;
      actionButton.addEventListener('click', async () => {
        actionButton.disabled = true;
        try {
          await options.onAction();
        } catch (error) {
          toast(errorMessage(error), 'error');
        }
        node.remove();
      });
      children.push(actionButton);
    }
    children.push(close);
    node.append(...children);
    region.append(node);
    const duration = Number.isFinite(Number(options.duration))
      ? Number(options.duration)
      : (tone === 'error' ? 6500 : 4200);
    setTimeout(() => {
      node.classList.add('is-leaving');
      setTimeout(() => node.remove(), 200);
    }, duration);
  }

  async function withButtonTask(button, task) {
    if (button && button.disabled) return;
    if (button) {
      button.disabled = true;
      button.setAttribute('aria-busy', 'true');
    }
    try {
      await task();
    } catch (error) {
      toast(errorMessage(error), 'error');
    } finally {
      if (button && button.isConnected) {
        button.disabled = false;
        button.removeAttribute('aria-busy');
      }
    }
  }

  /* ------------------------------------------------------------------ */
  /* 操作：全局急停 / 单包急停 / 筛选 / 打开详情                         */
  /* ------------------------------------------------------------------ */

  async function performGlobalControl(paused) {
    if (!paused) {
      confirmGlobalResume();
      return;
    }
    const button = $('#global-control-btn');
    await withButtonTask(button, async () => {
      await api('/api/control/pause', { method: 'POST' });
      toast('已全局急停：自动流转已冻结。', 'info');
      await refreshAll();
    });
  }

  // F8：恢复运行前确认，列明将恢复的活跃需求单数、并发配置与待认领工作包数。
  function confirmGlobalResume() {
    const activeInitiatives = state.initiatives.filter((item) => item.status === 'ACTIVE' || item.status === 'PAUSED');
    const pausedInitiatives = activeInitiatives.filter((item) => item.status === 'PAUSED');
    const resumableIds = new Set(activeInitiatives.map((item) => item.id));
    const capacity = activeInitiatives.reduce((sum, item) => sum + (Number(item.max_concurrency) || 0), 0);
    // 全局急停会把待认领工作包一并置为暂停（paused_from = READY_FOR_DEV），恢复后它们会重新变为待认领。
    const pending = state.packages.filter((item) => resumableIds.has(item.initiative_id) && (
      item.status === 'READY_FOR_DEV'
      || (item.status === 'PAUSED' && item.paused_from === 'READY_FOR_DEV')
    ));
    const initiativeListText = activeInitiatives
      .map((item) => `${item.code}（${initiativeStatusLabel(item)} · 并发 ${formatNumber(item.max_concurrency)}）`)
      .join('、');
    const pendingCodes = pending.slice(0, 8).map((item) => item.code);
    const pendingMore = pending.length > pendingCodes.length ? ` 等 ${formatNumber(pending.length)} 个` : '';
    const pendingListText = pendingCodes.length ? `（${pendingCodes.join('、')}${pendingMore}）` : '';
    openModal({
      title: '恢复运行（解除全局急停）',
      subtitle: '解冻前请确认将恢复的活跃需求单、并发配置与待认领工作包',
      submitLabel: '确认恢复运行',
      body: `<div class="info-callout">恢复后会自动解冻所有自动流转、认领与门禁提交。</div>
        <ul class="confirm-list">
          <li>将恢复的活跃需求单：<strong>${formatNumber(activeInitiatives.length)}</strong> 个${pausedInitiatives.length ? `（其中已暂停 ${formatNumber(pausedInitiatives.length)} 个）` : ''}${initiativeListText ? `<span class="confirm-list-note">${esc(initiativeListText)}</span>` : ''}</li>
          <li>并发配置：合计 <strong>${formatNumber(capacity)}</strong> 个交付槽位</li>
          <li>待认领工作包：<strong>${formatNumber(pending.length)}</strong> 个${esc(pendingListText)}</li>
        </ul>
        <p class="confirm-detail">恢复后各执行端会立即按并发上限认领待认领工作包并推进自动流转；如需再次冻结，可随时点击「全局急停」。</p>`,
      onSubmit: async () => {
        await performGlobalResume();
      },
    });
  }

  async function performGlobalResume() {
    await api('/api/control/resume', { method: 'POST' });
    toast('已全局恢复：自动流转已解冻。', 'success');
    await refreshAll();
  }

  async function performPackageControl(packageId, paused, button) {
    const pkg = findPackage(packageId);
    if (!pkg) return;
    await withButtonTask(button, async () => {
      await api(`/api/work-packages/${packageId}/${paused ? 'pause' : 'resume'}`, { method: 'POST' });
      if (paused) {
        // F7：暂停后提供 5 秒可撤销 Toast，避免误触直接把工作包停住。
        const undoSeconds = Math.round(WORK_PACKAGE_PAUSE_UNDO_MS / 1000);
        toast(`工作包 ${pkg.code} 已暂停，${undoSeconds} 秒内可撤销。`, 'warn', {
          actionLabel: '撤销暂停',
          duration: WORK_PACKAGE_PAUSE_UNDO_MS,
          onAction: async () => {
            await api(`/api/work-packages/${packageId}/resume`, { method: 'POST' });
            toast(`已撤销暂停：工作包 ${pkg.code} 已恢复。`, 'success');
            await refreshAll();
          },
        });
      } else {
        toast(`工作包 ${pkg.code} 已恢复。`, 'success');
      }
      await refreshAll();
    });
  }

  async function syncArchitectUsage(initiativeId, button) {
    const id = Number(initiativeId);
    if (!Number.isFinite(id) || id <= 0) return;
    if (state.usageSyncBusy[id]) return;
    state.usageSyncBusy[id] = true;
    if (button) {
      button.disabled = true;
      button.setAttribute('aria-busy', 'true');
    }
    renderInitiatives();
    try {
      const result = await api('/api/usage/sync-architect', { method: 'POST', body: { initiative_id: id } });
      if (result && result.collected === true) {
        toast(`已同步审阅席 Token：写入 ${formatNumber(result.entries_written || 0)} 条账本记录。`, 'success');
      } else {
        const reason = result && hasText(result.reason) ? `：${result.reason}` : '';
        toast(`未找到可读取的审阅席日志${reason}。未写入任何数字。`, 'info');
      }
      await refreshUsage(id);
    } catch (error) {
      toast(`同步审阅席 Token 失败：${errorMessage(error)}`, 'error');
    } finally {
      state.usageSyncBusy[id] = false;
      renderInitiatives();
      renderDrawer();
      renderBoard();
    }
  }

  function setFilter(initiativeId) {
    const next = initiativeId === null ? null : Number(initiativeId);
    state.filter = next;
    state.completedExpanded = false;
    state.initiativeMoreOpen = false;
    state.expandedColumns.clear();
    if (next === null) {
      state.viewAutoHint = '';
    } else {
      const initiative = findInitiative(next);
      if (initiative) applyAutoViewForStatus(initiative.status);
    }
    reconcileInitiativeSelection();
    renderAll();
    closeSidebarDrawer();
    if (!isMobileSidebar()) {
      const node = document.querySelector(`#initiative-sidebar [data-action="filter-initiative"][data-initiative-id="${next === null ? 'all' : next}"]`);
      if (node) node.focus({ preventScroll: true });
    }
  }

  function openInitiativeDetail(initiativeId) {
    const initiative = findInitiative(initiativeId);
    if (!initiative) {
      toast('找不到该需求单，数据可能已刷新。', 'error');
      return;
    }
    state.selectedPackageId = null;
    state.selectedInitiativeDetailId = initiative.id;
    state.detail = null;
    state.initiativeMoreOpen = false;
    renderInitiativeToolbar();
    renderDrawer();
    ensureInitiativeDetail(initiative.id);
    if (!usageOfInitiative(initiative.id)) {
      refreshUsage(initiative.id).then(() => {
        if (state.selectedInitiativeDetailId === initiative.id) renderDrawer();
      });
    }
    const dialog = $('#detail-drawer');
    if (dialog && !dialog.open) {
      dialog.showModal();
      const body = $('#drawer-body');
      if (body) body.scrollTop = 0;
    }
  }

  function openPackage(packageId, tab = null) {
    const pkg = findPackage(packageId);
    if (!pkg) {
      toast('找不到该工作包，数据可能已刷新。', 'error');
      return;
    }
    if (state.selectedPackageId !== packageId) state.detail = null;
    if (tab && DRAWER_TAB_KEYS.has(tab)) state.detailTab = tab;
    else if (state.selectedPackageId !== packageId) state.detailTab = 'overview';
    state.selectedInitiativeDetailId = null;
    state.selectedPackageId = packageId;
    renderBoard();
    renderDrawer();
    if (pkg.initiative_id && !usageOfInitiative(pkg.initiative_id)) {
      refreshUsage(pkg.initiative_id).then(() => {
        if (state.selectedPackageId === packageId) renderDrawer();
        renderInitiatives();
      });
    }
    const dialog = $('#detail-drawer');
    if (dialog && !dialog.open) {
      dialog.showModal();
      const body = $('#drawer-body');
      if (body) body.scrollTop = 0;
    }
    refreshDetail(packageId);
  }

  function retryDetail() {
    if (state.selectedPackageId === null) return;
    state.detail = null;
    renderDrawer();
    refreshDetail(state.selectedPackageId);
  }

  async function copySessionField(seq, field) {
    if (field !== 'harness' && field !== 'session_id') return;
    const detail = state.detail;
    const session = detail && Array.isArray(detail.sessions)
      ? detail.sessions.find((item) => Number(item.seq) === Number(seq))
      : null;
    if (!session) {
      toast('未找到该会话，数据可能已刷新。', 'error');
      return;
    }
    const value = String(session[field] ?? '');
    if (!value) {
      toast('该字段为空，无法复制。', 'error');
      return;
    }
    const ok = await copyText(value);
    if (ok) toast(`已复制 ${field}。`, 'success');
    else toast('复制失败，请手动选择文本复制。', 'error');
  }

  async function copyText(value) {
    try {
      if (navigator.clipboard && window.isSecureContext) {
        await navigator.clipboard.writeText(value);
        return true;
      }
    } catch (error) {
      /* fall through to legacy path */
    }
    try {
      const area = document.createElement('textarea');
      area.value = value;
      area.setAttribute('readonly', '');
      area.style.position = 'fixed';
      area.style.top = '-1000px';
      area.style.opacity = '0';
      document.body.appendChild(area);
      area.select();
      const ok = document.execCommand('copy');
      area.remove();
      return ok;
    } catch (error) {
      return false;
    }
  }

  /* ------------------------------------------------------------------ */
  /* 操作：需求单生命周期                                                */
  /* ------------------------------------------------------------------ */

  async function fetchWorkflowProfiles() {
    try {
      const payload = await harnessApi('/api/harness/profiles');
      return normalizeWorkflowProfiles(payload && payload.profiles);
    } catch (error) {
      return [];
    }
  }

  async function openCreateInitiativeModal() {
    const profiles = await fetchWorkflowProfiles();
    const profileOptions = [
      { value: '', label: '不绑定编队（兼容旧行为：不限交付席）' },
      ...profiles.map((profile, index) => ({
        value: profile.id || profile.name,
        label: `${profile.name}${index === 0 ? '（默认）' : ''} · 审阅席 ${harnessIdLabel(profile.architect_harness)} · 交付席 ${profile.delivery_harnesses.map((id) => harnessIdLabel(id)).join(' / ')}`,
      })),
    ];
    const defaultProfileId = profiles.length ? (profiles[0].id || profiles[0].name) : '';
    const body = [
      textField({ label: '标题', name: 'title', required: true, placeholder: '一句话说明这次研发目标', autofocus: true }),
      selectField({ label: '工作流编队', name: 'profile_id', optional: true, value: defaultProfileId, options: profileOptions, hint: profiles.length ? '建单时按所选编队快照审阅席与允许的交付席；也可选不绑定沿用兼容路由。' : '当前未读取到工作流编队，将按兼容路由创建；可稍后在「执行端装配」新增编队。' }),
      textField({ label: '目标仓库绝对路径', name: 'repo_path', required: true, placeholder: '例如 D:/work/repo', mono: true, hint: '必须指向本机已有 Git 仓库的绝对路径。' }),
      `<div class="form-row">
        ${textField({ label: '基准分支', name: 'base_branch', required: true, value: 'main', placeholder: 'main', mono: true })}
        ${textField({ label: '编码', name: 'code', optional: true, placeholder: '留空自动生成，如 REQ-001', mono: true })}
      </div>`,
      `<div class="form-row">
        ${textField({ label: '集成分支', name: 'integration_branch', optional: true, placeholder: '留空默认 hub/<编码>', mono: true, hint: '默认 hub/<编码>。' })}
        ${textField({ label: '并发上限', name: 'max_concurrency', optional: true, placeholder: '留空使用默认值', type: 'number', attrs: 'min="1" step="1" inputmode="numeric"', mono: true })}
      </div>`,
      textareaField({ label: '蓝图（Markdown）', name: 'blueprint_markdown', optional: true, placeholder: '目标、架构约束与验收准则…', mono: true, rows: 6, hint: '可稍后修订；蓝图锁定后进入调度，只有主人裁决可以修订。' }),
    ].join('');
    openModal({
      title: '新建需求单',
      subtitle: '需求单承载蓝图与全部工作包；未锁定前蓝图可修订。',
      wide: true,
      submitLabel: '创建需求单',
      body,
      onSubmit: async (form) => {
        const title = requireValue(form, 'title', '标题');
        const repoPath = requireValue(form, 'repo_path', '目标仓库绝对路径');
        const baseBranch = requireValue(form, 'base_branch', '基准分支');
        const payload = { title, repo_path: repoPath, base_branch: baseBranch };
        const profileId = formValue(form, 'profile_id');
        if (profileId) payload.profile_id = profileId;
        const code = formValue(form, 'code');
        const integrationBranch = formValue(form, 'integration_branch');
        const blueprint = formValue(form, 'blueprint_markdown');
        const maxConcurrency = formValue(form, 'max_concurrency');
        if (code) payload.code = code;
        if (integrationBranch) payload.integration_branch = integrationBranch;
        if (blueprint) payload.blueprint_markdown = blueprint;
        if (maxConcurrency) {
          const limit = Number(maxConcurrency);
          if (!Number.isInteger(limit) || limit < 1) throw new Error('并发上限必须是正整数。');
          payload.max_concurrency = limit;
        }
        const created = await api('/api/initiatives', { method: 'POST', body: payload });
        if (created && created.id !== undefined) state.filter = created.id;
        toast(`需求单 ${created && created.code ? created.code : title} 已创建。`, 'success');
        await refreshAll();
      },
    });
  }

  function openAddPackageModal(initiativeId) {
    const activeInitiatives = state.initiatives.filter((item) => item.status === 'ACTIVE');
    if (!activeInitiatives.length) {
      toast('当前没有 ACTIVE 需求单，无法添加工作包；请先创建需求单或恢复运行。', 'error');
      return;
    }
    const target = activeInitiatives.some((item) => item.id === initiativeId) ? initiativeId : activeInitiatives[0].id;
    const options = state.initiatives.map((item) => ({
      value: String(item.id),
      label: `${item.code} · ${item.title}${item.status === 'ACTIVE' ? '' : `（${initiativeStatusLabel(item)}，不可新增）`}`,
      disabled: item.status !== 'ACTIVE',
    }));
    const body = [
      selectField({ label: '所属需求单', name: 'initiative_id', required: true, value: String(target), options, hint: '仅「进行中」的需求单可新增工作包。' }),
      `<div class="form-row">
        ${textField({ label: '标题', name: 'title', required: true, placeholder: '工作包的一句话目标', autofocus: true })}
        ${textField({ label: '编码', name: 'code', optional: true, placeholder: '留空自动生成，如 WP-001', mono: true })}
      </div>`,
      textareaField({ label: '描述', name: 'description', optional: true, placeholder: '目标描述与完成标准…', rows: 2 }),
      `<div class="form-row">
        ${textareaField({ label: '改动边界', name: 'scope', optional: true, placeholder: '允许修改的文件或模块…', rows: 2 })}
        ${textareaField({ label: '禁止触碰', name: 'non_goals', optional: true, placeholder: '明确不能触碰的范围…', rows: 2 })}
      </div>`,
      textField({ label: '验收命令', name: 'verify_cmd', optional: true, placeholder: '例如 cargo test --all-targets', mono: true, hint: '在工作包 worktree 内执行；留空表示不配置。非 0 退出会拦截交工。' }),
      textField({ label: '依赖编码', name: 'depends_on', optional: true, placeholder: '例如 WP-001, WP-002', mono: true, hint: '填写本需求单内已有工作包的编码，逗号或空格分隔；后端校验 DAG 无环。' }),
      checkboxField({ label: '标记为高风险变更（合入前必须由主人显式放行）', name: 'is_high_risk', hint: '高风险工作包在审阅通过时生成高风险红线裁决单。' }),
    ].join('');
    openModal({
      title: '添加工作包',
      subtitle: '一次添加一个工作包；编码、依赖与 DAG 由后端事务内校验。',
      wide: true,
      submitLabel: '添加工作包',
      body,
      onSubmit: async (form) => {
        const targetId = Number(requireValue(form, 'initiative_id', '所属需求单'));
        if (!Number.isFinite(targetId)) throw new Error('所属需求单无效。');
        const title = requireValue(form, 'title', '标题');
        const payload = {
          title,
          description: formValue(form, 'description'),
          scope: formValue(form, 'scope'),
          non_goals: formValue(form, 'non_goals'),
          is_high_risk: Boolean(formValue(form, 'is_high_risk')),
        };
        const code = formValue(form, 'code');
        const verifyCmd = formValue(form, 'verify_cmd');
        const dependsRaw = formValue(form, 'depends_on');
        if (code) payload.code = code;
        if (verifyCmd) payload.verify_cmd = verifyCmd;
        if (dependsRaw) {
          const dependencies = [...new Set(dependsRaw.split(/[\s,，、]+/u).filter(Boolean))];
          if (dependencies.length) payload.depends_on = dependencies;
        }
        const result = await api(`/api/initiatives/${targetId}/work-packages`, {
          method: 'POST',
          body: { work_packages: [payload] },
        });
        const created = Array.isArray(result) ? result[0] : result;
        state.filter = targetId;
        toast(created && created.code ? `工作包 ${created.code} 已创建。` : '工作包已创建。', 'success');
        await refreshAll();
      },
    });
  }

  function confirmCompleteInitiative(initiativeId) {
    const initiative = findInitiative(initiativeId);
    if (!initiative) return;
    if (initiative.status !== 'ACTIVE') {
      toast('仅「进行中」的需求单可收口。', 'error');
      return;
    }
    const openDecisions = state.decisions.filter((decision) => {
      const pkg = findPackage(decision.work_package_id);
      return pkg && pkg.initiative_id === initiativeId;
    }).length;
    const unfinished = state.packages.filter((item) => item.initiative_id === initiativeId && item.status !== 'DONE' && item.status !== 'CANCELLED').length;
    const blockers = [];
    if (unfinished) blockers.push(`仍有 ${unfinished} 个未完成工作包，后端会拒绝收口，请先处理或取消它们。`);
    if (openDecisions) blockers.push(`仍有 ${openDecisions} 张待裁决单，后端会拒绝收口，请先完成裁定。`);
    const verdict = blockers.length
      ? `<div class="warn-callout">${esc(blockers.join('\n'))}</div>`
      : '<div class="info-callout">所有工作包均为终态，且没有待裁决单，可以收口。</div>';
    openModal({
      title: '收口需求单',
      subtitle: `${initiative.code} · ${initiative.title}`,
      submitLabel: '确认收口',
      body: `<p class="confirm-summary">将需求单 <code class="inline-code">${esc(initiative.code)}</code> 标记为已收口，清理残留的临时 worktree 与分支，并自动同步审阅席 Token 账本。</p>
        <div class="warn-callout">收口不会自动把集成分支合入主干（main），需主人本地验收后手动合入。合入前需求单会显示为「${esc(MERGE_STATE_LABELS.pending)}」，检测到合入后自动变为「${esc(MERGE_STATE_LABELS.main)}」。</div>
        ${verdict}<p class="confirm-detail">收口后需求单不再接受新增工作包或流转；页面不提供回退。</p>`,
      onSubmit: async () => {
        const updated = await api(`/api/initiatives/${initiativeId}/complete`, { method: 'POST' });
        toast(`需求单 ${updated && updated.code ? updated.code : initiative.code} 已收口（待主人本地验收后手动合入主干）。`, 'success');
        await refreshAll();
        await refreshUsage(initiativeId);
      },
    });
  }

  function openCleanupDshSessionsModal(initiativeId) {
    const initiative = findInitiative(initiativeId);
    if (!initiative) return;
    if (initiative.status !== 'COMPLETED' && initiative.status !== 'CANCELLED') {
      toast('仅已完成或已取消的需求单可批量清理 DSH 会话。', 'error');
      return;
    }
    const dshCount = Number(state.status?.sse_subscribers_by_client?.dsh_bridge || 0);
    const bridgeOffline = dshCount === 0;
    const bridgeNotice = dshCount > 0
      ? `<div class="info-callout">DSH 桥接当前在线（${dshCount} 连接）。提交后会立即向 DSH 下发指令清理 ${esc(initiative.code)} 关联的会话。</div>`
      : `<div class="warn-callout">DSH 桥接当前离线，暂时无法下发清理指令。请先打开 DSH Desktop 等待桥接上线，或直接前往「DSH 设置 → Agent Hub 桥接 → 需求单会话清理」多选处理。</div>`;
    openModal({
      title: `清理 DSH 会话 · ${initiative.code}`,
      subtitle: `${initiative.title}`,
      submitLabel: '下发清理指令',
      submitDisabled: bridgeOffline,
      submitDisabledHint: 'DSH 桥接当前离线，暂时无法下发清理指令',
      body: `${bridgeNotice}
        <fieldset class="dsh-cleanup-fieldset">
          <legend class="field-label dsh-cleanup-legend">选择清理方式</legend>
          <label class="dsh-cleanup-option">
            <input type="radio" class="dsh-cleanup-radio" name="dsh_cleanup_action" value="archive" checked>
            <span class="dsh-cleanup-option-copy"><strong>批量归档（推荐）</strong><br><span class="field-hint">从 DSH 侧边栏隐藏，保留历史记录，随时可恢复。</span></span>
          </label>
          <label class="dsh-cleanup-option">
            <input type="radio" class="dsh-cleanup-radio" name="dsh_cleanup_action" value="delete">
            <span class="dsh-cleanup-option-copy"><strong class="dsh-cleanup-danger">批量永久删除</strong><br><span class="field-hint">永久删除关联会话及其历史记录，操作不可恢复。</span></span>
          </label>
        </fieldset>
        <p class="form-hint dsh-cleanup-hint">如需跨多个需求单多选清理（含历史遗留 [WP-*] 会话），请打开「DSH 设置 → Agent Hub 桥接」。</p>`,
      onSubmit: async (form) => {
        const checked = form.querySelector('input[name="dsh_cleanup_action"]:checked');
        const action = checked ? checked.value : 'archive';
        const waitMs = 15000;
        const res = await api(`/api/initiatives/${initiativeId}/dsh-sessions/cleanup`, {
          method: 'POST',
          body: { action, wait_ms: waitMs },
        });
        const verb = action === 'delete' ? '删除' : '归档';
        const initiativeCode = (res && res.initiative_code) || initiative.code;
        const results = Array.isArray(res && res.results) ? res.results : [];
        const firstFailure = results.find((item) => item && item.status === 'failed' && item.reason);
        const failureReason = firstFailure ? String(firstFailure.reason) : '';
        const fallbackReason = action === 'delete' ? '未检测到 DSH 删除接口' : '未检测到 DSH 归档接口';
        const requested = Number(res && res.requested) || 0;
        const succeeded = Number(res && res.succeeded) || 0;
        const skipped = Number(res && res.skipped) || 0;
        const failed = Number(res && res.failed) || 0;
        if (res && res.completed === true && failed === 0) {
          if (requested === 0) {
            toast(`${initiativeCode}：未发现待清理会话（成功 0 个 / 跳过 0 个），无需${verb}。`, 'success');
          } else {
            toast(`DSH 会话${verb}完成（${initiativeCode}）：成功 ${succeeded} 个 / 跳过 ${skipped} 个。`, 'success');
          }
          return;
        }
        if (res && res.completed === true && failed > 0 && succeeded > 0) {
          toast(`DSH 会话${verb}部分失败（${initiativeCode}）：成功 ${succeeded} 个 / 跳过 ${skipped} 个 / 失败 ${failed} 个；首条失败原因：${failureReason || fallbackReason}。`, 'warn');
          return;
        }
        if (res && res.completed === true && failed > 0) {
          toast(`DSH 会话${verb}失败（${initiativeCode}）：失败 ${failed} 个 / 成功 0 个 / 跳过 ${skipped} 个；原因：${failureReason || fallbackReason}。`, 'error');
          return;
        }
        if (res && res.timed_out === true) {
          toast(`已向 DSH 下发${verb}指令（${initiativeCode}：${res.session_count || 0} 个已登记会话），但 ${Math.round(waitMs / 1000)} 秒内未收到 DSH 回执；请在 DSH 侧确认清理结果。`, 'warn');
          return;
        }
        toast(`已向 DSH 下发${verb}指令（${initiativeCode}：${res.session_count || 0} 个已登记会话，${res.work_package_count || 0} 个工作包），尚未收到执行回执。`, 'warn');
      },
    });
  }

  function openEditConcurrencyModal(initiativeId) {
    const initiative = findInitiative(initiativeId);
    if (!initiative) return;
    if (initiative.status !== 'ACTIVE' && initiative.status !== 'PAUSED') {
      toast('仅进行中或已急停的需求单可调整并发上限。', 'error');
      return;
    }
    const occupied = state.packages.filter((pkg) => (
      pkg.initiative_id === initiativeId
      && (pkg.status === 'IN_DEV' || pkg.status === 'GATE_CHECKING' || pkg.status === 'IN_REVIEW' || pkg.status === 'MERGING')
    )).length;
    openModal({
      title: `调整并发上限 · ${initiative.code}`,
      subtitle: `${initiative.title}（当前上限 ${initiative.max_concurrency} · 运行中 ${occupied} 个）`,
      submitLabel: '保存并发上限',
      body: `<div class="info-callout">调高上限会立即通知在线执行端认领等待中的工作包；调低上限不会中断已在执行中的工作包，仅限制后续新认领。</div>
        ${textField({ label: '并发上限', name: 'max_concurrency', value: String(initiative.max_concurrency), required: true, type: 'number', attrs: 'min="1" step="1" inputmode="numeric"', mono: true, autofocus: true, hint: '必须为大于等于 1 的正整数。' })}`,
      onSubmit: async (form) => {
        const raw = formValue(form, 'max_concurrency').trim();
        const limit = Number(raw);
        if (!raw || !Number.isInteger(limit) || limit < 1) {
          throw new Error('并发上限必须是大于等于 1 的正整数。');
        }
        const updated = await api(`/api/initiatives/${initiativeId}`, {
          method: 'PATCH',
          body: { max_concurrency: limit },
        });
        toast(`需求单 ${initiative.code} 并发上限已调整为 ${updated && updated.max_concurrency ? updated.max_concurrency : limit}。`, 'success');
        await refreshAll();
        if (state.selectedInitiativeDetailId === initiativeId || state.selectedPackageId !== null) {
          renderDrawer();
        }
      },
    });
  }

  async function openInitiativeProfileModal(initiativeId) {
    const initiative = findInitiative(initiativeId);
    if (!initiative) return;
    const profiles = await fetchWorkflowProfiles();
    if (!profiles.length) {
      toast('未读取到工作流编队；请先在「执行端装配」中新增或修复编队。', 'error');
      return;
    }
    const currentProfileId = hasText(initiative.profile_id) ? String(initiative.profile_id).trim() : '';
    const currentProfile = profiles.find((profile) => profile.id === currentProfileId || profile.name === currentProfileId) || null;
    const fallbackDeliveries = Array.isArray(initiative.delivery_harnesses) && initiative.delivery_harnesses.length
      ? HARNESS_ORDER.filter((id) => initiative.delivery_harnesses.includes(id))
      : (currentProfile ? currentProfile.delivery_harnesses.slice() : profiles[0].delivery_harnesses.slice());
    const selectedDeliveries = fallbackDeliveries.length ? fallbackDeliveries : ['dsh_desktop'];
    const profileSelectValue = currentProfile ? currentProfile.id : '';
    const options = [
      { value: '', label: '保持当前绑定（仅覆盖交付席）' },
      ...profiles.map((profile, index) => ({
        value: profile.id,
        label: `${profile.name}${index === 0 ? '（默认）' : ''} · 审阅席 ${harnessIdLabel(profile.architect_harness)} · 交付席 ${profile.delivery_harnesses.map((id) => harnessIdLabel(id)).join(' / ')}`,
      })),
    ];
    const deliveryChecks = HARNESS_ORDER.map((id) => `<label class="check-field profile-delivery-option">
      <input type="checkbox" data-initiative-delivery value="${esc(id)}" ${selectedDeliveries.includes(id) ? 'checked' : ''}>
      <span class="profile-delivery-copy"><strong>${esc(harnessIdLabel(id))}</strong><span class="form-hint">${HARNESS_AUTO_HARNESSES.has(id) ? '自动抢单交付席' : '仅 MCP + Skill，不自动抢单'}</span></span>
    </label>`).join('');
    const body = `
      <div class="info-callout">当前绑定：<strong>${esc(initiativeProfileName(initiative))}</strong>${initiativeRoutingSummary(initiative) ? `（${esc(initiativeRoutingSummary(initiative))}）` : ''}。切换编队会重新快照审阅席与交付席；仅覆盖交付席则保留当前编队绑定。</div>
      ${selectField({ label: '切换工作流编队', name: 'profile_id', optional: true, value: profileSelectValue, options, hint: '选择编队会重新快照本单的审阅席与允许的交付席列表；选择「保持当前绑定」则只应用下方交付席覆盖。' })}
      <div class="form-field">
        <span class="profile-delivery-heading">覆盖交付席（至少 1 个；自动随所选编队变化）</span>
        <div class="profile-delivery-grid" role="group" aria-label="覆盖交付席">${deliveryChecks}</div>
        <p class="form-hint">选择新编队后若未再改动勾选，将沿用该编队的交付席列表；改动勾选会把自定义交付席作为本单覆盖保存。</p>
      </div>`;
    openModal({
      title: `切换编队 / 覆盖交付席 · ${initiative.code}`,
      subtitle: initiative.title,
      submitLabel: '保存编队路由',
      wide: true,
      body,
      onSubmit: async (form) => {
        const select = form.querySelector('[name="profile_id"]');
        const chosen = select ? select.value : '';
        const checked = Array.from(form.querySelectorAll('[data-initiative-delivery]:checked')).map((input) => input.value);
        const delivery = HARNESS_ORDER.filter((id) => checked.includes(id));
        if (!delivery.length) throw new Error('交付席至少保留 1 个执行端。');
        const chosenProfile = chosen ? profiles.find((profile) => profile.id === chosen) : null;
        if (chosen && !chosenProfile) throw new Error('所选工作流编队不存在，请重新打开弹窗。');
        const baseline = chosenProfile && chosenProfile.id !== (currentProfile ? currentProfile.id : '')
          ? chosenProfile.delivery_harnesses
          : selectedDeliveries;
        const baselineOrdered = HARNESS_ORDER.filter((id) => baseline.includes(id));
        const deliveriesDiffer = delivery.length !== baselineOrdered.length || delivery.some((id, index) => id !== baselineOrdered[index]);
        const profileChanged = Boolean(chosenProfile) && chosenProfile.id !== (currentProfile ? currentProfile.id : '');
        const payload = {};
        if (chosenProfile && profileChanged) payload.profile_id = chosenProfile.id;
        if (deliveriesDiffer) payload.delivery_harnesses = delivery;
        if (!payload.profile_id && !payload.delivery_harnesses) {
          throw new Error('没有需要保存的变更：请选择新的编队或调整交付席覆盖。');
        }
        const updated = await api(`/api/initiatives/${initiativeId}`, { method: 'PATCH', body: payload });
        const routing = initiativeRoutingSummary(updated || initiative);
        toast(`需求单 ${initiative.code} 已更新编队路由：${initiativeProfileName(updated || initiative)}${routing ? `（${routing}）` : ''}。`, 'success');
        await refreshAll();
        if (state.selectedInitiativeDetailId === initiativeId) renderDrawer();
      },
    });
    const form = document.querySelector('#modal-form');
    const select = form ? form.querySelector('[name="profile_id"]') : null;
    if (form && select) {
      select.addEventListener('change', () => {
        const chosenProfile = profiles.find((profile) => profile.id === select.value);
        const wants = chosenProfile ? chosenProfile.delivery_harnesses : selectedDeliveries;
        form.querySelectorAll('[data-initiative-delivery]').forEach((input) => {
          input.checked = wants.includes(input.value);
        });
      });
    }
  }

  function confirmCancelInitiative(initiativeId) {
    const initiative = findInitiative(initiativeId);
    if (!initiative) return;
    if (initiative.status !== 'ACTIVE' && initiative.status !== 'PAUSED') {
      toast('需求单已到终态，不能取消。', 'error');
      return;
    }
    openModal({
      title: '取消需求单',
      subtitle: `${initiative.code} · ${initiative.title}`,
      submitLabel: '确认取消需求单',
      submitVariant: 'danger',
      body: `<p class="confirm-summary">取消需求单 <code class="inline-code">${esc(initiative.code)}</code>，所有未完成工作包与待裁决单都会被关闭为已取消状态，并清理该需求单的临时 worktree、临时分支与绑定。</p><div class="danger-callout">集成分支与基准分支不会被删除，但未完成的工作包无法再继续正常流转。</div><p class="confirm-detail">这是一项破坏性操作；请在确认所有未交付工作已放弃后执行。</p>${renderTechInfoDetails('OPEN（待裁决） → CANCELLED（已取消）')}`,
      onSubmit: async () => {
        const updated = await api(`/api/initiatives/${initiativeId}/cancel`, { method: 'POST' });
        toast(`需求单 ${updated && updated.code ? updated.code : initiative.code} 已取消。`, 'success');
        await refreshAll();
      },
    });
  }

  function confirmCleanupInitiative(initiativeId) {
    const initiative = findInitiative(initiativeId);
    if (!initiative) return;
    openModal({
      title: '兜底清理',
      subtitle: `${initiative.code} · ${initiative.title}`,
      submitLabel: '开始清理',
      body: `<p class="confirm-summary">扫描并移除 <code class="inline-code">${esc(initiative.code)}</code> 残留的临时 worktree 与临时分支，并清除工作包上的 worktree 绑定。</p><p class="confirm-detail">只清理该需求单的临时资源；不会删除集成分支、基准分支或已合入的提交历史。</p>`,
      onSubmit: async () => {
        const report = await api(`/api/initiatives/${initiativeId}/cleanup`, { method: 'POST' });
        const parts = [];
        if (report && Array.isArray(report.removed_worktrees) && report.removed_worktrees.length) parts.push(`worktree ${report.removed_worktrees.length} 个`);
        if (report && Array.isArray(report.removed_branches) && report.removed_branches.length) parts.push(`临时分支 ${report.removed_branches.length} 个`);
        if (report && report.cleared_bindings) parts.push(`绑定 ${report.cleared_bindings} 项`);
        if (report && report.pruned) parts.push('已执行 worktree prune');
        toast(parts.length ? `清理完成：${parts.join('，')}。` : '清理完成：没有发现需要移除的残留。', 'success');
        await refreshAll();
      },
    });
  }

  /* ------------------------------------------------------------------ */
  /* 操作：蓝图编辑 / 锁定                                               */
  /* ------------------------------------------------------------------ */

  async function openEditBlueprintModal(initiativeId) {
    await ensureInitiativeDetail(initiativeId);
    const initiative = findInitiative(initiativeId);
    if (!initiative) return;
    if (initiative.blueprint_locked) {
      toast('蓝图已锁定，不能再直接修订；只能由主人通过「蓝图越界」裁决单修订。', 'info');
      return;
    }
    if (initiative.status !== 'ACTIVE') {
      toast('需求单不在进行中，不能修订蓝图。', 'error');
      return;
    }
    openModal({
      title: `编辑蓝图 · ${initiative.code}`,
      subtitle: `当前 v${initiative.blueprint_version} · 未锁定；保存后版本 +1 并记入时间轴。`,
      wide: true,
      submitLabel: '保存蓝图',
      body: `<div class="info-callout">锁定前由审阅席修订蓝图；锁定后只能由主人通过待裁决收件箱的「蓝图越界」裁决单修订。</div>
        ${renderTechInfoDetails('seat: architect · kind: BLUEPRINT_BOUNDARY')}
        ${textareaField({ label: '蓝图（Markdown）', name: 'blueprint_markdown', value: initiative.blueprint_markdown || '', required: true, placeholder: '目标、架构约束与验收准则…', hint: '内容必须非空；保存会直接生成新的蓝图版本。', mono: true, blueprint: true, rows: 16, autofocus: true })}`,
      onSubmit: async (form) => {
        const blueprint = requireValue(form, 'blueprint_markdown', '蓝图');
        const updated = await api(`/api/initiatives/${initiativeId}/blueprint`, {
          method: 'PUT',
          body: { seat: 'architect', blueprint_markdown: blueprint },
        });
        toast(`蓝图已更新至 v${updated && updated.blueprint_version !== undefined ? updated.blueprint_version : initiative.blueprint_version + 1}。`, 'success');
        await refreshAll();
      },
    });
  }

  async function confirmLockBlueprint(initiativeId) {
    await ensureInitiativeDetail(initiativeId);
    const initiative = findInitiative(initiativeId);
    if (!initiative) return;
    if (initiative.blueprint_locked) {
      toast('蓝图已锁定。', 'info');
      return;
    }
    if (initiative.status !== 'ACTIVE') {
      toast('需求单不在进行中，不能锁定蓝图。', 'error');
      return;
    }
    if (!hasText(initiative.blueprint_markdown)) {
      toast('蓝图正文为空，请先编辑蓝图。', 'error');
      return;
    }
    openModal({
      title: '锁定蓝图并进入调度',
      subtitle: `${initiative.code} · ${initiative.title}`,
      submitLabel: '锁定并进入调度',
      body: `<p class="confirm-summary">确定锁定蓝图 v${initiative.blueprint_version} 吗？</p><div class="warn-callout">锁定时会把「草稿」工作包按依赖转入「待开发」或「等待依赖」，并冻结各席位对蓝图的直接修订。之后只有主人可通过「蓝图越界」裁决单的「在线编辑新蓝图」修订。</div>${renderTechInfoDetails('DRAFT → READY_FOR_DEV / BLOCKED_BY_DEP · BLUEPRINT_BOUNDARY')}`,
      onSubmit: async () => {
        await api(`/api/initiatives/${initiativeId}/lock-blueprint`, { method: 'POST' });
        toast(`蓝图 ${initiative.code} 已锁定，调度已启动。`, 'success');
        await refreshAll();
      },
    });
  }

  /* ------------------------------------------------------------------ */
  /* 操作：裁决单批复                                                    */
  /* ------------------------------------------------------------------ */

  function openResolveModal(decision, action) {
    const allowed = DECISION_ACTIONS[decision.kind] || [];
    if (!allowed.includes(action)) return;
    const kind = DECISION_KINDS[decision.kind] || { label: decision.kind || '裁决单' };
    const pkg = findPackage(decision.work_package_id);
    const initiative = pkg ? findInitiative(pkg.initiative_id) : null;
    const packageLabel = pkg ? `${pkg.code} · ${pkg.title}` : `工作包 #${decision.work_package_id}`;
    const context = `<p class="confirm-detail">${esc(packageLabel)}${initiative ? ` · ${esc(initiative.code)}` : ''} · ${esc(kind.label)} · ${esc(decision.code)}</p>`;
    const adviceLabel = adviceLabelFor(decision);
    const adviceFallback = adviceLabel === '审阅席建议' ? '审阅席尚未给出建议。' : '系统尚未给出提示。';
    const adviceText = humanizeDurations(hasText(decision.architect_advice) ? decision.architect_advice : adviceFallback);
    const advice = `<div class="confirm-quote"><span class="field-label">${esc(adviceLabel)}</span><p>${esc(adviceText)}</p></div>`;

    const submit = async (form) => {
      const payload = { action };
      if (action === 'DIRECTIVE') {
        payload.comment = requireValue(form, 'comment', '批示内容');
      } else if (action === 'UPDATE_BLUEPRINT') {
        payload.blueprint_markdown = requireValue(form, 'blueprint_markdown', '新蓝图');
      } else {
        const comment = formValue(form, 'comment');
        if (comment) payload.comment = comment;
      }
      await api(`/api/decisions/${decision.id}/resolve`, { method: 'POST', body: payload });
      toast(`已提交批复：${ACTION_LABELS[action] || action}。`, 'success');
      await refreshAll();
    };

    if (action === 'ACCEPT_ADVICE') {
      openModal({
        title: `采纳${adviceLabel}`,
        subtitle: `解除 ${decision.code} 的阻塞，工作包回到阻塞前状态。`,
        submitLabel: `确认采纳${adviceLabel}`,
        body: `${context}${advice}${commentField()}`,
        onSubmit: submit,
      });
    } else if (action === 'DIRECTIVE') {
      openModal({
        title: '提交指令批示',
        subtitle: `以明确的批示要求解除 ${decision.code} 的阻塞。`,
        submitLabel: '提交批示',
        body: `${context}${advice}${commentField({ required: true, label: '批示内容' })}`,
        onSubmit: submit,
      });
    } else if (action === 'RESET_RETRIES_AND_CONTINUE') {
      openModal({
        title: '重置计数并继续',
        subtitle: `采纳建议并把 ${pkg ? pkg.code : '该工作包'} 直接送回开发中。`,
        submitLabel: '重置计数继续',
        body: `${context}${advice}<div class="info-callout">将清零触发本次红线的重试计数（门禁失败 / 审阅轮 / 冲突重试，按红线类型），并把工作包送回开发中；执行异常只刷新心跳，不重置业务计数。</div>${commentField()}`,
        onSubmit: submit,
      });
    } else if (action === 'UPDATE_BLUEPRINT') {
      if (!initiative) {
        toast('未找到所属需求单，无法编辑新蓝图。', 'error');
        return;
      }
      openModal({
        title: '在线编辑新蓝图',
        subtitle: `${initiative.code} · 当前 v${initiative.blueprint_version} · 提交即修订并解除阻塞`,
        wide: true,
        submitLabel: '保存并提交批复',
        body: `${context}<div class="warn-callout">提交后将立即以新蓝图修订需求单（版本 +1），并解除 ${decision.code} 对工作包的阻塞；此路径由主人裁决驱动，不受蓝图锁定限制。</div>${textareaField({ label: '新蓝图（Markdown）', name: 'blueprint_markdown', value: initiative.blueprint_markdown || '', required: true, placeholder: '目标、架构约束与验收准则…', hint: '内容必须非空；修订会生成新版本，并写入时间轴与裁决记录。', mono: true, blueprint: true, rows: 16, autofocus: true })}`,
        onSubmit: submit,
      });
    } else if (action === 'APPROVE_HIGH_RISK') {
      openModal({
        title: '放行高风险变更',
        subtitle: `仅对 ${pkg ? pkg.code : '该工作包'} 生效；工作包回到阻塞前状态后继续流转。`,
        submitLabel: '放行高风险',
        body: `${context}<div class="warn-callout">由主人显式放行本次高风险变更。放行不等于合入主干，后续仍按审阅与合入流程推进。</div>${commentField()}`,
        onSubmit: submit,
      });
    } else if (action === 'CANCEL_WORK_PACKAGE') {
      openModal({
        title: '取消工作包',
        subtitle: `取消 ${pkg ? pkg.code : '该工作包'} 并关闭当前裁决单。`,
        submitLabel: '确认取消工作包',
        submitVariant: 'danger',
        body: `${context}<div class="danger-callout">工作包将转为已取消，不能通过正常流转恢复。若仍有残留 worktree 或临时分支，可稍后在需求单工具栏执行「兜底清理」。</div>${commentField({ label: '取消说明' })}`,
        onSubmit: submit,
      });
    }
  }

  /* ------------------------------------------------------------------ */
  /* 已批裁决历史（KPI「已批 N」可点击入口）                             */
  /* ------------------------------------------------------------------ */

  let resolvedHistorySeq = 0;
  let resolvedHistoryState = { seq: 0, items: [], loading: false, loaded: false, error: '', filters: {} };

  function resolvedFilterSelect(label, key, options, current) {
    const optionHtml = options
      .map(([value, text]) => `<option value="${esc(value)}"${value === current ? ' selected' : ''}>${esc(text)}</option>`)
      .join('');
    return `<label class="resolved-filter-field"><span class="field-label">${esc(label)}</span><select class="select" data-resolved-filter="${esc(key)}">${optionHtml}</select></label>`;
  }

  function resolvedHistoryFiltered(stateRef) {
    const filters = stateRef.filters || {};
    return stateRef.items.filter((decision) => {
      const tier = String(decision.owner_tier || 'HUMAN').toUpperCase() === 'ARCHITECT' ? 'ARCHITECT' : 'HUMAN';
      if (filters.tier && filters.tier !== 'ALL' && tier !== filters.tier) return false;
      if (filters.kind && filters.kind !== 'ALL' && String(decision.kind || '') !== filters.kind) return false;
      if (filters.result && filters.result !== 'ALL' && String(decision.resolution_action || '') !== filters.result) return false;
      return true;
    });
  }

  function renderResolvedDecisionCard(decision) {
    const kind = DECISION_KINDS[decision.kind] || { label: decision.kind || '裁决单' };
    const tier = decisionTier(decision);
    const pkg = findPackage(decision.work_package_id);
    const initiative = pkg ? findInitiative(pkg.initiative_id) : null;
    const actionLabel = decision.resolution_action
      ? (ACTION_LABELS[decision.resolution_action] || decision.resolution_action)
      : '未记录动作';
    const resolver = hasText(decision.resolved_by)
      ? actorLabel(decision.resolved_by)
      : (tier === 'ARCHITECT' ? '审阅席' : '主人');
    const packageText = pkg ? `${pkg.code} · ${pkg.title}` : `工作包 #${decision.work_package_id}`;
    const tierLabel = tier === 'HUMAN' ? '待主人拍板' : '审阅席处置中';
    const comment = hasText(decision.resolution_comment)
      ? `<p class="resolved-comment">批示：${esc(humanizeDurations(decision.resolution_comment))}</p>`
      : '';
    return `<article class="resolved-card" data-resolved-id="${decision.id}" data-owner-tier="${tier}" data-decision-kind="${esc(decision.kind || '')}">
      <header class="resolved-head">
        <span class="decision-code">${esc(decision.code)}</span>
        <span class="kind-badge">${esc(kind.label)}</span>
        <span class="tier-badge tier-badge--${tier === 'HUMAN' ? 'human' : 'architect'}">${tierLabel}</span>
        <span class="badge">结果：${esc(actionLabel)}</span>
        <time class="resolved-time">${esc(formatTime(decision.resolved_at || decision.created_at))}</time>
      </header>
      <p class="resolved-package">${esc(packageText)}${initiative ? ` · ${esc(initiative.code)}` : ''}</p>
      ${comment}
      <div class="resolved-meta">批复人：${esc(resolver)} · 创建于 ${esc(formatTime(decision.created_at))}</div>
    </article>`;
  }

  function renderResolvedHistoryList(stateRef) {
    const host = $('#resolved-history-list');
    if (!host) return;
    if (stateRef.loading) {
      host.innerHTML = '<p class="empty-note">正在读取已批裁决历史…</p>';
      return;
    }
    if (stateRef.error) {
      host.innerHTML = `<div class="danger-callout">读取已批裁决历史失败：${esc(stateRef.error)}</div>`;
      return;
    }
    const filtered = resolvedHistoryFiltered(stateRef).sort((a, b) => (
      Number(b.resolved_at || b.created_at || 0) - Number(a.resolved_at || a.created_at || 0)
      || Number(b.id) - Number(a.id)
    ));
    const summary = `<p class="resolved-summary">共已批 <strong>${formatNumber(stateRef.items.length)}</strong> 条 · 当前筛选显示 <strong>${formatNumber(filtered.length)}</strong> 条</p>`;
    if (!filtered.length) {
      host.innerHTML = `${summary}<p class="empty-note">没有符合条件的已批裁决。</p>`;
      return;
    }
    host.innerHTML = `${summary}<div class="resolved-list">${filtered.map(renderResolvedDecisionCard).join('')}</div>`;
  }

  function openResolvedDecisionsModal() {
    const stateRef = {
      seq: ++resolvedHistorySeq,
      items: [],
      loading: true,
      loaded: false,
      error: '',
      filters: { tier: 'ALL', kind: 'ALL', result: 'ALL' },
    };
    resolvedHistoryState = stateRef;
    const tierOptions = [['ALL', '全部层级'], ['HUMAN', '待主人拍板'], ['ARCHITECT', '审阅席处置中']];
    const kindOptions = [['ALL', '全部类型'], ...Object.keys(DECISION_KINDS).map((key) => [key, DECISION_KINDS[key].label])];
    const resultOptions = [['ALL', '全部结果'], ...Object.keys(ACTION_LABELS).map((key) => [key, ACTION_LABELS[key]])];
    openModal({
      title: '已批裁决历史',
      subtitle: '查看已批复的裁决记录，并按层级、类型与结果过滤',
      infoOnly: true,
      submitLabel: '关闭',
      wide: true,
      body: `<div class="resolved-filters" role="group" aria-label="已批裁决过滤条件">
          ${resolvedFilterSelect('层级', 'tier', tierOptions, 'ALL')}
          ${resolvedFilterSelect('类型', 'kind', kindOptions, 'ALL')}
          ${resolvedFilterSelect('结果', 'result', resultOptions, 'ALL')}
        </div>
        <div id="resolved-history-list" class="resolved-history-list" aria-live="polite">正在读取已批裁决历史…</div>`,
    });
    const modal = $('#modal');
    if (!modal) return;
    modal.querySelectorAll('[data-resolved-filter]').forEach((select) => {
      select.addEventListener('change', () => {
        stateRef.filters[select.dataset.resolvedFilter] = select.value;
        renderResolvedHistoryList(stateRef);
      });
    });
    api('/api/decisions?status=RESOLVED')
      .then((items) => {
        if (stateRef.seq !== resolvedHistorySeq) return;
        stateRef.items = Array.isArray(items) ? items : [];
        stateRef.loading = false;
        stateRef.loaded = true;
        stateRef.error = '';
        renderResolvedHistoryList(stateRef);
      })
      .catch((error) => {
        if (stateRef.seq !== resolvedHistorySeq) return;
        stateRef.loading = false;
        stateRef.loaded = true;
        stateRef.error = errorMessage(error);
        renderResolvedHistoryList(stateRef);
      });
  }

  /* ------------------------------------------------------------------ */
  /* 执行端装配                                                          */
  /* ------------------------------------------------------------------ */

  const HARNESS_ORDER = ['antigravity', 'dsh_desktop', 'pi_agent', 'claude_code', 'codex_cli'];
  // 自动交付执行池：DSH Desktop / Pi Agent / Codex（Desktop / CLI）/ Claude Code，
  // 全部带桥接 Worker 并通过 SSE 自动抢单；Antigravity 仅为手动 MCP 接入。
  const HARNESS_AUTO_ORDER = ['dsh_desktop', 'pi_agent', 'codex_cli', 'claude_code'];
  const HARNESS_MANUAL_ORDER = ['antigravity'];
  const HARNESS_AUTO_HARNESSES = new Set(['dsh_desktop', 'pi_agent', 'codex_cli', 'claude_code']);
  const HARNESS_RUNNER_IDS = ['pi_agent', 'codex_cli', 'claude_code'];
  const HARNESS_FALLBACK_LABELS = {
    antigravity: 'Antigravity',
    dsh_desktop: 'DSH Desktop',
    pi_agent: 'Pi Agent',
    claude_code: 'Claude Code',
    codex_cli: 'Codex（Desktop / CLI）',
  };
  const HARNESS_SEAT_IDS = ['architect', 'tech_lead'];
  const HARNESS_SEAT_NAMES = { architect: '审阅席', tech_lead: '交付席' };
  const HARNESS_RUNNER_STATUS = {
    running: { label: '托管运行中', tone: 'badge--ok' },
    paused: { label: '已暂停', tone: 'badge--warn' },
    stopped: { label: '未启用', tone: '' },
    missing_prereq: { label: '缺少前置', tone: 'badge--warn' },
    missing_bridge: { label: '缺少前置（桥接未释放）', tone: 'badge--warn' },
    crashed: { label: '启动异常', tone: 'badge--danger' },
  };
  const HARNESS_EFFORT_OPTIONS = ['off', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max'];
  const HARNESS_PERMISSION_OPTIONS = {
    codex_cli: ['workspace-write', 'read-only', 'danger-full-access'],
    claude_code: ['bypassPermissions', 'acceptEdits', 'auto', 'dontAsk'],
  };
  const HARNESS_RUNNER_PERMISSION_DEFAULTS = {
    codex_cli: 'workspace-write',
    claude_code: 'bypassPermissions',
  };
  const HARNESS_ACTION_LABELS = {
    create: '新建',
    update: '更新',
    release: '释放',
    unchanged: '无变化',
    delete: '删除',
  };
  const HARNESS_ACTION_TONES = {
    create: 'badge--ok',
    update: 'badge--info',
    release: 'badge--accent',
    delete: 'badge--danger',
    unchanged: '',
  };

  const harnessUi = {
    status: null,
    preview: null,
    dshDraft: undefined,
    codexDraft: undefined,
    claudeDraft: undefined,
    profileEditor: null,
    expanded: {},
    runners: null,
    runnersError: null,
    seatsStored: null,
    runnerDrafts: {},
    runnerLogs: {},
    runnerLogsOpen: {},
    runnerBusy: {},
    seq: 0,
  };

  function harnessToken() {
    return window.__AGENT_HUB_DESKTOP_TOKEN__;
  }

  function harnessCanWrite() {
    const token = harnessToken();
    return Boolean(
      harnessUi.status
      && harnessUi.status.write_enabled === true
      && typeof token === 'string'
      && token.length > 0,
    );
  }

  async function harnessApi(path, options = {}) {
    const headers = {};
    if (options.body !== undefined) headers['Content-Type'] = 'application/json';
    const token = harnessToken();
    if (typeof token === 'string' && token.length > 0) headers['X-Agent-Hub-Desktop-Token'] = token;
    let response;
    try {
      response = await fetch(path, {
        method: options.method || 'GET',
        headers,
        body: options.body !== undefined ? JSON.stringify(options.body) : undefined,
        cache: 'no-store',
      });
    } catch (error) {
      throw new Error('无法连接 Agent Hub，请确认服务仍在运行。');
    }
    let text = '';
    try {
      text = await response.text();
    } catch (error) {
      throw new Error('读取响应失败，请重试。');
    }
    let data = null;
    if (text) {
      try {
        data = JSON.parse(text);
      } catch (error) {
        data = null;
      }
    }
    if (!response.ok) {
      const detail = data && data.error && data.error.message ? data.error.message : `请求失败（HTTP ${response.status}）`;
      const failure = new Error(detail);
      failure.status = response.status;
      failure.code = data && data.error ? data.error.code : '';
      throw failure;
    }
    return data;
  }

  function harnessLabel(item, harnessId) {
    if (item && hasText(item.label)) return item.label;
    const id = item && item.harness ? String(item.harness) : String(harnessId || '');
    return HARNESS_FALLBACK_LABELS[id] || id || '执行端';
  }

  function harnessLabelById(harnessId) {
    const harnesses = harnessUi.status && Array.isArray(harnessUi.status.harnesses) ? harnessUi.status.harnesses : [];
    const found = harnesses.find((item) => item && item.harness === harnessId);
    return harnessLabel(found, harnessId);
  }

  function harnessNode(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = String(text);
    return node;
  }

  function harnessCopyButton(label) {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'copy-btn harness-copy-btn';
    button.setAttribute('aria-label', label);
    button.title = label;
    button.innerHTML = ICONS.copy;
    return button;
  }

  function harnessDshHomeValue() {
    const dialog = $('#harness-dialog');
    const input = dialog ? dialog.querySelector('#harness-dsh-home') : null;
    if (input) {
      const value = input.value.trim();
      return value || null;
    }
    const seats = harnessUi.status && harnessUi.status.seats ? harnessUi.status.seats : {};
    return typeof seats.dsh_home === 'string' && seats.dsh_home.trim() ? seats.dsh_home.trim() : null;
  }

  function harnessStaticLabel(harnessId) {
    return HARNESS_FALLBACK_LABELS[harnessId] || String(harnessId || '') || '执行端';
  }

  function normalizeWorkflowProfiles(rawList) {
    const list = Array.isArray(rawList) ? rawList : [];
    const profiles = [];
    for (const item of list) {
      if (!item || typeof item !== 'object') continue;
      const name = typeof item.name === 'string' ? item.name.trim() : '';
      if (!name) continue;
      const architect = HARNESS_ORDER.includes(item.architect_harness) ? item.architect_harness : 'antigravity';
      const delivery = HARNESS_ORDER.filter((id) => Array.isArray(item.delivery_harnesses) && item.delivery_harnesses.includes(id));
      if (!delivery.length) continue;
      profiles.push({
        id: typeof item.id === 'string' ? item.id.trim() : '',
        name,
        architect_harness: architect,
        delivery_harnesses: delivery,
      });
    }
    return profiles;
  }

  function harnessFallbackProfile() {
    const seats = harnessUi.status && harnessUi.status.seats ? harnessUi.status.seats : {};
    const savedLeads = Array.isArray(seats.tech_leads)
      ? seats.tech_leads
      : (seats.tech_lead ? [seats.tech_lead] : ['dsh_desktop']);
    const techLeads = HARNESS_ORDER.filter((id) => savedLeads.includes(id));
    return {
      id: 'default',
      name: '默认编队',
      architect_harness: HARNESS_ORDER.includes(seats.architect) ? seats.architect : 'antigravity',
      delivery_harnesses: techLeads.length ? techLeads : ['dsh_desktop'],
    };
  }

  function harnessSavedProfiles() {
    const seats = harnessUi.status && harnessUi.status.seats ? harnessUi.status.seats : {};
    const profiles = normalizeWorkflowProfiles(seats.profiles);
    return profiles.length ? profiles : [harnessFallbackProfile()];
  }

  function profileIsDualSeat(profile) {
    return Boolean(profile && profile.delivery_harnesses.includes(profile.architect_harness));
  }

  function profileOpeningPrompt(profile) {
    return `你是 Agent Hub【${profile.name}】编队的审阅席，本次需求按该编队推进。`;
  }

  function harnessProfileReferences(harnessId) {
    const profiles = harnessSavedProfiles();
    let architect = 0;
    let delivery = 0;
    for (const profile of profiles) {
      if (profile.architect_harness === harnessId) architect += 1;
      if (profile.delivery_harnesses.includes(harnessId)) delivery += 1;
    }
    return { architect, delivery, total: architect + delivery };
  }

  function harnessReferencedSeats(harnessId) {
    const refs = harnessProfileReferences(harnessId);
    const seats = [];
    if (refs.architect > 0) seats.push('architect');
    if (refs.delivery > 0) seats.push('tech_lead');
    return seats;
  }

  function harnessReferenceText(harnessId) {
    const refs = harnessProfileReferences(harnessId);
    const seatText = refs.architect || refs.delivery
      ? `审阅席 ${refs.architect} 套 · 交付席 ${refs.delivery} 套`
      : '当前编队未引用该执行端';
    return `编队引用：${seatText}`;
  }

  function harnessProfileCardHtml(profile, index, canWrite) {
    const readonlyAttrs = canWrite ? '' : ' disabled title="只读模式：请在桌面端主窗口内嵌模式下修改"';
    const isDefault = index === 0;
    const showDefaultBadge = isDefault && !profile.name.startsWith('默认');
    const dual = profileIsDualSeat(profile);
    const deliveries = profile.delivery_harnesses.map((id) => harnessLabelById(id)).join(' / ');
    return `<article class="harness-profile-card${isDefault ? ' is-default' : ''}" data-profile-id="${esc(profile.id)}" data-profile-index="${index}">
      <div class="harness-profile-main">
        <div class="harness-profile-title-row">
          <strong class="harness-profile-name">${esc(profile.name)}</strong>
          ${showDefaultBadge ? '<span class="badge badge--accent" data-profile-default>默认</span>' : ''}
          ${dual ? `<span class="badge badge--warn harness-dual-badge" data-profile-dual="${esc(profile.architect_harness)}" title="审阅席与交付席为同一执行端：允许同端双席，托管器会同时承担审阅与交付">同端双席</span>` : ''}
        </div>
        <div class="harness-profile-meta">
          <span class="harness-profile-seat"><span class="harness-seat-tag">审阅席</span>${esc(harnessLabelById(profile.architect_harness))}</span>
          <span class="harness-profile-seat"><span class="harness-seat-tag harness-seat-tag--delivery">交付席</span>${esc(deliveries)}</span>
        </div>
      </div>
      <div class="harness-profile-actions">
        <button type="button" class="btn btn--sm" data-profile-action="edit" data-profile-id="${esc(profile.id)}"${readonlyAttrs}>编辑</button>
        <button type="button" class="btn btn--sm" data-profile-action="default" data-profile-id="${esc(profile.id)}"${isDefault ? ' disabled title="已是默认编队"' : readonlyAttrs}>设为默认</button>
        <button type="button" class="btn btn--sm" data-profile-action="copy-prompt" data-profile-id="${esc(profile.id)}" title="复制开场口令：${esc(profileOpeningPrompt(profile))}">复制开场口令</button>
        <button type="button" class="btn btn--sm btn--danger-ghost" data-profile-action="delete" data-profile-id="${esc(profile.id)}"${profilesCanDelete(profile, readonlyAttrs)}>删除</button>
      </div>
    </article>`;
  }

  function profilesCanDelete(_profile, readonlyAttrs) {
    const count = harnessSavedProfiles().length;
    if (count <= 1) return ' disabled title="至少保留一套工作流编队"';
    return readonlyAttrs;
  }

  function harnessProfileEditorHtml(canWrite) {
    const editor = harnessUi.profileEditor;
    if (!editor) return '';
    const isEdit = editor.mode === 'edit';
    const deliveries = HARNESS_ORDER.filter((id) => editor.delivery_harnesses.includes(id));
    const dual = deliveries.includes(editor.architect_harness);
    const disabled = canWrite ? '' : ' disabled title="只读模式：请在桌面端主窗口内嵌模式下修改"';
    const chips = [...HARNESS_AUTO_ORDER, ...HARNESS_MANUAL_ORDER].map((id) => {
      const checked = deliveries.includes(id);
      const runner = HARNESS_AUTO_HARNESSES.has(id);
      const title = runner
        ? `${harnessStaticLabel(id)}：带桥接自动抢单`
        : `${harnessStaticLabel(id)}：仅 MCP + Skill，不后台自动抢单`;
      return `<label class="harness-pool-chip${checked ? ' is-selected' : ''}" title="${esc(title)}">
        <input type="checkbox" class="harness-pool-check" data-profile-delivery="${esc(id)}" value="${esc(id)}" ${checked ? 'checked' : ''} ${disabled}>
        <span class="harness-pool-name">${esc(harnessLabelById(id))}</span>
        ${runner ? '' : '<span class="harness-pool-tag">MCP</span>'}
      </label>`;
    }).join('');
    const options = HARNESS_ORDER.map((id) => `<option value="${esc(id)}" ${id === editor.architect_harness ? 'selected' : ''}>${esc(harnessLabelById(id))}</option>`).join('');
    return `<form class="harness-profile-editor" data-profile-editor data-profile-editor-mode="${isEdit ? 'edit' : 'new'}">
      <div class="harness-profile-editor-head">
        <strong>${isEdit ? '编辑编队' : '新增编队'}</strong>
        ${dual ? `<span class="badge badge--warn harness-dual-badge" data-profile-editor-dual="${esc(editor.architect_harness)}">同端双席</span>` : ''}
      </div>
      <div class="harness-profile-editor-grid">
        <label class="harness-profile-field">
          <span class="harness-field-label">编队名称</span>
          <input class="input" type="text" data-profile-field="name" value="${esc(editor.name)}" placeholder="例如 纯 DSH 闭环 / 全端混编" maxlength="128" autocomplete="off" spellcheck="false" data-autofocus${disabled}>
        </label>
        <label class="harness-profile-field">
          <span class="harness-field-label">审阅席（全 5 端可选）</span>
          <select class="select" data-profile-field="architect"${disabled}>${options}</select>
        </label>
      </div>
      <div class="harness-profile-field">
        <span class="harness-field-label">交付席执行池（至少 1 个；允许与审阅席同端）</span>
        <div class="harness-pool" role="group" aria-label="编队交付席">${chips}</div>
      </div>
      ${dual ? `<p class="harness-dsh-note harness-dsh-note--warn">同端双席：审阅席与交付席均为「${esc(harnessLabelById(editor.architect_harness))}」，允许保存；该端会同时配置审阅席 MCP 与交付席桥接 / Skill。</p>` : ''}
      <div class="harness-profile-editor-foot">
        <span class="harness-detail-hint">保存后立即写入并刷新托管状态；已绑定需求单保留建单/切换时的路由快照。</span>
        <div class="harness-profile-editor-actions">
          <button type="button" class="btn btn--sm btn--ghost" data-profile-editor-cancel>取消</button>
          <button type="submit" class="btn btn--sm harness-btn-emphasis" data-profile-editor-save${disabled}>${isEdit ? '保存编队修改' : '保存新编队'}</button>
        </div>
      </div>
    </form>`;
  }

  function harnessProfilesSectionHtml(canWrite) {
    const profiles = harnessSavedProfiles();
    const readonlyAttrs = canWrite ? '' : ' disabled title="只读模式：请在桌面端主窗口内嵌模式下修改"';
    return `<section class="harness-panel harness-panel--profiles" aria-label="工作流编队">
      <div class="harness-panel-head">
        <div>
          <h3 class="harness-panel-title">工作流编队（可自由新增多套）</h3>
          <p class="harness-panel-sub">审阅席 1 + 交付席 1~N</p>
        </div>
        <button type="button" class="btn btn--sm btn--primary" data-profile-action="new"${readonlyAttrs}>+ 新增编队</button>
      </div>
      ${harnessProfileEditorHtml(canWrite)}
      <div class="harness-profile-list">${profiles.map((profile, index) => harnessProfileCardHtml(profile, index, canWrite)).join('')}</div>
      <p class="harness-profile-note">首套为默认编队，用于未绑定需求单的兜底路由；复制开场口令不会改动配置。</p>
    </section>`;
  }

  function harnessBridgeClientKind(client) {
    const live = state.status && typeof state.status === 'object' ? state.status : null;
    const summary = live && live.sse_subscribers_by_client ? live : (harnessUi.status || null);
    return bridgeClientKind(summary, client);
  }

  function harnessBridgeKind() {
    const live = state.status && typeof state.status === 'object' ? state.status : null;
    const summary = live && live.sse_subscribers_by_client ? live : (harnessUi.status || null);
    return bridgeBadgeKind(summary);
  }

  function bridgePrefix(client) {
    const found = BRIDGE_ENDS.find((end) => end.client === client);
    return found ? found.short : 'DSH';
  }

  function harnessBridgeBadgeHtml(client = 'dsh_bridge') {
    const kind = harnessBridgeClientKind(client);
    const prefix = bridgePrefix(client);
    const label = kind === 'online' ? `${prefix} 桥接在线` : kind === 'offline' ? `${prefix} 桥接离线` : `${prefix} 桥接未知`;
    const tone = kind === 'online' ? 'badge--ok' : kind === 'offline' ? 'badge--warn' : '';
    const statusText = kind === 'online' ? '在线' : kind === 'offline' ? '离线' : '状态未知';
    return `<span class="badge ${tone}" data-harness-bridge-badge data-bridge-client="${client}" data-bridge-kind="${kind}" data-harness-state="bridge" data-harness-state-value="${kind}" title="${prefix} 桥接${statusText}">${label}</span>`;
  }

  function updateHarnessBridgeBadge() {
    const dialog = $('#harness-dialog');
    if (!dialog || !dialog.open) return;
    dialog.querySelectorAll('[data-harness-bridge-badge]').forEach((node) => {
      const client = node.getAttribute('data-bridge-client') || 'dsh_bridge';
      const kind = harnessBridgeClientKind(client);
      const prefix = bridgePrefix(client);
      node.className = `badge ${kind === 'online' ? 'badge--ok' : kind === 'offline' ? 'badge--warn' : ''}`.trim();
      node.setAttribute('data-bridge-kind', kind);
      node.setAttribute('data-harness-state-value', kind);
      node.textContent = kind === 'online' ? `${prefix} 桥接在线` : kind === 'offline' ? `${prefix} 桥接离线` : `${prefix} 桥接未知`;
      node.title = kind === 'online'
        ? `${prefix} 桥接在线：桥接事件流已连接`
        : kind === 'offline'
          ? `${prefix} 桥接离线：未检测到桥接事件流连接`
          : `${prefix} 桥接状态未知：服务端未返回按客户端统计`;
    });
  }

  function harnessPluginPlan(steps) {
    const list = Array.isArray(steps) ? steps.map((step) => String(step || '')) : [];
    const joined = list.join('\n');
    return {
      devProtected: joined.includes('开发态') && (joined.includes('保留') || joined.includes('保护')),
      degraded: joined.includes('未找到 DSH 官方桌面 CLI')
        || joined.includes('安装 dsh-hub-bridge 插件失败')
        || joined.includes('手动安装'),
      restart: joined.includes('重启'),
      installed: joined.includes('已通过 DSH 官方桌面 CLI 安装') || joined.includes('已安装并已启用'),
    };
  }

  function harnessPluginPlanSummary(plan, kind) {
    if (plan.devProtected) {
      return '开发态已保护：保留现有开发态源码链接，不执行覆盖安装；请重启 DSH Desktop 并在 Plugins 页面确认 dsh-hub-bridge 已启用。';
    }
    if (plan.degraded) {
      return kind === 'applied'
        ? '已降级为手动安装：桥接文件与 Skill 已保留，请按下方步骤手动安装 dsh-hub-bridge 插件。'
        : '未探测到可用的 DSH 官方桌面 CLI：装配将降级为手动安装，桥接文件与 Skill 仍会释放。';
    }
    if (kind === 'applied') {
      return plan.installed
        ? '已通过 DSH 官方桌面 CLI 安装 dsh-hub-bridge 插件；请重启 DSH Desktop 使桥接插件生效。'
        : '插件安装动作已执行；请按下方提示确认插件状态。';
    }
    return '将调用 DSH 官方桌面 CLI 自动安装 dsh-hub-bridge 插件；安装后请重启 DSH Desktop 使插件生效。';
  }

  function harnessPluginStatusText(bridge) {
    if (!bridge || typeof bridge !== 'object') return '';
    const spec = typeof bridge.plugin_spec === 'string' && bridge.plugin_spec.trim() ? bridge.plugin_spec.trim() : '';
    if (bridge.is_dev_link) {
      return `开发态已保护：当前插件来源 ${spec || 'link:...'}，装配与卸载都会保留开发态源码链接。`;
    }
    if (bridge.plugin_installed && bridge.plugin_enabled) {
      return `插件已安装并已启用${spec ? `（${spec}）` : ''}；如刚完成安装，请重启 DSH Desktop 使桥接生效。`;
    }
    if (bridge.plugin_installed) {
      return `插件已安装但尚未启用${spec ? `（${spec}）` : ''}；请重启 DSH Desktop 并在 Plugins 页面启用 dsh-hub-bridge。`;
    }
    return '插件尚未安装；一键装配会尝试通过 DSH 官方桌面 CLI 自动安装。';
  }

  function harnessRunnerInfo(id) {
    const payload = harnessUi.runners;
    if (!payload || !Array.isArray(payload.runners)) return null;
    return payload.runners.find((info) => info && info.id === id) || null;
  }

  function harnessRunnerStatusMeta(id) {
    const info = harnessRunnerInfo(id);
    const key = info && typeof info.status === 'string' ? info.status : '';
    const meta = HARNESS_RUNNER_STATUS[key];
    if (meta) return { key, label: meta.label, tone: meta.tone };
    return { key: key || 'unknown', label: '托管状态未知', tone: '' };
  }

  function harnessRunnerStatusBadgeHtml(id) {
    const meta = harnessRunnerStatusMeta(id);
    const info = harnessRunnerInfo(id);
    const detail = info && info.last_error ? `：${String(info.last_error)}` : '';
    return `<span class="badge ${meta.tone}" data-harness-runner-badge="${esc(id)}" data-runner-state="${esc(meta.key)}" title="${esc(`托管状态：${meta.label}${detail}`)}">${esc(meta.label)}</span>`;
  }

  function harnessRunnerSavedConfig(id) {
    const seats = harnessUi.status && harnessUi.status.seats ? harnessUi.status.seats : {};
    const configs = seats.runner_configs && typeof seats.runner_configs === 'object' ? seats.runner_configs : {};
    const raw = configs[id] && typeof configs[id] === 'object' ? configs[id] : {};
    return {
      model: typeof raw.model === 'string' ? raw.model : '',
      thinking_effort: typeof raw.thinking_effort === 'string' ? raw.thinking_effort : '',
      permission_mode: typeof raw.permission_mode === 'string' ? raw.permission_mode : '',
      paused: Boolean(raw.paused),
    };
  }

  function harnessRunnerDraft(id) {
    const saved = harnessRunnerSavedConfig(id);
    const draft = harnessUi.runnerDrafts[id] || {};
    return {
      model: draft.model !== undefined ? draft.model : saved.model,
      thinking_effort: draft.thinking_effort !== undefined ? draft.thinking_effort : saved.thinking_effort,
      permission_mode: draft.permission_mode !== undefined ? draft.permission_mode : saved.permission_mode,
    };
  }

  function harnessStoredSeatValue(field) {
    const stored = harnessUi.seatsStored && harnessUi.seatsStored.seats ? harnessUi.seatsStored.seats : null;
    const seats = stored || (harnessUi.status && harnessUi.status.seats ? harnessUi.status.seats : {});
    const value = seats[field];
    return typeof value === 'string' && value.trim() ? value.trim() : '';
  }

  function harnessCodexHomeValue() {
    if (harnessUi.codexDraft !== undefined) return harnessUi.codexDraft.trim();
    return harnessStoredSeatValue('codex_home');
  }

  function harnessClaudeConfigDirValue() {
    if (harnessUi.claudeDraft !== undefined) return harnessUi.claudeDraft.trim();
    return harnessStoredSeatValue('claude_config_dir');
  }

  function harnessRunnerDirty() {
    for (const id of HARNESS_RUNNER_IDS) {
      const saved = harnessRunnerSavedConfig(id);
      const draft = harnessRunnerDraft(id);
      if (String(draft.model || '').trim() !== String(saved.model || '').trim()) return true;
      if (String(draft.thinking_effort || '').trim() !== String(saved.thinking_effort || '').trim()) return true;
      if (id !== 'pi_agent' && String(draft.permission_mode || '').trim() !== String(saved.permission_mode || '').trim()) return true;
    }
    if (harnessUi.dshDraft !== undefined && harnessUi.dshDraft.trim() !== harnessStoredSeatValue('dsh_home')) return true;
    if (harnessUi.codexDraft !== undefined && harnessUi.codexDraft.trim() !== harnessStoredSeatValue('codex_home')) return true;
    if (harnessUi.claudeDraft !== undefined && harnessUi.claudeDraft.trim() !== harnessStoredSeatValue('claude_config_dir')) return true;
    return false;
  }

  function harnessRunnerConfigsPayload() {
    const seats = harnessUi.status && harnessUi.status.seats ? harnessUi.status.seats : {};
    const saved = seats.runner_configs && typeof seats.runner_configs === 'object' ? seats.runner_configs : {};
    const next = {};
    Object.keys(saved).forEach((key) => {
      if (saved[key] && typeof saved[key] === 'object') next[key] = { ...saved[key] };
    });
    for (const id of HARNESS_RUNNER_IDS) {
      const draft = harnessRunnerDraft(id);
      const prev = next[id] && typeof next[id] === 'object' ? next[id] : {};
      const config = { ...prev };
      const model = String(draft.model || '').trim();
      const effort = String(draft.thinking_effort || '').trim();
      if (model) config.model = model; else delete config.model;
      if (effort) config.thinking_effort = effort; else delete config.thinking_effort;
      if (id !== 'pi_agent') {
        const permission = String(draft.permission_mode || '').trim();
        if (permission) config.permission_mode = permission; else delete config.permission_mode;
      }
      config.paused = Boolean(prev.paused);
      if (config.model || config.thinking_effort || config.permission_mode || config.paused) next[id] = config;
      else delete next[id];
    }
    return next;
  }

  function harnessWorkerReleaseText(worker, bridgeName) {
    if (!worker || typeof worker !== 'object') return `未探测到 ${bridgeName} 释放状态`;
    if (worker.released) return `${bridgeName} 已释放且与内嵌版本一致`;
    if (worker.installed) return `${bridgeName} 已检测到目录，但内容不完整或已过期，需要重新装配`;
    return `${bridgeName} 尚未释放`;
  }

  function harnessMcpStatusText(item, label) {
    const mcp = item && item.mcp && typeof item.mcp === 'object' ? item.mcp : null;
    if (!mcp) return `${label}：未探测到 MCP 状态`;
    if (mcp.configured) {
      if (mcp.url_mismatch) {
        const url = mcp.configured_url === null || mcp.configured_url === undefined ? '未知地址' : String(mcp.configured_url);
        return `${label}：已配置但端口不匹配（${url}）`;
      }
      const command = mcp.configured_command ? `（${String(mcp.configured_command)}）` : '';
      return `${label}：已接入${command}`;
    }
    return `${label}：尚未接入`;
  }

  function harnessSkillStatusText(item, seat) {
    const skills = Array.isArray(item && item.skills) ? item.skills : [];
    const found = skills.find((skill) => skill && skill.seat === seat);
    if (!found) return '未探测到 Skill';
    if (!found.installed) return '未安装';
    return found.matches_embedded ? '已安装且与内嵌版本一致' : '已安装但内容已过期';
  }

  function harnessRunnerFieldDisabled(canWrite) {
    return canWrite ? '' : ' disabled title="只读模式：请在桌面端主窗口内嵌模式下修改"';
  }

  function harnessRunnerPermissionSelectHtml(id, value, canWrite) {
    const options = HARNESS_PERMISSION_OPTIONS[id];
    if (!options) return '';
    const defaultValue = HARNESS_RUNNER_PERMISSION_DEFAULTS[id] || '';
    const list = options.slice();
    if (value && !list.includes(value)) list.push(value);
    const optionHtml = [
      `<option value=""${value ? '' : ' selected'}>默认（${esc(defaultValue)}）</option>`,
      ...list.map((option) => `<option value="${esc(option)}"${value === option ? ' selected' : ''}>${esc(option)}</option>`),
    ].join('');
    return `<label class="harness-runner-field">
      <span class="harness-field-label">权限档位</span>
      <select class="select harness-runner-input" data-harness-runner-field="permission_mode" data-runner-id="${esc(id)}"${harnessRunnerFieldDisabled(canWrite)}>${optionHtml}</select>
    </label>`;
  }

  function harnessRunnerConsoleHtml(id, item, canWrite) {
    const info = harnessRunnerInfo(id);
    const runnerEnabled = Boolean(harnessUi.runners && harnessUi.runners.enabled === true);
    const meta = harnessRunnerStatusMeta(id);
    const config = harnessRunnerDraft(id);
    const busy = Boolean(harnessUi.runnerBusy[id]);
    const readonlyNote = canWrite ? '' : '<div class="harness-dsh-note harness-dsh-note--warn">只读模式：托管参数与暂停/重启按钮已禁用；请在桌面端主窗口内嵌模式下修改并保存。</div>';
    const runnerDisabledNote = runnerEnabled ? '' : '<div class="harness-dsh-note harness-dsh-note--warn">托管器在当前模式已禁用（--smoke 或未启用桌面托管）；可查看状态与日志，暂停/恢复与重启不可用。</div>';
    const errorNote = harnessUi.runnersError
      ? `<div class="harness-dsh-note harness-dsh-note--warn">读取托管状态失败：${esc(harnessUi.runnersError)}</div>`
      : '';
    const lastError = info && info.last_error
      ? `<div class="harness-dsh-note harness-dsh-note--warn">最近错误：${esc(String(info.last_error))}</div>`
      : '';
    const paused = info && info.effective_config ? Boolean(info.effective_config.paused) : meta.key === 'paused';
    const toggleLabel = paused ? '恢复托管' : '暂停托管';
    const actionDisabled = !canWrite || !runnerEnabled || busy;
    const actionReason = !canWrite
      ? '只读模式：请在桌面端主窗口内嵌模式下操作'
      : !runnerEnabled
        ? '托管器在当前模式已禁用（--smoke 或未启用桌面托管）'
        : busy ? '正在处理中，请稍候' : '';
    const actionAttrs = actionDisabled ? ` disabled title="${esc(actionReason)}"` : '';
    const pidText = info && info.pid ? `PID ${info.pid}` : '无活动进程';
    const restartText = info && Number(info.restart_count) > 0 ? ` · 已重启 ${formatNumber(Number(info.restart_count))} 次` : '';
    const logsCount = info && Number.isFinite(Number(info.recent_logs_count)) ? Number(info.recent_logs_count) : 0;
    const logsOpen = Boolean(harnessUi.runnerLogsOpen[id]);
    const logsState = harnessUi.runnerLogs[id] || null;
    let logsBody;
    if (logsState && logsState.loading) {
      logsBody = '<div class="harness-runner-empty">正在读取托管日志…</div>';
    } else if (logsState && logsState.error) {
      logsBody = `<div class="harness-dsh-missing">读取托管日志失败：${esc(logsState.error)}</div>`;
    } else if (logsState && logsState.payload && Array.isArray(logsState.payload.logs)) {
      const entries = logsState.payload.logs;
      logsBody = entries.length
        ? entries.map((entry) => `<div class="harness-runner-log-line"><span class="harness-log-stream">${esc(String(entry && entry.stream ? entry.stream : 'log'))}</span><code>${esc(String(entry && entry.line ? entry.line : ''))}</code></div>`).join('')
        : '<div class="harness-runner-empty">暂无托管日志（最近 stderr / stdout 会显示在这里）。</div>';
    } else {
      logsBody = '<div class="harness-runner-empty">展开后读取最近托管日志。</div>';
    }
    const refreshLogsDisabled = logsState && logsState.loading ? ' disabled' : '';
    const permissionField = id === 'pi_agent'
      ? '<div class="harness-runner-field"><span class="harness-field-label">权限档位</span><div class="harness-dsh-meta">Pi Agent 无独立权限档位，沿用 Pi CLI 自身配置。</div></div>'
      : harnessRunnerPermissionSelectHtml(id, config.permission_mode, canWrite);
    return `<div class="harness-runner-console" data-harness-runner-console="${esc(id)}">
      <div class="harness-runner-head">
        <span class="harness-runner-title">托管控制台</span>
        ${harnessRunnerStatusBadgeHtml(id)}
        <span class="harness-runner-meta">${esc(pidText)}${esc(restartText)} · 最近日志 ${formatNumber(logsCount)} 条</span>
        <button type="button" class="btn btn--sm harness-runner-refresh" data-harness-runner-action="refresh" data-runner-id="${esc(id)}" title="重新读取托管状态">刷新状态</button>
      </div>
      ${readonlyNote}
      ${runnerDisabledNote}
      ${errorNote}
      ${lastError}
      <div class="harness-runner-grid">
        <label class="harness-runner-field">
          <span class="harness-field-label">模型</span>
          <input class="input harness-mono harness-runner-input" type="text" data-harness-runner-field="model" data-runner-id="${esc(id)}" value="${esc(config.model)}" placeholder="留空使用 CLI 默认模型" autocomplete="off" spellcheck="false"${harnessRunnerFieldDisabled(canWrite)}>
        </label>
        <label class="harness-runner-field">
          <span class="harness-field-label">思考深度 / effort</span>
          <input class="input harness-mono harness-runner-input" type="text" list="harness-effort-list" data-harness-runner-field="thinking_effort" data-runner-id="${esc(id)}" value="${esc(config.thinking_effort)}" placeholder="留空使用默认（如 high）" autocomplete="off" spellcheck="false"${harnessRunnerFieldDisabled(canWrite)}>
        </label>
        ${permissionField}
      </div>
      <div class="harness-runner-actions">
        <button type="button" class="btn btn--sm" data-harness-runner-action="toggle" data-runner-id="${esc(id)}"${actionAttrs}>${toggleLabel}</button>
        <button type="button" class="btn btn--sm" data-harness-runner-action="restart" data-runner-id="${esc(id)}"${actionAttrs}>重启托管</button>
        <span class="harness-detail-hint">${canWrite ? '模型 / effort / 权限修改后点击本区右上角『保存底座配置』生效；也可用上方按钮立即暂停/恢复或重启。' : '只读模式：模型 / effort / 权限与写操作均不可更改。'}</span>
      </div>
      <details class="harness-runner-logs" data-harness-runner-logs="${esc(id)}"${logsOpen ? ' open' : ''}>
        <summary>查看托管日志（最近 ${formatNumber(logsCount)} 条）</summary>
        <div class="harness-runner-logs-body" data-runner-logs-body="${esc(id)}">
          ${logsBody}
          <div class="harness-runner-logs-actions">
            <button type="button" class="btn btn--sm" data-harness-runner-action="logs" data-runner-id="${esc(id)}"${refreshLogsDisabled}>刷新日志</button>
          </div>
        </div>
      </details>
    </div>`;
  }

  function harnessDirectoryOverrideHtml(inputId, probeAttr, probePath, value, label, canWrite) {
    const disabled = harnessRunnerFieldDisabled(canWrite);
    return `<div class="harness-dsh-field">
      <label class="harness-field-label" for="${esc(inputId)}">${esc(label)}</label>
      <div class="harness-dsh-meta">当前生效探测路径：${probePath ? `<code ${probeAttr}>${esc(probePath)}</code>` : '（未探测到）'}</div>
      <input class="input harness-mono" id="${esc(inputId)}" type="text" placeholder="留空回退环境变量 / 默认目录（需为绝对路径）" value="${esc(value)}" autocomplete="off" spellcheck="false"${disabled}>
    </div>`;
  }

  function harnessSingleSeatActionsHtml(harnessId) {
    const canWrite = harnessCanWrite();
    const readonlyAttrs = canWrite ? '' : ' disabled title="只读模式：请在桌面端主窗口内嵌模式下执行"';
    const row = (seat, label) => `<div class="harness-single-seat" data-harness-single-seat="${seat}">
      <span class="harness-field-label">${label}</span>
      <div class="harness-single-seat-actions">
        <button type="button" class="btn btn--sm" data-harness-action="preview-seat" data-harness-seat-role="${seat}">预览${label}</button>
        <button type="button" class="btn btn--sm harness-btn-emphasis" data-harness-action="apply-seat" data-harness-seat-role="${seat}"${readonlyAttrs}>装配${label}</button>
        <button type="button" class="btn btn--sm btn--danger-ghost" data-harness-action="uninstall-seat" data-harness-seat-role="${seat}"${readonlyAttrs}>卸载${label}</button>
      </div>
    </div>`;
    return `<div class="harness-single-seats" aria-label="单席位装配与卸载">
      <div class="harness-field-label">单席位装配与卸载（${esc(harnessReferenceText(harnessId))}）</div>
      ${row('architect', '审阅席')}
      ${row('tech_lead', '交付席')}
    </div>`;
  }

  // F2：行内只保留席位 / 就绪结论 / 实时运行态三类信号，客户端检测、MCP、Skill、桥接细项收进详情。
  function harnessDetailStatusHtml(item) {
    const id = String(item && item.harness ? item.harness : '');
    const assembly = harnessAssemblyStates(item);
    const mcp = item && item.mcp && typeof item.mcp === 'object' ? item.mcp : null;
    const mcpBadge = mcp && mcp.configured
      ? (mcp.url_mismatch
        ? `<span class="badge badge--warn" data-harness-mcp-badge="mismatch" title="${esc(harnessMcpStatusText(item, 'MCP'))}">MCP 端口不匹配</span>`
        : `<span class="badge badge--ok" data-harness-mcp-badge="configured" title="${esc(harnessMcpStatusText(item, 'MCP'))}">MCP 已接入</span>`)
      : `<span class="badge" data-harness-mcp-badge="missing" title="${esc(harnessMcpStatusText(item, 'MCP'))}">MCP 未接入</span>`;
    const invalid = item && item.config_invalid !== null && item.config_invalid !== undefined && String(item.config_invalid).trim() !== '';
    return `<div class="harness-detail-status" data-harness-detail-status>
      <span class="badge ${assembly.clientDetected ? 'badge--ok' : ''}" data-harness-state="client" data-harness-state-value="${assembly.clientDetected ? 'detected' : 'missing'}">${assembly.clientDetected ? '客户端已检测' : '未检测到客户端'}</span>
      ${mcpBadge}
      <span class="badge ${assembly.configReady ? 'badge--ok' : 'badge--warn'}" data-harness-state="config" data-harness-state-value="${assembly.configReady ? 'configured' : 'missing'}" title="${esc(assembly.configDetail)}">${assembly.configReady ? 'MCP+Skill 已配置' : 'MCP+Skill 未配置'}</span>
      ${id === 'dsh_desktop' ? harnessBridgeBadgeHtml('dsh_bridge') : ''}
      ${invalid ? `<span class="badge badge--danger" data-harness-state="config-invalid" title="${esc(String(item.config_invalid))}">配置损坏</span>` : ''}
    </div>`;
  }

  function harnessCodexDetailHtml(item, seats) {
    const status = harnessUi.status || {};
    const worker = item.worker && typeof item.worker === 'object' ? item.worker : {};
    const workerDir = typeof worker.dir === 'string' ? worker.dir : '';
    const files = Number.isFinite(Number(worker.files)) ? Number(worker.files) : 0;
    const probePath = typeof status.codex_home === 'string'
      ? status.codex_home
      : (typeof seats.codex_home === 'string' ? seats.codex_home : '');
    const configPath = typeof item.config_path === 'string' ? item.config_path : '';
    const cliPath = typeof item.cli_path === 'string' ? item.cli_path : '';
    const hubUrl = status.hub_url ? String(status.hub_url) : '';
    const normalizedDir = workerDir.replace(/\\/g, '/');
    const workerCmd = workerDir ? `node "${normalizedDir}/worker.mjs" --base-url ${hubUrl}` : '';
    const readonlyAttrs = harnessCanWrite() ? '' : ' disabled title="只读模式：请在桌面端主窗口内嵌模式下执行"';
    const workerText = harnessWorkerReleaseText(worker, 'codex-hub-bridge');
    const workerTone = worker.released ? 'badge--ok' : worker.installed ? 'badge--warn' : '';
    return `${harnessDetailStatusHtml(item)}
      <div class="harness-dsh harness-codex-probe">
        <div class="harness-dsh-field">
          <span class="harness-field-label">Codex（Desktop / CLI）探测</span>
          <div class="harness-dsh-meta">MCP 配置文件：${configPath ? `<code data-harness-codex-config-path>${esc(configPath)}</code>` : '（未探测到 config.toml）'} · CLI：${cliPath ? `<code data-harness-codex-cli>${esc(cliPath)}</code>` : '（未探测到 codex）'}</div>
        </div>
        ${harnessDirectoryOverrideHtml('harness-codex-home', 'data-harness-codex-home-probe', probePath, harnessCodexHomeValue(), '自定义目录覆写（codex_home）', harnessCanWrite())}
        <div class="harness-dsh-meta">目录解析优先级：用户自定义 codex_home &gt; 环境变量 CODEX_HOME &gt; ~/.codex；装配无损写入 [mcp_servers.agent-hub]，保留用户 openai_base_url / model_providers。</div>
        <div class="harness-dsh-meta">${esc(harnessMcpStatusText(item, 'MCP（审阅席）'))} · 审阅席 Skill：${esc(harnessSkillStatusText(item, 'architect'))}</div>
        <div class="harness-dsh-meta">交付席 Skill（hub-tech-lead）：${esc(harnessSkillStatusText(item, 'tech_lead'))}</div>
        <div class="harness-dsh-field">
          <span class="harness-field-label">codex-hub-bridge 释放状态</span>
          <div class="harness-dsh-meta"><span class="badge ${workerTone}" data-harness-codex-bridge-status="${worker.released ? 'released' : worker.installed ? 'outdated' : 'missing'}">${esc(workerText)}</span> · 已探测 ${formatNumber(files)} 个文件</div>
          ${workerDir
            ? `<div class="copy-line">
                <code data-harness-codex-bridge-dir>${esc(workerDir)}</code>
                <button type="button" class="copy-btn harness-copy-btn" aria-label="复制 codex-hub-bridge 目录" title="复制 codex-hub-bridge 目录">${ICONS.copy}</button>
              </div>`
            : '<div class="harness-dsh-missing">未探测到 codex-hub-bridge 释放目录</div>'}
        </div>
        <div class="harness-dsh-meta">托管状态：${harnessRunnerStatusBadgeHtml('codex_cli')} · 桥接实时事件流：${harnessBridgeBadgeHtml('codex_bridge')}</div>
      </div>
      ${harnessRunnerConsoleHtml('codex_cli', item, harnessCanWrite())}
      ${harnessSingleSeatActionsHtml('codex_cli')}
      <div class="harness-detail-actions">
        <button type="button" class="btn btn--sm btn--danger-ghost" data-harness-action="uninstall"${readonlyAttrs}>卸载 Codex 配置与桥接</button>
        <span class="harness-detail-hint">卸载会先备份 config.toml、Skill 与 codex-hub-bridge（如已释放）</span>
      </div>
      <details class="harness-troubleshoot">
        <summary>排障路径与降级/启动命令</summary>
        <div class="harness-troubleshoot-body">
          <p>codex-hub-bridge 目录：<code>${esc(workerDir || '（未探测到）')}</code>；释放状态：${esc(workerText)}</p>
          <p>降级手动启动命令（仅极端排障；正常由托管器自动拉起）：</p>
          <div class="copy-line">
            <code data-harness-codex-worker-cmd>${esc(workerCmd || '（尚未释放 codex-hub-bridge，请先执行一键装配）')}</code>
            <button type="button" class="copy-btn harness-copy-btn" aria-label="复制 Codex Worker 启动命令" title="复制 Codex Worker 启动命令">${ICONS.copy}</button>
          </div>
          <p>手动启动前可用环境变量指定目录与运行参数：<code>CODEX_HOME</code>（或自定义目录覆写）、<code>AGENT_HUB_CODEX_MODEL</code>、<code>AGENT_HUB_CODEX_EFFORT</code>、<code>AGENT_HUB_CODEX_SANDBOX_MODE</code>。</p>
          <p>排障：桥接通过 -c 覆盖 approval_policy / sandbox_mode / mcp_servers.agent-hub，不传 --ignore-user-config，保留用户 config.toml；托管状态为「缺少前置」时确认 node 与 Codex CLI 已探测、codex-hub-bridge 已释放；「启动异常」时展开「查看托管日志」核对最近 stderr，或点「重启托管」。</p>
        </div>
      </details>`;
  }

  function harnessClaudeDetailHtml(item, seats) {
    const status = harnessUi.status || {};
    const worker = item.worker && typeof item.worker === 'object' ? item.worker : {};
    const workerDir = typeof worker.dir === 'string' ? worker.dir : '';
    const files = Number.isFinite(Number(worker.files)) ? Number(worker.files) : 0;
    const probePath = typeof status.claude_config_dir === 'string'
      ? status.claude_config_dir
      : (typeof seats.claude_config_dir === 'string' ? seats.claude_config_dir : '');
    const configPath = typeof item.config_path === 'string' ? item.config_path : '';
    const cliPath = typeof item.cli_path === 'string' ? item.cli_path : '';
    const hubUrl = status.hub_url ? String(status.hub_url) : '';
    const normalizedDir = workerDir.replace(/\\/g, '/');
    const workerCmd = workerDir ? `node "${normalizedDir}/worker.mjs" --base-url ${hubUrl}` : '';
    const readonlyAttrs = harnessCanWrite() ? '' : ' disabled title="只读模式：请在桌面端主窗口内嵌模式下执行"';
    const workerText = harnessWorkerReleaseText(worker, 'claude-hub-bridge');
    const workerTone = worker.released ? 'badge--ok' : worker.installed ? 'badge--warn' : '';
    return `${harnessDetailStatusHtml(item)}
      <div class="harness-dsh harness-claude-probe">
        <div class="harness-dsh-field">
          <span class="harness-field-label">Claude Code 探测</span>
          <div class="harness-dsh-meta">MCP 配置文件：${configPath ? `<code data-harness-claude-config-path>${esc(configPath)}</code>` : '（未探测到 Claude 配置文件）'} · CLI：${cliPath ? `<code data-harness-claude-cli>${esc(cliPath)}</code>` : '（未探测到 claude）'}</div>
        </div>
        ${harnessDirectoryOverrideHtml('harness-claude-config-dir', 'data-harness-claude-dir-probe', probePath, harnessClaudeConfigDirValue(), '自定义目录覆写（claude_config_dir）', harnessCanWrite())}
        <div class="harness-dsh-meta">目录解析优先级：用户自定义 claude_config_dir &gt; 环境变量 CLAUDE_CONFIG_DIR &gt; ~/.claude；配置文件默认 ~/.claude.json（自定义目录时兼容处理）。</div>
        <div class="harness-dsh-meta">${esc(harnessMcpStatusText(item, 'MCP 状态'))} · 审阅席 Skill：${esc(harnessSkillStatusText(item, 'architect'))}</div>
        <div class="harness-dsh-meta">交付席 Skill（hub-tech-lead）：${esc(harnessSkillStatusText(item, 'tech_lead'))}</div>
        <div class="harness-dsh-field">
          <span class="harness-field-label">claude-hub-bridge 释放状态</span>
          <div class="harness-dsh-meta"><span class="badge ${workerTone}" data-harness-claude-bridge-status="${worker.released ? 'released' : worker.installed ? 'outdated' : 'missing'}">${esc(workerText)}</span> · 已探测 ${formatNumber(files)} 个文件</div>
          ${workerDir
            ? `<div class="copy-line">
                <code data-harness-claude-bridge-dir>${esc(workerDir)}</code>
                <button type="button" class="copy-btn harness-copy-btn" aria-label="复制 claude-hub-bridge 目录" title="复制 claude-hub-bridge 目录">${ICONS.copy}</button>
              </div>`
            : '<div class="harness-dsh-missing">未探测到 claude-hub-bridge 释放目录</div>'}
        </div>
        <div class="harness-dsh-meta">托管状态：${harnessRunnerStatusBadgeHtml('claude_code')} · 桥接实时事件流：${harnessBridgeBadgeHtml('claude_bridge')}</div>
      </div>
      ${harnessRunnerConsoleHtml('claude_code', item, harnessCanWrite())}
      ${harnessSingleSeatActionsHtml('claude_code')}
      <div class="harness-detail-actions">
        <button type="button" class="btn btn--sm btn--danger-ghost" data-harness-action="uninstall"${readonlyAttrs}>卸载 Claude 配置与桥接</button>
        <span class="harness-detail-hint">卸载会先备份 MCP 配置、Skill 与 claude-hub-bridge（如已释放）</span>
      </div>
      <details class="harness-troubleshoot">
        <summary>排障路径与降级/启动命令</summary>
        <div class="harness-troubleshoot-body">
          <p>claude-hub-bridge 目录：<code>${esc(workerDir || '（未探测到）')}</code>；释放状态：${esc(workerText)}</p>
          <p>降级手动启动命令（仅极端排障；正常由托管器自动拉起）：</p>
          <div class="copy-line">
            <code data-harness-claude-worker-cmd>${esc(workerCmd || '（尚未释放 claude-hub-bridge，请先执行一键装配）')}</code>
            <button type="button" class="copy-btn harness-copy-btn" aria-label="复制 Claude Worker 启动命令" title="复制 Claude Worker 启动命令">${ICONS.copy}</button>
          </div>
          <p>手动启动前可用环境变量指定目录与运行参数：<code>CLAUDE_CONFIG_DIR</code>（或自定义目录覆写）、<code>AGENT_HUB_CLAUDE_MODEL</code>、<code>AGENT_HUB_CLAUDE_EFFORT</code>、<code>AGENT_HUB_CLAUDE_PERMISSION_MODE</code>。</p>
          <p>排障：桥接使用临时单包 MCP 配置与 --strict-mcp-config，默认 --permission-mode bypassPermissions，不改写用户配置文件；托管状态为「缺少前置」时确认 node 与 Claude CLI 已探测、claude-hub-bridge 已释放；「启动异常」时展开「查看托管日志」核对最近 stderr，或点「重启托管」。</p>
        </div>
      </details>`;
  }

  function harnessDshDetailHtml(item, seats) {
    const status = harnessUi.status || {};
    const bridge = item.bridge && typeof item.bridge === 'object' ? item.bridge : {};
    const bridgeDir = typeof bridge.dir === 'string' ? bridge.dir : '';
    const cliPath = typeof bridge.dsh_cli_path === 'string' ? bridge.dsh_cli_path : '';
    const pluginSpec = typeof bridge.plugin_spec === 'string' ? bridge.plugin_spec : '';
    const dshHomeValue = harnessUi.dshDraft !== undefined
      ? harnessUi.dshDraft
      : (typeof seats.dsh_home === 'string' ? seats.dsh_home : '');
    const normalizedDir = bridgeDir.replace(/\\/g, '/');
    const pluginCmd = bridgeDir ? `plugin_manager(action="install_bundle", target="${normalizedDir}")` : '';
    const sseCount = status.sse_subscribers === null || status.sse_subscribers === undefined ? '0' : String(status.sse_subscribers);
    const bridgeBlock = bridgeDir
      ? `<div class="harness-dsh-field">
          <span class="harness-field-label">Bridge 目录</span>
          <div class="copy-line">
            <code data-harness-bridge-dir>${esc(bridgeDir)}</code>
            <button type="button" class="copy-btn harness-copy-btn" aria-label="复制 Bridge 目录" title="复制 Bridge 目录">${ICONS.copy}</button>
          </div>
        </div>`
      : '';
    const cliBlock = `<div class="harness-dsh-field">
        <span class="harness-field-label">官方 CLI 探测路径</span>
        ${cliPath
          ? `<div class="copy-line">
              <code data-harness-dsh-cli>${esc(cliPath)}</code>
              <button type="button" class="copy-btn harness-copy-btn" aria-label="复制官方 CLI 路径" title="复制官方 CLI 路径">${ICONS.copy}</button>
            </div>`
          : '<div class="harness-dsh-missing">未探测到 DSH 官方桌面 CLI（dsh.cmd），装配时将降级为手动安装</div>'}
      </div>`;
    const sourceBlock = `<div class="harness-dsh-field">
        <span class="harness-field-label">当前插件来源</span>
        ${pluginSpec
          ? `<div class="copy-line">
              <code data-harness-plugin-spec>${esc(pluginSpec)}</code>
              <button type="button" class="copy-btn harness-copy-btn" aria-label="复制插件来源" title="复制插件来源">${ICONS.copy}</button>
            </div>`
          : `<div class="harness-dsh-missing">${bridge.plugin_installed ? '已安装，但未读到插件来源' : '未安装 dsh-hub-bridge 插件'}</div>`}
      </div>`;
    const devNote = bridge.is_dev_link
      ? '<div class="harness-dsh-note harness-dsh-note--warn">开发态已保护：检测到开发态插件链接，装配与卸载都会保留源码链接，不执行覆盖安装或卸载。</div>'
      : '';
    const bridgeStateText = bridge.released
      ? 'Bridge 已释放且与内嵌版本一致'
      : (bridgeDir ? 'Bridge 已检测到目录但需重新装配' : 'Bridge 未释放');
    const pluginStateText = bridge.plugin_installed
      ? ((bridge.plugin_enabled || bridge.is_dev_link) ? '插件已安装并已启用' : '插件未启用')
      : '插件未安装';
    const readonlyAttrs = harnessCanWrite() ? '' : ' disabled title="请在桌面端主窗口内嵌模式下执行"';
    return `${harnessDetailStatusHtml(item)}
      <div class="harness-dsh">
        <div class="harness-dsh-row">
          <label class="harness-field-label" for="harness-dsh-home">DSH_HOME 目录探测</label>
          <div class="harness-dsh-input">
            <input class="input harness-mono" id="harness-dsh-home" type="text" placeholder="例如 D:/dsh_home" autocomplete="off" spellcheck="false" value="${esc(dshHomeValue)}">
            <button type="button" class="btn btn--sm" data-harness-reprobe>重新探测</button>
          </div>
        </div>
        ${bridgeBlock}
        ${cliBlock}
        ${sourceBlock}
        <div class="harness-dsh-meta" data-harness-dsh-bridge>${esc(`Bridge 状态：${bridgeStateText} · ${pluginStateText}`)}</div>
        ${devNote}
        <div class="harness-dsh-meta">实时事件流订阅数：<span data-harness-sse-count>${esc(sseCount)}</span></div>
        <div class="harness-dsh-meta" data-harness-dsh-mcp>${esc(harnessMcpStatusText(item, 'MCP（审阅席）'))} · 审阅席 Skill：${esc(harnessSkillStatusText(item, 'architect'))} · 交付席 Skill（hub-tech-lead）：${esc(harnessSkillStatusText(item, 'tech_lead'))}</div>
      </div>
      ${harnessSingleSeatActionsHtml('dsh_desktop')}
      <div class="harness-detail-actions">
        <button type="button" class="btn btn--sm btn--danger-ghost" data-harness-action="uninstall"${readonlyAttrs}>卸载 DSH 配置与插件</button>
        <span class="harness-detail-hint">卸载会先备份 Skill；开发态链接会保留</span>
      </div>
      <details class="harness-troubleshoot">
        <summary>排障路径与降级/启动命令</summary>
        <div class="harness-troubleshoot-body">
          <p>桥接文件目录：<code>${esc(bridgeDir || '（未探测到）')}</code></p>
          <p>插件状态：${esc(harnessPluginStatusText(bridge) || '（未知）')}</p>
          <p>手动安装命令（降级备用）：</p>
          <div class="copy-line">
            <code data-harness-plugin-cmd>${esc(pluginCmd)}</code>
            <button type="button" class="copy-btn harness-copy-btn" aria-label="复制 plugin_manager 命令" title="复制命令">${ICONS.copy}</button>
          </div>
          <p>降级顺序：DSH 官方桌面 CLI 自动安装 → 失败或缺失时执行上面的 plugin_manager 命令（或在 Plugins → Add plugin 选择桥接目录）→ 重启 DSH Desktop 并在 Plugins 页面启用 dsh-hub-bridge。</p>
          <p>启动命令：装配完成后重启 DSH Desktop，桥接插件会随宿主启动并连接 ?client=dsh_bridge。</p>
        </div>
      </details>`;
  }

  function harnessPiDetailHtml(item, seats) {
    const status = harnessUi.status || {};
    const extension = item.extension && typeof item.extension === 'object' ? item.extension : {};
    const extensionDir = typeof extension.dir === 'string' ? extension.dir : '';
    const piDir = typeof seats.pi_agent_dir === 'string' && seats.pi_agent_dir.trim()
      ? seats.pi_agent_dir.trim()
      : '';
    const files = Number.isFinite(Number(extension.files)) ? Number(extension.files) : 0;
    const releasedText = extension.released
      ? '已释放且与内嵌版本一致'
      : extension.installed
        ? '已检测到扩展目录，但内容不完整或已过期，需要重新装配'
        : '尚未释放';
    const cliPath = typeof item.cli_path === 'string' ? item.cli_path : '';
    const hubUrl = status.hub_url ? String(status.hub_url) : '';
    const normalizedDir = extensionDir.replace(/\\/g, '/');
    const workerCmd = extensionDir ? `node "${normalizedDir}/worker.mjs" --base-url ${hubUrl}` : '';
    const extensionCmd = extensionDir ? `pi --extension "${normalizedDir}"` : '';
    const readonlyAttrs = harnessCanWrite() ? '' : ' disabled title="请在桌面端主窗口内嵌模式下执行"';
    return `${harnessDetailStatusHtml(item)}
      <div class="harness-pi-probe">
        <div class="harness-dsh-field">
          <span class="harness-field-label">Pi Agent 目录</span>
          ${piDir
            ? `<div class="copy-line">
                <code data-harness-pi-dir>${esc(piDir)}</code>
                <button type="button" class="copy-btn harness-copy-btn" aria-label="复制 Pi Agent 目录" title="复制 Pi Agent 目录">${ICONS.copy}</button>
              </div>`
            : '<div class="harness-dsh-missing">未探测到 Pi Agent 目录（pi_agent_dir）</div>'}
        </div>
        <div class="harness-dsh-field">
          <span class="harness-field-label">扩展目录探测</span>
          ${extensionDir
            ? `<div class="copy-line">
                <code data-harness-pi-extension-dir>${esc(extensionDir)}</code>
                <button type="button" class="copy-btn harness-copy-btn" aria-label="复制扩展目录" title="复制扩展目录">${ICONS.copy}</button>
              </div>`
            : '<div class="harness-dsh-missing">未找到 pi-hub-bridge 扩展目录</div>'}
        </div>
        <div class="harness-dsh-field">
          <span class="harness-field-label">扩展文件</span>
          <div class="harness-pi-meta">已探测 <strong data-harness-pi-files>${esc(files)}</strong> 个文件 · ${esc(releasedText)}</div>
        </div>
        <div class="harness-dsh-field">
          <span class="harness-field-label">Pi CLI 探测路径</span>
          ${cliPath
            ? `<div class="copy-line">
                <code data-harness-pi-cli>${esc(cliPath)}</code>
                <button type="button" class="copy-btn harness-copy-btn" aria-label="复制 Pi CLI 路径" title="复制 Pi CLI 路径">${ICONS.copy}</button>
              </div>`
            : '<div class="harness-dsh-missing">未探测到 Pi CLI（pi / pi.cmd / pi.exe），可由 AGENT_HUB_PI_CMD 指定</div>'}
        </div>
        <div class="harness-dsh-meta">托管状态：${harnessRunnerStatusBadgeHtml('pi_agent')} · 桥接实时事件流：${harnessBridgeBadgeHtml('pi_bridge')} · 内嵌 10 个运行期文件（不含 test/ 与 test-kit/）</div>
        <div class="harness-dsh-meta" data-harness-pi-mcp>${esc(harnessMcpStatusText(item, 'MCP（审阅席）'))} · 审阅席 Skill：${esc(harnessSkillStatusText(item, 'architect'))} · 交付席 Skill（hub-tech-lead）：${esc(harnessSkillStatusText(item, 'tech_lead'))}</div>
      </div>
      ${harnessRunnerConsoleHtml('pi_agent', item, harnessCanWrite())}
      ${harnessSingleSeatActionsHtml('pi_agent')}
      <div class="harness-detail-actions">
        <button type="button" class="btn btn--sm btn--danger-ghost" data-harness-action="uninstall"${readonlyAttrs}>卸载 Pi 扩展与 Skill</button>
        <span class="harness-detail-hint">卸载会先备份扩展目录与对应 Skill</span>
      </div>
      <details class="harness-troubleshoot">
        <summary>排障路径与降级/启动命令</summary>
        <div class="harness-troubleshoot-body">
          <p>降级手动启动 Pi Agent 交付席 Worker（仅极端排障；正常勾选 Pi Agent 后由托管器自动拉起）：</p>
          <div class="copy-line">
            <code data-harness-pi-worker-cmd>${esc(workerCmd)}</code>
            <button type="button" class="copy-btn harness-copy-btn" aria-label="复制 Worker 启动命令" title="复制 Worker 启动命令">${ICONS.copy}</button>
          </div>
          <p>降级手动加载扩展：</p>
          <div class="copy-line">
            <code data-harness-pi-extension-cmd>${esc(extensionCmd)}</code>
            <button type="button" class="copy-btn harness-copy-btn" aria-label="复制扩展手动加载命令" title="复制扩展手动加载命令">${ICONS.copy}</button>
          </div>
          <p>排障：普通交互式 pi 会话保持静默，仅保留 /hub 查询；托管交付由 Worker 注入 AGENT_HUB_WORK_PACKAGE_ID 后拉起 pi --mode rpc；Worker 通过 ?client=pi_bridge 自动抢单，若未抢单请检查交付席池是否勾选 Pi Agent、托管状态与 SSE 订阅数。托管状态为「缺少前置」时确认 node 与 Pi CLI 已探测、扩展已释放；「启动异常」时展开「查看托管日志」核对最近 stderr，或点「重启托管」。</p>
        </div>
      </details>`;
  }

  function harnessGenericDetailHtml(item) {
    const id = String(item.harness);
    const configPath = typeof item.config_path === 'string' ? item.config_path : '';
    const readonlyAttrs = harnessCanWrite() ? '' : ' disabled title="请在桌面端主窗口内嵌模式下执行"';
    return `${harnessDetailStatusHtml(item)}
      <div class="harness-generic-probe">
        <div class="harness-dsh-field">
          <span class="harness-field-label">配置文件路径探测</span>
          ${configPath
            ? `<div class="copy-line">
                <code data-harness-config-path>${esc(configPath)}</code>
                <button type="button" class="copy-btn harness-copy-btn" aria-label="复制配置路径" title="复制配置路径">${ICONS.copy}</button>
              </div>`
            : '<div class="harness-dsh-missing">未探测到配置文件路径</div>'}
        </div>
        <div class="harness-dsh-meta">${id === 'antigravity' ? '手动 MCP 接入：仅 MCP + Skill，不自动抢单；勾选后也不会由托管器拉起 Worker。 ' : ''}装配写入 MCP 条目与对应席位 Skill；预览可先查看将写入的片段。</div>
        <div class="harness-dsh-meta" data-harness-generic-mcp>${esc(harnessMcpStatusText(item, 'MCP（审阅席）'))} · 审阅席 Skill：${esc(harnessSkillStatusText(item, 'architect'))} · 交付席 Skill（hub-tech-lead）：${esc(harnessSkillStatusText(item, 'tech_lead'))}</div>
      </div>
      ${harnessSingleSeatActionsHtml(id)}
      <div class="harness-detail-actions">
        <button type="button" class="btn btn--sm btn--danger-ghost" data-harness-action="uninstall"${readonlyAttrs}>卸载配置</button>
        <span class="harness-detail-hint">卸载会先自动备份，再移除 MCP 条目与对应 Skill</span>
      </div>
      <details class="harness-troubleshoot">
        <summary>排障路径与降级/启动命令</summary>
        <div class="harness-troubleshoot-body">
          <p>排障路径：核对上面的配置文件路径与 MCP 条目中的 agent-hub 命令是否指向当前 CLI。</p>
          <p>降级方式：一键装配不可用时，点击「预览」复制将写入的片段后手动合并到配置文件，再重启对应客户端。</p>
        </div>
      </details>`;
  }

  // F2/F19：细项拆成客户端已检测 / MCP+Skill 已配置 / 桥接可接单三态；行内只收敛为单一就绪结论。
  function harnessAssemblyStates(item) {
    const id = String(item.harness || '');
    const autoPool = HARNESS_AUTO_HARNESSES.has(id);
    const clientDetected = item.client_detected === true;
    const mcp = item.mcp && typeof item.mcp === 'object' ? item.mcp : null;
    const mcpReady = Boolean(mcp && mcp.configured && !mcp.url_mismatch);
    const installedSkills = Array.isArray(item.skills) ? item.skills.filter((skill) => skill && skill.installed) : [];
    const referencedSeats = harnessReferencedSeats(id);
    const requiredSeats = referencedSeats.length ? referencedSeats : ['architect', 'tech_lead'];
    const skillSeats = new Set(installedSkills.map((skill) => skill.seat));
    const skillsReady = installedSkills.length > 0 && requiredSeats.every((seat) => skillSeats.has(seat));
    const configReady = mcpReady && skillsReady;
    const configDetail = configReady
      ? 'MCP 已接入，且被编队引用的席位 Skill 均已安装。'
      : `MCP：${mcpReady ? '已接入' : (mcp && mcp.url_mismatch ? '端口不匹配' : '未接入')}；Skill：${skillsReady ? '已安装' : '未齐备'}`;
    let bridgeReady = false;
    let bridgeDetail = '';
    if (id === 'dsh_desktop') {
      const bridge = item.bridge && typeof item.bridge === 'object' ? item.bridge : null;
      const released = Boolean(bridge && bridge.released);
      const pluginReady = Boolean(bridge && bridge.plugin_installed && (bridge.plugin_enabled || bridge.is_dev_link));
      const online = harnessBridgeClientKind('dsh_bridge') === 'online';
      bridgeReady = released && pluginReady && online;
      if (!released) bridgeDetail = 'dsh-hub-bridge 尚未释放或需要重新装配';
      else if (!pluginReady) bridgeDetail = bridge && bridge.plugin_installed ? '插件已安装但未启用' : '插件未安装';
      else if (!online) bridgeDetail = 'DSH 桥接当前不在线';
      else bridgeDetail = 'DSH 桥接在线，且插件与 Bridge 已就绪。';
    } else if (id === 'pi_agent' || id === 'codex_cli' || id === 'claude_code') {
      const isPi = id === 'pi_agent';
      const asset = isPi ? item.extension : item.worker;
      const released = Boolean(asset && typeof asset === 'object' && asset.released);
      const runner = harnessRunnerInfo(id);
      const runnerState = runner && runner.status ? String(runner.status) : '';
      const runnerMeta = HARNESS_RUNNER_STATUS[runnerState] || null;
      bridgeReady = released && runnerState === 'running';
      if (!released) {
        bridgeDetail = isPi
          ? (asset && asset.installed ? 'Pi 扩展需更新' : 'Pi 扩展未释放')
          : (asset && asset.installed ? '桥接 Worker 需更新' : '桥接 Worker 未释放');
      } else if (!runner) {
        bridgeDetail = '未读取到托管状态';
      } else if (runnerState === 'running') {
        bridgeDetail = '托管运行中，桥接可接单。';
      } else {
        bridgeDetail = `托管状态：${runnerMeta ? runnerMeta.label : (runnerState || '未知')}`;
      }
    } else {
      // Antigravity：手动 MCP 接入，不自动抢单，不经过托管桥接。
      bridgeReady = configReady;
      bridgeDetail = '手动 MCP 接入，不自动抢单。';
    }
    const ready = autoPool && clientDetected && mcpReady && skillsReady && bridgeReady;
    const gapReasons = [];
    if (!clientDetected) gapReasons.push('客户端未检测到');
    if (!mcpReady) gapReasons.push('MCP 未接入');
    if (!skillsReady) gapReasons.push('Skill 未齐备');
    if (!bridgeReady) gapReasons.push(bridgeDetail);
    return {
      id,
      autoPool,
      clientDetected,
      mcpReady,
      skillsReady,
      configReady,
      configDetail,
      bridgeReady,
      bridgeDetail,
      ready,
      gapReasons,
    };
  }

  function harnessReadinessBadgeHtml(item, assembly, refs) {
    const unassigned = !refs || refs.total <= 0;
    const invalid = item && item.config_invalid !== null && item.config_invalid !== undefined && String(item.config_invalid).trim() !== '';
    if (invalid) {
      return `<span class="badge badge--danger" data-harness-state="readiness" data-harness-readiness="config-invalid" title="${esc(`现有配置文件无法解析，已停止写入：${String(item.config_invalid)}`)}">配置损坏</span>`;
    }
    if (!assembly.clientDetected) {
      return '<span class="badge" data-harness-state="readiness" data-harness-readiness="missing-client" title="未检测到客户端或 CLI，展开详情可查看探测路径">未检测到客户端</span>';
    }
    if (!assembly.autoPool) {
      if (assembly.configReady) {
        return '<span class="badge badge--accent" data-harness-state="readiness" data-harness-readiness="manual" title="手动 MCP 接入：MCP 与对应 Skill 已就绪，不自动抢单">仅 MCP · 就绪</span>';
      }
      return `<span class="badge badge--warn" data-harness-state="readiness" data-harness-readiness="missing-config" title="${esc(`待装配：${assembly.configDetail}`)}">待装配：缺 Skill·MCP</span>`;
    }
    if (!assembly.configReady) {
      return `<span class="badge badge--warn" data-harness-state="readiness" data-harness-readiness="missing-config" title="${esc(`待装配：${assembly.configDetail}`)}">待装配：缺 Skill·MCP</span>`;
    }
    if (!assembly.ready) {
      return `<span class="badge badge--warn" data-harness-state="readiness" data-harness-readiness="bridge-pending" title="${esc(assembly.bridgeDetail)}">待装配：桥接未就绪</span>`;
    }
    if (unassigned) {
      return '<span class="badge badge--ok" data-harness-state="readiness" data-harness-readiness="standby" title="客户端、MCP+Skill 与桥接均已就绪，但当前编队未引用">已就绪</span>';
    }
    return '<span class="badge badge--ok" data-harness-state="readiness" data-harness-readiness="ready" title="客户端、MCP+Skill 与桥接全部就绪，可接单">可接单</span>';
  }

  function harnessRuntimeBadgeHtml(item, id, refs, assembly) {
    if (!refs || refs.total <= 0) return '';
    if (!assembly || !assembly.clientDetected) return '';
    if (id === 'dsh_desktop') {
      const bridge = item.bridge && typeof item.bridge === 'object' ? item.bridge : null;
      if (!bridge) return '';
      if (bridge.is_dev_link) {
        return '<span class="badge badge--warn" data-harness-runtime="dev-link" data-harness-state="bridge" data-harness-state-value="dev-link" title="开发态已保护：保留源码链接，不执行覆盖安装">开发态</span>';
      }
      if (bridge.released || bridge.plugin_installed) return harnessBridgeBadgeHtml('dsh_bridge');
      return '';
    }
    if (HARNESS_RUNNER_IDS.includes(id) && refs.delivery > 0) {
      return harnessRunnerInfo(id) ? harnessRunnerStatusBadgeHtml(id) : '';
    }
    return '';
  }

  function harnessRowHtml(item, index, seats, canWrite) {
    const id = String(item.harness);
    const label = harnessLabel(item, id);
    const expanded = Boolean(harnessUi.expanded[id]);
    const refs = harnessProfileReferences(id);
    const autoSeats = harnessReferencedSeats(id);
    const autoSeatText = autoSeats.length ? autoSeats.map((seat) => HARNESS_SEAT_NAMES[seat]).join(' + ') : '未引用';
    const unassigned = refs.total === 0;
    const unassignedReason = '未加入编队，可展开详情按单席位装配';
    let seatBadge;
    if (unassigned) {
      seatBadge = '<span class="badge" title="当前编队未引用该执行端">未指派</span>';
    } else if (refs.architect > 0 && refs.delivery > 0) {
      seatBadge = `<span class="badge badge--accent" data-harness-ref-reviewer="${esc(id)}" data-harness-ref-delivery="${esc(id)}" title="${esc(`被 ${refs.architect} 套编队选为审阅席、${refs.delivery} 套编队选为交付席`)}">审阅·交付 ×${refs.total}</span>`;
    } else if (refs.architect > 0) {
      seatBadge = `<span class="badge badge--accent" data-harness-ref-reviewer="${esc(id)}" title="${esc(`被 ${refs.architect} 套编队选为审阅席`)}">审阅席 ×${refs.architect}</span>`;
    } else {
      seatBadge = `<span class="badge badge--ok" data-harness-ref-delivery="${esc(id)}" title="${esc(`被 ${refs.delivery} 套编队选为交付席`)}">交付席 ×${refs.delivery}</span>`;
    }

    const assembly = harnessAssemblyStates(item);
    const readinessBadge = harnessReadinessBadgeHtml(item, assembly, refs);
    const runtimeBadge = harnessRuntimeBadgeHtml(item, id, refs, assembly);
    const unassignedHint = unassigned
      ? `<span class="harness-row-hint" data-harness-unassigned-hint>${esc(unassignedReason)}</span>`
      : '';
    const previewTitle = unassigned ? unassignedReason : `预览自动覆盖被编队引用的席位：${autoSeatText}`;
    const applyTitle = unassigned
      ? unassignedReason
      : (canWrite ? `一键装配自动覆盖被编队引用的席位：${autoSeatText}` : '只读模式：请在桌面端主窗口内嵌模式下执行');
    const previewDisabled = unassigned ? ' disabled' : '';
    const applyDisabled = unassigned || !canWrite ? ' disabled' : '';

    let detailHtml;
    if (id === 'dsh_desktop') detailHtml = harnessDshDetailHtml(item, seats);
    else if (id === 'pi_agent') detailHtml = harnessPiDetailHtml(item, seats);
    else if (id === 'codex_cli') detailHtml = harnessCodexDetailHtml(item, seats);
    else if (id === 'claude_code') detailHtml = harnessClaudeDetailHtml(item, seats);
    else detailHtml = harnessGenericDetailHtml(item);

    return `<article class="harness-row" data-harness-id="${esc(id)}" data-harness-index="${index}" data-harness-expanded="${expanded ? 'true' : 'false'}">
      <div class="harness-row-main">
        <h3 class="harness-row-title">${esc(label)}</h3>
        <div class="harness-row-seats">${seatBadge}</div>
        <div class="harness-row-badges">${readinessBadge}${runtimeBadge}${unassignedHint}</div>
        <div class="harness-row-actions">
          <button type="button" class="btn btn--sm" data-harness-action="preview" data-harness-auto-seats="${esc(autoSeats.join(','))}" title="${esc(previewTitle)}"${previewDisabled}>预览</button>
          <button type="button" class="btn btn--sm harness-btn-emphasis" data-harness-action="apply" data-harness-auto-seats="${esc(autoSeats.join(','))}" title="${esc(applyTitle)}"${applyDisabled}>一键装配</button>
          <button type="button" class="btn btn--sm btn--ghost harness-detail-toggle" data-harness-toggle="${esc(id)}" aria-expanded="${expanded ? 'true' : 'false'}" aria-controls="harness-detail-${esc(id)}" title="${expanded ? '收起详情' : '展开详情'}">${expanded ? '收起' : '详情'}${ICONS.chevronDown}</button>
        </div>
      </div>
      <div class="harness-row-detail" id="harness-detail-${esc(id)}" data-harness-detail="${esc(id)}"${expanded ? '' : ' hidden'}>${detailHtml}</div>
    </article>`;
  }

  function harnessChangeElement(change) {
    const item = harnessNode('div', 'harness-change');
    const head = harnessNode('div', 'harness-change-head');
    const path = harnessNode('code', 'harness-path', change && change.path !== null && change.path !== undefined ? change.path : '');
    const actionKey = change && change.action ? String(change.action) : 'unchanged';
    const tone = HARNESS_ACTION_TONES[actionKey] || '';
    const actionBadge = harnessNode('span', `badge ${tone}`.trim(), HARNESS_ACTION_LABELS[actionKey] || actionKey);
    const exists = harnessNode('span', 'harness-change-exists', change && change.exists ? '已存在' : '不存在');
    head.append(path, actionBadge, exists);
    item.append(head);

    if (change && typeof change.summary === 'string' && change.summary.trim()) {
      item.append(harnessNode('p', 'harness-change-summary', change.summary));
    }
    if (change && typeof change.backup === 'string' && change.backup.trim()) {
      item.append(harnessNode('div', 'harness-change-meta', `自动备份：${change.backup}（以实际写入时间为准）`));
    }
    if (change && change.content !== null && change.content !== undefined) {
      const wrap = harnessNode('div', 'harness-change-content');
      const contentHead = harnessNode('div', 'harness-change-content-head');
      contentHead.append(
        harnessNode('span', 'harness-field-label', '将写入的片段'),
        harnessCopyButton('复制代码片段'),
      );
      const pre = harnessNode('pre', 'code-block harness-change-pre', change.content);
      wrap.append(contentHead, pre);
      item.append(wrap);
    }
    const files = change && Array.isArray(change.files) ? change.files : [];
    if (files.length) {
      item.append(harnessNode('div', 'harness-field-label', `释放文件（${files.length}）`));
      const list = harnessNode('ul', 'harness-files');
      files.forEach((file) => list.append(harnessNode('li', '', file)));
      item.append(list);
    }
    return item;
  }

  function harnessPreviewSeatText(preview) {
    if (Array.isArray(preview.seats) && preview.seats.length) {
      return preview.seats.map((seat) => HARNESS_SEAT_NAMES[seat] || seat).join(' + ');
    }
    if (preview.seat && HARNESS_SEAT_NAMES[preview.seat]) return HARNESS_SEAT_NAMES[preview.seat];
    return preview.kind === 'uninstalled' ? '全部席位' : '';
  }

  function appendHarnessPlanBody(container, plan, preview) {
    const changes = Array.isArray(plan.changes) ? plan.changes : [];
    if (preview.kind !== 'uninstalled') {
      if (changes.length) {
        const list = harnessNode('div', 'harness-change-list');
        changes.forEach((change) => list.append(harnessChangeElement(change || {})));
        container.append(list);
      } else {
        container.append(harnessNode('p', 'harness-empty', '没有需要变更的文件。'));
      }
    }
    const steps = Array.isArray(plan.manualSteps) ? plan.manualSteps : [];
    if (preview.harness === 'dsh_desktop' && preview.kind !== 'uninstalled') {
      const pluginPlan = harnessPluginPlan(steps);
      const planBox = harnessNode('div', `harness-plugin-plan${pluginPlan.devProtected || pluginPlan.degraded ? ' harness-plugin-plan--warn' : ''}`);
      planBox.append(harnessNode('div', 'harness-plugin-plan-title', '插件自动安装动作'));
      planBox.append(harnessNode('p', 'harness-plugin-plan-summary', harnessPluginPlanSummary(pluginPlan, preview.kind)));
      if (preview.kind === 'applied') {
        const harnesses = harnessUi.status && Array.isArray(harnessUi.status.harnesses) ? harnessUi.status.harnesses : [];
        const dsh = harnesses.find((entry) => entry && entry.harness === 'dsh_desktop');
        const statusText = harnessPluginStatusText(dsh && dsh.bridge);
        if (statusText) planBox.append(harnessNode('p', 'harness-plugin-status', statusText));
      }
      container.append(planBox);
    }
    if (steps.length) {
      const wrap = harnessNode('div', 'harness-manual');
      const stepsLabel = preview.harness === 'dsh_desktop'
        ? (preview.kind === 'uninstalled' ? '卸载步骤与提示' : '安装步骤与提示')
        : '手动步骤';
      wrap.append(harnessNode('div', 'harness-field-label', stepsLabel));
      const list = harnessNode('ol', 'harness-steps');
      steps.forEach((step) => {
        const li = harnessNode('li', 'harness-step');
        li.append(harnessNode('span', 'harness-step-text', step), harnessCopyButton('复制步骤'));
        list.append(li);
      });
      wrap.append(list);
      container.append(wrap);
    }
  }

  function harnessPreviewElement() {
    const preview = harnessUi.preview;
    if (!preview) return null;
    const canWrite = harnessCanWrite();
    const harnesses = harnessUi.status && Array.isArray(harnessUi.status.harnesses) ? harnessUi.status.harnesses : [];
    const found = harnesses.find((entry) => entry && entry.harness === preview.harness);
    const label = harnessLabel(found, preview.harness);
    const seatText = harnessPreviewSeatText(preview);
    const section = harnessNode('section', 'harness-preview');
    section.setAttribute('aria-label', '改动预览');
    const head = harnessNode('div', 'harness-preview-head');
    const titleText = preview.kind === 'uninstalled'
      ? `卸载结果：${label}${seatText ? ` · ${seatText}` : ''}`
      : preview.kind === 'applied'
        ? `装配结果：${label}${seatText ? ` · ${seatText}` : ''}`
        : `预览：${label}${seatText ? ` · ${seatText}` : ''}`;
    head.append(harnessNode('h3', 'harness-preview-title', titleText));
    section.append(head);

    if (preview.kind === 'uninstalled') {
      const steps = Array.isArray(preview.manualSteps) ? preview.manualSteps : [];
      if (steps.length) {
        appendHarnessPlanBody(section, { changes: [], manualSteps: steps }, preview);
      }
    } else {
      const plans = Array.isArray(preview.plans) && preview.plans.length
        ? preview.plans
        : [{ seat: preview.seat, changes: preview.changes, manualSteps: preview.manualSteps }];
      plans.forEach((plan) => {
        const planWrap = harnessNode('div', 'harness-preview-plan');
        if (plans.length > 1) {
          const planHead = harnessNode('div', 'harness-preview-plan-title');
          const seat = plan.seat && HARNESS_SEAT_NAMES[plan.seat] ? HARNESS_SEAT_NAMES[plan.seat] : '席位';
          planHead.append(harnessNode('span', 'badge badge--accent', seat));
          planHead.append(harnessNode('span', 'harness-preview-plan-scope', seat === '审阅席' ? 'MCP 配置 + 审阅席 Skill' : '交付席 Skill + 桥接 / 扩展'));
          planWrap.append(planHead);
        }
        appendHarnessPlanBody(planWrap, plan, preview);
        section.append(planWrap);
      });
    }

    if (preview.kind === 'preview') {
      const foot = harnessNode('div', 'harness-preview-foot');
      const confirm = harnessNode('button', 'btn harness-btn-emphasis harness-confirm', '确认写入配置');
      confirm.type = 'button';
      confirm.setAttribute('data-harness-confirm', '');
      if (!canWrite) {
        confirm.disabled = true;
        confirm.title = '请在桌面端主窗口内嵌模式下执行';
      }
      foot.append(confirm);
      section.append(foot);
    } else if (preview.kind === 'applied') {
      const foot = harnessNode('div', 'harness-preview-foot');
      const done = harnessNode('button', 'btn harness-confirm', '已完成');
      done.type = 'button';
      done.disabled = true;
      foot.append(done);
      section.append(foot);
    }
    return section;
  }

  function renderHarnessLoading() {
    const dialog = $('#harness-dialog');
    if (!dialog) return;
    dialog.innerHTML = `<div class="harness-shell">
      <div class="harness-head">
        <div class="harness-head-copy">
          <h2 id="harness-title">执行端装配</h2>
          <p class="harness-sub">正在探测本机执行端与配置文件…</p>
        </div>
        <button type="button" class="icon-btn harness-close" data-harness-close aria-label="关闭" title="关闭（Esc）">${ICONS.close}</button>
      </div>
      <div class="harness-body">
        <div class="harness-loading" role="status">正在探测执行端配置…</div>
      </div>
    </div>`;
    bindHarnessEvents();
  }

  function renderHarnessError(error) {
    const dialog = $('#harness-dialog');
    if (!dialog || !dialog.open) return;
    dialog.innerHTML = `<div class="harness-shell">
      <div class="harness-head">
        <div class="harness-head-copy">
          <h2 id="harness-title">执行端装配</h2>
          <p class="harness-sub">探测执行端状态失败</p>
        </div>
        <button type="button" class="icon-btn harness-close" data-harness-close aria-label="关闭" title="关闭（Esc）">${ICONS.close}</button>
      </div>
      <div class="harness-body">
        <div class="danger-callout harness-load-error" role="alert"></div>
        <div class="harness-actions">
          <button type="button" class="btn btn--sm" data-harness-retry>重新探测</button>
        </div>
      </div>
    </div>`;
    const box = dialog.querySelector('.harness-load-error');
    if (box) box.textContent = errorMessage(error);
    bindHarnessEvents();
  }

  function harnessSaveStateText() {
    if (!harnessCanWrite()) return '只读模式：底座配置不会保存';
    return harnessRunnerDirty() ? '有未保存改动' : '已同步';
  }

  function harnessSaveButtonClass() {
    return harnessCanWrite() && harnessRunnerDirty() ? 'btn btn--primary harness-save-btn' : 'btn harness-save-btn';
  }

  function renderHarnessDialog() {
    const dialog = $('#harness-dialog');
    if (!dialog || !dialog.open) return;
    const status = harnessUi.status;
    if (!status) return;
    const canWrite = harnessCanWrite();
    const seats = status.seats && typeof status.seats === 'object' ? status.seats : {};
    const harnesses = Array.isArray(status.harnesses) ? status.harnesses.filter(Boolean) : [];
    const byId = new Map(harnesses.map((item) => [item.harness, item]));
    const ordered = HARNESS_ORDER.map((id) => byId.get(id)).filter(Boolean);
    harnesses.forEach((item) => {
      if (!HARNESS_ORDER.includes(item.harness)) ordered.push(item);
    });

    const readOnlyCallout = canWrite ? '' : `<div class="warn-callout harness-readonly harness-readonly--compact">
      <strong>只读模式</strong>
      <span>当前在浏览器中打开，写入/保存/托管启停已禁用；请在桌面端主窗口操作。</span>
    </div>`;
    const cliMissing = status.cli_exists === false
      ? '<div class="warn-callout harness-head-alert harness-cli-missing">未找到 agent-hub.exe，写入的 MCP 配置可能无法启动</div>'
      : '';
    const saveDisabled = canWrite ? '' : ' disabled title="请在桌面端主窗口内嵌模式下执行"';
    const saveStateText = harnessSaveStateText();
    const saveButtonClass = harnessSaveButtonClass();
    const rowsHtml = ordered.map((item, index) => harnessRowHtml(item, index, seats, canWrite)).join('');

    dialog.innerHTML = `<div class="harness-shell">
      <div class="harness-head">
        <div class="harness-head-copy">
          <h2 id="harness-title">执行端装配</h2>
          <p class="harness-sub">服务地址 <code data-harness-hub-url></code> · CLI <code data-harness-cli-path></code></p>
          ${cliMissing}
        </div>
        <button type="button" class="icon-btn harness-close" data-harness-close aria-label="关闭" title="关闭（Esc）">${ICONS.close}</button>
      </div>
      <div class="harness-body">
        <div class="danger-callout harness-config-invalid" hidden></div>
        ${readOnlyCallout}
        ${harnessProfilesSectionHtml(canWrite)}
        <section class="harness-panel harness-panel--base" aria-label="执行端底座装配">
          <div class="harness-panel-head">
            <div>
              <h3 class="harness-panel-title">执行端底座装配（每个客户端只装一次）</h3>
              <p class="harness-panel-sub">按编队引用生效，保存后应用</p>
            </div>
            <div class="harness-base-save">
              <span class="harness-save-state" data-harness-save-state>${esc(saveStateText)}</span>
              <button type="button" class="${saveButtonClass}" data-harness-save${saveDisabled}>保存底座配置</button>
            </div>
          </div>
          <div class="harness-list">${rowsHtml}</div>
          <datalist id="harness-effort-list">${HARNESS_EFFORT_OPTIONS.map((option) => `<option value="${esc(option)}"></option>`).join('')}</datalist>
        </section>
      </div>
    </div>`;

    const body = dialog.querySelector('.harness-body');
    const previewNode = harnessPreviewElement();
    if (body && previewNode) body.append(previewNode);

    const hubNode = dialog.querySelector('[data-harness-hub-url]');
    if (hubNode) hubNode.textContent = status.hub_url ? String(status.hub_url) : '—';
    const cliNode = dialog.querySelector('[data-harness-cli-path]');
    if (cliNode) cliNode.textContent = status.cli_path ? String(status.cli_path) : '—';

    const invalidBox = dialog.querySelector('.harness-config-invalid');
    if (invalidBox) {
      const invalidItems = harnesses.filter((item) => item.config_invalid !== null && item.config_invalid !== undefined && String(item.config_invalid).trim() !== '');
      if (invalidItems.length) {
        invalidBox.hidden = false;
        invalidItems.forEach((item) => {
          const line = harnessNode('div', 'harness-config-invalid-line');
          line.append(
            harnessNode('span', 'harness-config-invalid-lead', '某执行端的现有配置文件无法解析，已停止对它写入：'),
            harnessNode('code', 'harness-path', item.config_path ? item.config_path : '（未知路径）'),
            harnessNode('span', 'harness-config-invalid-reason', item.config_invalid),
          );
          invalidBox.append(line);
        });
      }
    }

    bindHarnessEvents();
    updateHarnessBridgeBadge();
    if (status.seats) updateDeliverySeatsFromStatus(status);
  }

  function harnessCopySource(button) {
    const line = button.closest('.copy-line');
    if (line) {
      const code = line.querySelector('code');
      if (code) return code.textContent;
    }
    const content = button.closest('.harness-change-content');
    if (content) {
      const pre = content.querySelector('pre');
      if (pre) return pre.textContent;
    }
    const step = button.closest('.harness-step');
    if (step) {
      const text = step.querySelector('.harness-step-text');
      if (text) return text.textContent;
    }
    return '';
  }

  async function copyHarnessValue(button) {
    const value = harnessCopySource(button);
    if (!value) {
      toast('该字段为空，无法复制。', 'error');
      return;
    }
    const ok = await copyText(value);
    if (ok) toast('已复制。', 'success');
    else toast('复制失败，请手动选择文本复制。', 'error');
  }

  function updateHarnessSaveState() {
    const dialog = $('#harness-dialog');
    if (!dialog || !harnessUi.status) return;
    const node = dialog.querySelector('[data-harness-save-state]');
    if (node) node.textContent = harnessSaveStateText();
    const button = dialog.querySelector('[data-harness-save]');
    if (button) button.className = harnessSaveButtonClass();
  }

  async function refreshHarnessRunners() {
    if (!harnessUi.status) return;
    try {
      const data = await harnessApi('/api/runners/status');
      if (!data || !Array.isArray(data.runners)) return;
      const changed = JSON.stringify(data) !== JSON.stringify(harnessUi.runners);
      harnessUi.runners = data;
      harnessUi.runnersError = null;
      if (changed && harnessUi.status) renderHarnessDialog();
    } catch (error) {
      harnessUi.runnersError = errorMessage(error);
      if (harnessUi.status) renderHarnessDialog();
    }
  }

  async function loadRunnerLogs(id, force = false) {
    if (!HARNESS_RUNNER_IDS.includes(id)) return;
    const existing = harnessUi.runnerLogs[id];
    if (existing && existing.loading) return;
    if (!force && existing && existing.payload) return;
    harnessUi.runnerLogs[id] = { ...(existing || {}), loading: true, error: null };
    if (harnessUi.status) renderHarnessDialog();
    try {
      const payload = await harnessApi(`/api/runners/${encodeURIComponent(id)}/logs`);
      harnessUi.runnerLogs[id] = { loading: false, error: null, payload };
    } catch (error) {
      harnessUi.runnerLogs[id] = { loading: false, error: errorMessage(error), payload: null };
    }
    if (harnessUi.status) renderHarnessDialog();
  }

  async function handleHarnessRunnerAction(id, action, button) {
    if (!HARNESS_RUNNER_IDS.includes(id) || !button) return;
    if (action === 'logs') {
      await loadRunnerLogs(id, true);
      return;
    }
    if (action === 'refresh') {
      await refreshHarnessRunners();
      return;
    }
    if (!harnessCanWrite()) return;
    const payload = harnessUi.runners;
    if (!payload || payload.enabled !== true) {
      toast('托管器在当前模式已禁用（--smoke 或未启用桌面托管）', 'warn');
      return;
    }
    if (button.disabled) return;
    harnessUi.runnerBusy[id] = true;
    renderHarnessDialog();
    try {
      if (action === 'toggle') {
        const result = await harnessApi(`/api/runners/${encodeURIComponent(id)}/toggle`, { method: 'POST' });
        const info = result && Array.isArray(result.runners)
          ? result.runners.find((entry) => entry && entry.id === id)
          : null;
        if (result && Array.isArray(result.runners)) harnessUi.runners = result;
        if (info && harnessUi.status && harnessUi.status.seats) {
          const configs = harnessUi.status.seats.runner_configs && typeof harnessUi.status.seats.runner_configs === 'object'
            ? harnessUi.status.seats.runner_configs
            : {};
          const prev = configs[id] && typeof configs[id] === 'object' ? configs[id] : {};
          harnessUi.status.seats.runner_configs = {
            ...configs,
            [id]: { ...prev, paused: Boolean(info.effective_config && info.effective_config.paused) },
          };
        }
        const pausedNow = Boolean(info && info.effective_config && info.effective_config.paused);
        toast(pausedNow ? '已暂停托管，Worker 已停止' : '已恢复托管', 'success');
      } else if (action === 'restart') {
        const result = await harnessApi(`/api/runners/${encodeURIComponent(id)}/restart`, { method: 'POST' });
        if (result && Array.isArray(result.runners)) harnessUi.runners = result;
        toast('已请求重启托管', 'success');
      }
      delete harnessUi.runnerLogs[id];
    } catch (error) {
      toast(`托管操作失败：${errorMessage(error)}`, 'error');
    } finally {
      delete harnessUi.runnerBusy[id];
      if (harnessUi.status) renderHarnessDialog();
    }
  }

  function resetHarnessDialogState() {
    harnessUi.preview = null;
    harnessUi.dshDraft = undefined;
    harnessUi.codexDraft = undefined;
    harnessUi.claudeDraft = undefined;
    harnessUi.profileEditor = null;
    harnessUi.expanded = {};
    harnessUi.status = null;
    harnessUi.runners = null;
    harnessUi.runnersError = null;
    harnessUi.seatsStored = null;
    harnessUi.runnerDrafts = {};
    harnessUi.runnerLogs = {};
    harnessUi.runnerLogsOpen = {};
    harnessUi.runnerBusy = {};
  }

  function bindHarnessEvents() {
    const dialog = $('#harness-dialog');
    if (!dialog) return;
    dialog.querySelectorAll('[data-harness-close]').forEach((button) => {
      button.addEventListener('click', () => dialog.close());
    });
    const retry = dialog.querySelector('[data-harness-retry]');
    if (retry) retry.addEventListener('click', () => openHarnessDialog());
    const saveButton = dialog.querySelector('[data-harness-save]');
    if (saveButton) saveButton.addEventListener('click', () => saveHarnessSeats(saveButton));
    dialog.querySelectorAll('[data-profile-action]').forEach((button) => {
      button.addEventListener('click', () => handleProfileAction(button));
    });
    const profileEditor = dialog.querySelector('[data-profile-editor]');
    if (profileEditor) {
      const nameInput = profileEditor.querySelector('[data-profile-field="name"]');
      if (nameInput) {
        nameInput.addEventListener('input', () => {
          if (harnessUi.profileEditor) harnessUi.profileEditor.name = nameInput.value;
        });
      }
      const architectSelect = profileEditor.querySelector('[data-profile-field="architect"]');
      if (architectSelect) {
        architectSelect.addEventListener('change', () => {
          if (!harnessUi.profileEditor) return;
          harnessUi.profileEditor.architect_harness = HARNESS_ORDER.includes(architectSelect.value) ? architectSelect.value : 'antigravity';
          renderHarnessDialog();
        });
      }
      profileEditor.querySelectorAll('[data-profile-delivery]').forEach((checkbox) => {
        checkbox.addEventListener('change', () => {
          if (!harnessUi.profileEditor) return;
          const id = checkbox.getAttribute('data-profile-delivery') || '';
          if (!HARNESS_ORDER.includes(id)) return;
          const current = harnessUi.profileEditor.delivery_harnesses.filter((candidate) => candidate !== id);
          const next = checkbox.checked ? [...current, id] : current;
          if (!next.length) {
            checkbox.checked = true;
            toast('交付席执行池至少保留 1 个执行端。', 'warn');
            return;
          }
          harnessUi.profileEditor.delivery_harnesses = HARNESS_ORDER.filter((candidate) => next.includes(candidate));
          renderHarnessDialog();
        });
      });
      profileEditor.addEventListener('submit', (event) => {
        event.preventDefault();
        saveHarnessProfileEditor(profileEditor.querySelector('[data-profile-editor-save]'));
      });
      const cancelEditor = profileEditor.querySelector('[data-profile-editor-cancel]');
      if (cancelEditor) {
        cancelEditor.addEventListener('click', () => {
          harnessUi.profileEditor = null;
          renderHarnessDialog();
        });
      }
    }
    dialog.querySelectorAll('[data-harness-toggle]').forEach((toggle) => {
      toggle.addEventListener('click', () => {
        const id = toggle.getAttribute('data-harness-toggle') || '';
        if (!id) return;
        const next = !harnessUi.expanded[id];
        if (next) harnessUi.expanded[id] = true;
        else delete harnessUi.expanded[id];
        renderHarnessDialog();
        if (next && HARNESS_RUNNER_IDS.includes(id)) refreshHarnessRunners();
      });
    });
    const reprobe = dialog.querySelector('[data-harness-reprobe]');
    if (reprobe) reprobe.addEventListener('click', () => reprobeHarness(reprobe));
    const dshInput = dialog.querySelector('#harness-dsh-home');
    if (dshInput) {
      dshInput.addEventListener('input', () => {
        harnessUi.dshDraft = dshInput.value;
        updateHarnessSaveState();
      });
    }
    const codexInput = dialog.querySelector('#harness-codex-home');
    if (codexInput) {
      codexInput.addEventListener('input', () => {
        harnessUi.codexDraft = codexInput.value;
        updateHarnessSaveState();
      });
    }
    const claudeInput = dialog.querySelector('#harness-claude-config-dir');
    if (claudeInput) {
      claudeInput.addEventListener('input', () => {
        harnessUi.claudeDraft = claudeInput.value;
        updateHarnessSaveState();
      });
    }
    dialog.querySelectorAll('[data-harness-runner-field]').forEach((input) => {
      const runnerId = input.getAttribute('data-runner-id') || '';
      const field = input.getAttribute('data-harness-runner-field') || '';
      if (!HARNESS_RUNNER_IDS.includes(runnerId) || !['model', 'thinking_effort', 'permission_mode'].includes(field)) return;
      const capture = () => {
        const draft = { ...(harnessUi.runnerDrafts[runnerId] || {}) };
        draft[field] = input.value;
        harnessUi.runnerDrafts[runnerId] = draft;
        updateHarnessSaveState();
      };
      input.addEventListener('input', capture);
      input.addEventListener('change', capture);
    });
    dialog.querySelectorAll('[data-harness-runner-action]').forEach((button) => {
      button.addEventListener('click', () => {
        const runnerId = button.getAttribute('data-runner-id') || '';
        const action = button.getAttribute('data-harness-runner-action') || '';
        handleHarnessRunnerAction(runnerId, action, button);
      });
    });
    dialog.querySelectorAll('[data-harness-runner-logs]').forEach((details) => {
      details.addEventListener('toggle', () => {
        const runnerId = details.getAttribute('data-harness-runner-logs') || '';
        if (!runnerId) return;
        if (details.open) {
          harnessUi.runnerLogsOpen[runnerId] = true;
          const existing = harnessUi.runnerLogs[runnerId];
          if (!existing || (!existing.payload && !existing.loading) || existing.error) loadRunnerLogs(runnerId, true);
        } else {
          delete harnessUi.runnerLogsOpen[runnerId];
        }
      });
    });
    dialog.querySelectorAll('[data-harness-action]').forEach((button) => {
      button.addEventListener('click', () => {
        const card = button.closest('[data-harness-id]');
        const harnessId = card ? card.getAttribute('data-harness-id') || '' : '';
        const action = button.getAttribute('data-harness-action') || '';
        const seatRole = button.getAttribute('data-harness-seat-role') || '';
        handleHarnessCardAction(harnessId, action, button, seatRole);
      });
    });
    const confirm = dialog.querySelector('[data-harness-confirm]');
    if (confirm) confirm.addEventListener('click', () => confirmHarnessApply(confirm));
    dialog.querySelectorAll('.harness-copy-btn').forEach((button) => {
      button.addEventListener('click', () => {
        copyHarnessValue(button);
      });
    });
  }

  async function openHarnessDialog() {
    const dialog = $('#harness-dialog');
    if (!dialog) return;
    if (!dialog.open) dialog.showModal();
    resetHarnessDialogState();
    const seq = ++harnessUi.seq;
    renderHarnessLoading();
    try {
      const [status, runnersResult, seatsResult] = await Promise.all([
        harnessApi('/api/harness/status'),
        harnessApi('/api/runners/status').then((data) => ({ data })).catch((error) => ({ error })),
        harnessApi('/api/harness/seats').then((data) => ({ data })).catch((error) => ({ error })),
      ]);
      if (seq !== harnessUi.seq || !dialog.open) return;
      harnessUi.status = status;
      harnessUi.runners = runnersResult && runnersResult.data ? runnersResult.data : null;
      harnessUi.runnersError = runnersResult && runnersResult.error ? errorMessage(runnersResult.error) : null;
      harnessUi.seatsStored = seatsResult && seatsResult.data ? seatsResult.data : null;
      updateDeliverySeatsFromStatus(status);
      renderHarnessDialog();
    } catch (error) {
      if (seq !== harnessUi.seq || !dialog.open) return;
      renderHarnessError(error);
    }
  }

  async function loadHarnessPreview(harnessId, seats) {
    const list = (Array.isArray(seats) ? seats : [seats]).filter((seat) => HARNESS_SEAT_IDS.includes(seat));
    if (!list.length) return;
    const dialog = $('#harness-dialog');
    const seq = harnessUi.seq;
    const dshHome = harnessDshHomeValue();
    const plans = [];
    for (const seat of list) {
      const data = await harnessApi('/api/harness/preview', {
        method: 'POST',
        body: { harness: harnessId, seat, dsh_home: dshHome },
      });
      if (seq !== harnessUi.seq || !dialog || !dialog.open) return;
      plans.push({
        seat,
        changes: data && Array.isArray(data.changes) ? data.changes : [],
        manualSteps: data && Array.isArray(data.manual_steps) ? data.manual_steps : [],
      });
    }
    harnessUi.preview = {
      kind: 'preview',
      harness: harnessId,
      seats: list,
      seat: list[0],
      dshHome,
      plans,
      changes: plans.flatMap((plan) => plan.changes),
      manualSteps: plans.flatMap((plan) => plan.manualSteps),
    };
    renderHarnessDialog();
  }

  function focusHarnessConfirm() {
    const dialog = $('#harness-dialog');
    if (!dialog || !dialog.open) return;
    const confirm = dialog.querySelector('[data-harness-confirm]');
    if (!confirm) return;
    try {
      confirm.scrollIntoView({ block: 'nearest' });
    } catch (error) {
      /* ignore scroll errors */
    }
    try {
      confirm.focus({ preventScroll: true });
    } catch (error) {
      try {
        confirm.focus();
      } catch (innerError) {
        /* ignore focus errors */
      }
    }
  }

  async function handleHarnessCardAction(harnessId, action, button, seatRole = '') {
    if (!harnessId || !button || button.disabled) return;
    if (action === 'preview' || action === 'apply') {
      const seats = harnessReferencedSeats(harnessId);
      if (!seats.length) return;
      if (action === 'apply' && !harnessCanWrite()) return;
      await withButtonTask(button, async () => {
        await loadHarnessPreview(harnessId, seats);
        if (action === 'apply') focusHarnessConfirm();
      });
      return;
    }
    if (action === 'preview-seat' || action === 'apply-seat') {
      if (!HARNESS_SEAT_IDS.includes(seatRole)) return;
      if (action === 'apply-seat' && !harnessCanWrite()) return;
      await withButtonTask(button, async () => {
        await loadHarnessPreview(harnessId, [seatRole]);
        if (action === 'apply-seat') focusHarnessConfirm();
      });
      return;
    }
    if (action === 'uninstall') {
      if (!harnessCanWrite()) return;
      await uninstallHarness(harnessId, button);
      return;
    }
    if (action === 'uninstall-seat') {
      if (!harnessCanWrite() || !HARNESS_SEAT_IDS.includes(seatRole)) return;
      await uninstallHarness(harnessId, button, seatRole);
    }
  }

  async function confirmHarnessApply(button) {
    if (!harnessCanWrite()) return;
    const preview = harnessUi.preview;
    if (!preview || preview.kind !== 'preview') return;
    const seats = Array.isArray(preview.seats) && preview.seats.length ? preview.seats : [preview.seat];
    const seq = harnessUi.seq;
    await withButtonTask(button, async () => {
      let totalBackups = 0;
      const appliedPlans = [];
      const allSteps = [];
      for (const seat of seats) {
        const result = await harnessApi('/api/harness/apply', {
          method: 'POST',
          body: { harness: preview.harness, seat, dsh_home: preview.dshHome },
        });
        if (seq !== harnessUi.seq) return;
        const backups = result && Array.isArray(result.backups) ? result.backups : [];
        totalBackups += backups.length;
        if (result && result.status) {
          harnessUi.status = result.status;
          updateDeliverySeatsFromStatus(result.status);
        }
        const steps = result && Array.isArray(result.manual_steps) ? result.manual_steps : [];
        allSteps.push(...steps);
        const priorPlan = Array.isArray(preview.plans) ? preview.plans.find((plan) => plan && plan.seat === seat) : null;
        appliedPlans.push({
          seat,
          changes: priorPlan && Array.isArray(priorPlan.changes) ? priorPlan.changes : [],
          manualSteps: steps,
        });
      }
      const pluginPlan = harnessPluginPlan(allSteps);
      if (preview.harness === 'dsh_desktop' && (pluginPlan.devProtected || pluginPlan.degraded)) {
        toast('装配完成，请查看下方插件安装提示', 'warn');
      } else {
        toast(`装配完成，已备份 ${totalBackups} 个文件`, 'success');
      }
      if (allSteps.length) {
        harnessUi.preview = {
          ...preview,
          kind: 'applied',
          plans: appliedPlans,
          manualSteps: allSteps,
        };
      } else {
        harnessUi.preview = null;
      }
      renderHarnessDialog();
      refreshHarnessRunners();
    });
  }

  async function uninstallHarness(harnessId, button, explicitSeat = undefined) {
    const harnesses = harnessUi.status && Array.isArray(harnessUi.status.harnesses) ? harnessUi.status.harnesses : [];
    const item = harnesses.find((entry) => entry && entry.harness === harnessId);
    const label = harnessLabel(item, harnessId);
    let seat = explicitSeat;
    if (seat === undefined) {
      const referenced = harnessReferencedSeats(harnessId);
      seat = referenced.length >= 2 ? null : (referenced[0] || null);
    } else if (seat !== null && !HARNESS_SEAT_IDS.includes(seat)) {
      seat = null;
    }
    const seatScope = seat === 'architect'
      ? '仅卸载审阅席（审阅席 MCP 配置与 Skill）'
      : seat === 'tech_lead'
        ? '仅卸载交付席（交付席 Skill 与桥接 / 扩展）'
        : '卸载全部席位（审阅席 MCP + 双席 Skill + 桥接 / 扩展）';
    const scopeText = harnessId === 'dsh_desktop'
      ? '将先自动备份，再卸载 DSH 桥接插件并移除对应 Skill（开发态链接会保留）'
      : harnessId === 'pi_agent'
        ? '将先自动备份，再移除对应 Skill 与 pi-hub-bridge 扩展目录'
        : harnessId === 'codex_cli'
          ? '将先自动备份，再移除 Codex MCP 配置、Skill 与 codex-hub-bridge 目录'
          : harnessId === 'claude_code'
            ? '将先自动备份，再移除 Claude MCP 配置、Skill 与 claude-hub-bridge 目录'
            : '将先自动备份，再移除 MCP 配置与对应 Skill';
    if (!harnessCanWrite()) return;
    const dshHome = harnessDshHomeValue();
    const seq = harnessUi.seq;
    openModal({
      title: `卸载 ${label}`,
      subtitle: seatScope,
      submitLabel: '确认卸载',
      submitVariant: 'danger',
      body: `<p class="confirm-summary">确认卸载 ${esc(label)} 的 Agent Hub 配置？</p><p class="confirm-detail">${esc(seatScope)}；${esc(scopeText)}。</p>`,
      onSubmit: async () => {
        const result = await harnessApi('/api/harness/uninstall', {
          method: 'POST',
          body: { harness: harnessId, seat, dsh_home: dshHome },
        });
        if (seq !== harnessUi.seq) return;
        const backups = result && Array.isArray(result.backups) ? result.backups : [];
        toast(`已卸载，已备份 ${backups.length} 个文件`, 'success');
        if (result && result.status) {
          harnessUi.status = result.status;
          updateDeliverySeatsFromStatus(result.status);
        }
        const steps = result && Array.isArray(result.manual_steps) ? result.manual_steps : [];
        if (steps.length) {
          harnessUi.preview = {
            kind: 'uninstalled',
            harness: harnessId,
            seat,
            seats: seat ? [seat] : ['architect', 'tech_lead'],
            dshHome,
            changes: [],
            manualSteps: steps,
          };
        } else {
          harnessUi.preview = null;
        }
        renderHarnessDialog();
        refreshHarnessRunners();
      },
    });
  }

  async function saveHarnessSeats(trigger) {
    const dialog = $('#harness-dialog');
    if (!dialog || !dialog.open || !harnessUi.status || !harnessCanWrite()) return;
    const seats = harnessUi.status.seats && typeof harnessUi.status.seats === 'object' ? harnessUi.status.seats : {};
    const profiles = harnessSavedProfiles();
    const architect = profiles[0]
      ? profiles[0].architect_harness
      : (HARNESS_ORDER.includes(seats.architect) ? seats.architect : 'antigravity');
    const techLeads = HARNESS_ORDER.filter((id) => profiles.some((profile) => profile.delivery_harnesses.includes(id)));
    const dshHome = harnessDshHomeValue();
    // 底座保存必须原样回传 profiles：后端在收到 profiles 时整体归一化写入，
    // 省略时虽会保留已存编队，但显式回传可避免旧客户端/多标签页覆盖编队层。
    const body = {
      architect,
      tech_leads: techLeads.length ? techLeads : ['dsh_desktop'],
      profiles,
      dsh_home: dshHome,
    };
    if (typeof seats.pi_agent_dir === 'string') body.pi_agent_dir = seats.pi_agent_dir;
    body.codex_home = harnessCodexHomeValue() || null;
    body.claude_config_dir = harnessClaudeConfigDirValue() || null;
    body.runner_configs = harnessRunnerConfigsPayload();
    const seq = harnessUi.seq;
    await withButtonTask(trigger || null, async () => {
      const result = await harnessApi('/api/harness/seats', {
        method: 'PUT',
        body,
      });
      if (seq !== harnessUi.seq || !harnessUi.status) return;
      if (result && result.seats) {
        harnessUi.status.seats = { ...seats, ...result.seats };
        harnessUi.seatsStored = {
          ...(harnessUi.seatsStored || {}),
          seats: { ...(seats), ...result.seats },
        };
      }
      harnessUi.dshDraft = undefined;
      harnessUi.codexDraft = undefined;
      harnessUi.claudeDraft = undefined;
      harnessUi.runnerDrafts = {};
      harnessUi.runnerLogs = {};
      harnessUi.runnerLogsOpen = {};
      updateDeliverySeatsFromStatus(harnessUi.status);
      try {
        const runners = await harnessApi('/api/runners/status');
        if (runners && Array.isArray(runners.runners)) {
          harnessUi.runners = runners;
          harnessUi.runnersError = null;
        }
      } catch (error) {
        harnessUi.runnersError = errorMessage(error);
      }
      toast('底座配置已保存，工作流编队与托管参数已保留并平滑重启生效', 'success');
      renderHarnessDialog();
    });
  }

  async function harnessSaveProfiles(nextProfiles, trigger, successMessage) {
    if (!harnessCanWrite()) return;
    const seq = harnessUi.seq;
    const saveTask = async () => {
      const result = await harnessApi('/api/harness/profiles', {
        method: 'PUT',
        body: { profiles: nextProfiles },
      });
      if (seq !== harnessUi.seq || !harnessUi.status) return;
      if (result && result.seats) {
        harnessUi.status.seats = { ...(harnessUi.status.seats || {}), ...result.seats };
        harnessUi.seatsStored = {
          ...(harnessUi.seatsStored || {}),
          seats: { ...(harnessUi.status.seats || {}) },
        };
        updateDeliverySeatsFromStatus(harnessUi.status);
      }
      harnessUi.profileEditor = null;
      try {
        const status = await harnessApi('/api/harness/status');
        if (seq === harnessUi.seq && status) {
          harnessUi.status = status;
          updateDeliverySeatsFromStatus(status);
        }
      } catch (error) {
        /* PUT 响应已带回最新 seats，状态探测失败时保留该结果并继续刷新托管状态 */
      }
      try {
        const runners = await harnessApi('/api/runners/status');
        if (seq === harnessUi.seq && runners && Array.isArray(runners.runners)) {
          harnessUi.runners = runners;
          harnessUi.runnersError = null;
        }
      } catch (error) {
        harnessUi.runnersError = errorMessage(error);
      }
      toast(successMessage || '工作流编队已保存，托管状态已刷新', 'success');
      renderHarnessDialog();
    };
    if (trigger) {
      await withButtonTask(trigger, saveTask);
      return;
    }
    await saveTask();
  }

  async function handleProfileAction(button) {
    if (!button || button.disabled) return;
    const action = button.getAttribute('data-profile-action') || '';
    const id = button.getAttribute('data-profile-id') || '';
    const profiles = harnessSavedProfiles();
    if (action === 'copy-prompt') {
      const profile = profiles.find((candidate) => candidate.id === id);
      if (!profile) return;
      const ok = await copyText(profileOpeningPrompt(profile));
      toast(ok ? `已复制「${profile.name}」编队开场口令。` : '复制失败，请手动选择文本复制。', ok ? 'success' : 'error');
      return;
    }
    if (action === 'new') {
      if (!harnessCanWrite()) return;
      harnessUi.profileEditor = {
        mode: 'new',
        id: '',
        name: '',
        architect_harness: 'antigravity',
        delivery_harnesses: ['dsh_desktop'],
      };
      renderHarnessDialog();
      const input = $('#harness-dialog') ? $('#harness-dialog').querySelector('[data-profile-field="name"]') : null;
      if (input) input.focus({ preventScroll: true });
      return;
    }
    if (action === 'edit') {
      if (!harnessCanWrite()) return;
      const profile = profiles.find((candidate) => candidate.id === id);
      if (!profile) return;
      harnessUi.profileEditor = {
        mode: 'edit',
        id: profile.id,
        name: profile.name,
        architect_harness: profile.architect_harness,
        delivery_harnesses: profile.delivery_harnesses.slice(),
      };
      renderHarnessDialog();
      const input = $('#harness-dialog') ? $('#harness-dialog').querySelector('[data-profile-field="name"]') : null;
      if (input) input.focus({ preventScroll: true });
      return;
    }
    if (action === 'default') {
      if (!harnessCanWrite()) return;
      const index = profiles.findIndex((profile) => profile.id === id);
      if (index <= 0) return;
      const target = profiles[index];
      const next = [target, ...profiles.filter((_, position) => position !== index)];
      await harnessSaveProfiles(next, button, `已将「${target.name}」设为默认编队，托管状态已刷新`);
      return;
    }
    if (action === 'delete') {
      if (!harnessCanWrite()) return;
      if (profiles.length <= 1) {
        toast('至少保留一套工作流编队。', 'warn');
        return;
      }
      const index = profiles.findIndex((profile) => profile.id === id);
      if (index < 0) return;
      const target = profiles[index];
      openModal({
        title: '删除工作流编队',
        subtitle: target.name,
        submitLabel: '确认删除',
        submitVariant: 'danger',
        body: `<p class="confirm-summary">确认删除工作流编队「${esc(target.name)}」？</p><p class="confirm-detail">已绑定该编队的需求单仍保留建单 / 切换时的路由快照；删除后托管器会按剩余编队的引用重算交付席。</p>`,
        onSubmit: async () => {
          const next = profiles.filter((_, position) => position !== index);
          await harnessSaveProfiles(next, null, `已删除编队「${target.name}」，托管状态已刷新`);
        },
      });
    }
  }

  async function saveHarnessProfileEditor(trigger) {
    const editor = harnessUi.profileEditor;
    if (!editor || !harnessCanWrite()) return;
    const name = String(editor.name || '').trim();
    if (!name) {
      toast('请填写编队名称。', 'warn');
      const input = $('#harness-dialog') ? $('#harness-dialog').querySelector('[data-profile-field="name"]') : null;
      if (input) input.focus({ preventScroll: true });
      return;
    }
    if (name.length > 128) {
      toast('编队名称不能超过 128 个字符。', 'warn');
      return;
    }
    const delivery = HARNESS_ORDER.filter((id) => editor.delivery_harnesses.includes(id));
    if (!delivery.length) {
      toast('交付席执行池至少保留 1 个执行端。', 'warn');
      return;
    }
    const profiles = harnessSavedProfiles();
    const architect = HARNESS_ORDER.includes(editor.architect_harness) ? editor.architect_harness : 'antigravity';
    const nextProfile = {
      id: editor.mode === 'edit' ? editor.id : '',
      name,
      architect_harness: architect,
      delivery_harnesses: delivery,
    };
    const isEdit = editor.mode === 'edit';
    const next = isEdit
      ? profiles.map((profile) => (profile.id === editor.id ? nextProfile : profile))
      : [...profiles, nextProfile];
    const message = isEdit
      ? `已保存编队「${name}」，托管状态已刷新`
      : `已新增编队「${name}」，托管状态已刷新`;
    await harnessSaveProfiles(next, trigger, message);
  }

  async function reprobeHarness(button) {
    const dialog = $('#harness-dialog');
    const seq = harnessUi.seq;
    const input = dialog ? dialog.querySelector('#harness-dsh-home') : null;
    const raw = input ? input.value.trim() : '';
    const query = raw ? `?dsh_home=${encodeURIComponent(raw)}` : '';
    await withButtonTask(button, async () => {
      const status = await harnessApi(`/api/harness/status${query}`);
      if (seq !== harnessUi.seq || !dialog || !dialog.open) return;
      harnessUi.dshDraft = raw;
      harnessUi.status = status;
      renderHarnessDialog();
    });
  }

  function wireHarnessDialog() {
    const button = $('#harness-btn');
    if (button) button.addEventListener('click', openHarnessDialog);
    const dialog = $('#harness-dialog');
    if (!dialog) return;
    dialogsOutsideClick(dialog);
    dialog.addEventListener('close', () => {
      harnessUi.seq += 1;
      resetHarnessDialogState();
      dialog.innerHTML = '';
    });
  }

  /* ------------------------------------------------------------------ */
  /* 事件委托                                                            */
  /* ------------------------------------------------------------------ */

  function handleActionClick(event) {
    const target = event.target instanceof Element ? event.target : null;
    if (!target) return;
    if (state.usagePanelOpen && !target.closest('.usage-panel') && !target.closest('[data-action="toggle-usage-panel"]')) {
      state.usagePanelOpen = false;
      renderInitiativeToolbar();
    }
    if (state.initiativeMoreOpen && !target.closest('.initiative-more-wrap')) {
      state.initiativeMoreOpen = false;
      renderInitiativeToolbar();
    }
    const trigger = target.closest('[data-action]');
    if (!trigger) return;
    if (trigger.disabled) return;
    const action = trigger.dataset.action;
    switch (action) {
      case 'global-pause':
        performGlobalControl(true);
        break;
      case 'global-resume':
        performGlobalControl(false);
        break;
      case 'stale-retry':
        withButtonTask(trigger, async () => {
          await refreshAll({ manual: true });
          if (!sse.source) {
            if (sse.timer) {
              clearTimeout(sse.timer);
              sse.timer = null;
            }
            sse.attempt = 0;
            connectSse();
          }
        });
        break;
      case 'open-resolved-decisions':
        openResolvedDecisionsModal();
        break;
      case 'clear-initiative-search': {
        state.initiativeSearch = '';
        const search = $('#initiative-search');
        if (search) {
          search.value = '';
          search.focus({ preventScroll: true });
        }
        renderInitiativeList();
        break;
      }
      case 'set-initiative-scope':
        setInitiativeScope(trigger.dataset.scope);
        break;
      case 'toggle-initiative-sidebar':
        toggleInitiativeSidebar();
        break;
      case 'set-workspace-view':
        setWorkspaceView(trigger.dataset.view);
        break;
      case 'toggle-list-group':
        toggleListGroup(Number(trigger.dataset.initiativeId));
        break;
      case 'toggle-done-column':
        toggleCompletedPreview();
        break;
      case 'toggle-column':
        toggleColumn(trigger.dataset.column);
        break;
      case 'toggle-empty-columns':
        toggleEmptyColumns();
        break;
      case 'toggle-usage-panel':
        state.initiativeMoreOpen = false;
        state.usagePanelOpen = !state.usagePanelOpen;
        renderInitiativeToolbar();
        break;
      case 'close-usage-panel':
        state.usagePanelOpen = false;
        renderInitiativeToolbar();
        break;
      case 'toggle-initiative-more':
        state.usagePanelOpen = false;
        state.initiativeMoreOpen = !state.initiativeMoreOpen;
        renderInitiativeToolbar();
        break;
      case 'toggle-inbox-from-pill':
        setInboxExpanded(!state.inboxExpanded);
        break;
      case 'filter-initiative': {
        const raw = trigger.dataset.initiativeId;
        setFilter(raw === 'all' ? null : Number(raw));
        break;
      }
      case 'open-package': {
        const id = Number(trigger.dataset.packageId);
        if (Number.isFinite(id)) openPackage(id);
        break;
      }
      case 'open-initiative-detail': {
        const id = Number(trigger.dataset.initiativeId);
        if (Number.isFinite(id)) openInitiativeDetail(id);
        break;
      }
      case 'copy-text': {
        const text = trigger.dataset.copy || '';
        if (text) {
          copyText(text).then((ok) => toast(ok ? '已复制到剪贴板。' : '复制失败，请手动复制。', ok ? 'success' : 'error'));
        }
        break;
      }
      case 'toggle-blueprint-raw':
        state.blueprintRawMode = !state.blueprintRawMode;
        renderDrawer();
        break;
      case 'copy-blueprint': {
        const id = Number(trigger.dataset.initiativeId);
        const init = findInitiative(id);
        const md = init && init.blueprint_markdown ? init.blueprint_markdown : '';
        if (md) {
          copyText(md).then((ok) => toast(ok ? '已复制蓝图 Markdown 原文。' : '复制失败，请手动复制。', ok ? 'success' : 'error'));
        }
        break;
      }
      case 'pause-package': {
        const id = Number(trigger.dataset.packageId);
        if (Number.isFinite(id)) performPackageControl(id, true, trigger);
        break;
      }
      case 'resume-package': {
        const id = Number(trigger.dataset.packageId);
        if (Number.isFinite(id)) performPackageControl(id, false, trigger);
        break;
      }
      case 'resolve-decision': {
        const decision = findDecision(Number(trigger.dataset.decisionId));
        const resolution = trigger.dataset.resolution;
        if (decision && resolution) openResolveModal(decision, resolution);
        break;
      }
      case 'toggle-architect-inbox':
        toggleArchitectInbox();
        break;
      case 'takeover-decision':
        toggleOwnerTakeover(trigger.dataset.decisionId);
        break;
      case 'sync-architect-usage': {
        const id = Number(trigger.dataset.initiativeId);
        if (Number.isFinite(id)) syncArchitectUsage(id, trigger);
        break;
      }
      case 'add-package': {
        const id = Number(trigger.dataset.initiativeId);
        if (Number.isFinite(id)) openAddPackageModal(id);
        break;
      }
      case 'complete-initiative': {
        const id = Number(trigger.dataset.initiativeId);
        if (Number.isFinite(id)) confirmCompleteInitiative(id);
        break;
      }
      case 'cancel-initiative': {
        state.initiativeMoreOpen = false;
        renderInitiativeToolbar();
        const id = Number(trigger.dataset.initiativeId);
        if (Number.isFinite(id)) confirmCancelInitiative(id);
        break;
      }
      case 'cleanup-initiative': {
        state.initiativeMoreOpen = false;
        renderInitiativeToolbar();
        const id = Number(trigger.dataset.initiativeId);
        if (Number.isFinite(id)) confirmCleanupInitiative(id);
        break;
      }
      case 'cleanup-dsh-sessions': {
        state.initiativeMoreOpen = false;
        renderInitiativeToolbar();
        const id = Number(trigger.dataset.initiativeId);
        if (Number.isFinite(id)) openCleanupDshSessionsModal(id);
        break;
      }
      case 'edit-max-concurrency': {
        const id = Number(trigger.dataset.initiativeId);
        if (Number.isFinite(id)) openEditConcurrencyModal(id);
        break;
      }
      case 'edit-initiative-profile': {
        const id = Number(trigger.dataset.initiativeId);
        if (Number.isFinite(id)) openInitiativeProfileModal(id);
        break;
      }
      case 'edit-blueprint': {
        const id = Number(trigger.dataset.initiativeId);
        if (Number.isFinite(id)) openEditBlueprintModal(id);
        break;
      }
      case 'lock-blueprint': {
        const id = Number(trigger.dataset.initiativeId);
        if (Number.isFinite(id)) confirmLockBlueprint(id);
        break;
      }
      case 'close-drawer':
        closeDrawer();
        break;
      case 'retry-detail':
        retryDetail();
        break;
      case 'copy-session':
        copySessionField(Number(trigger.dataset.sessionSeq), trigger.dataset.field);
        break;
      case 'drawer-tab':
        setDrawerTab(trigger.dataset.tab);
        break;
      case 'close-help':
        closeHelpDialog();
        break;
      case 'open-harness':
        openHarnessDialog();
        break;
      case 'new-initiative':
        openCreateInitiativeModal();
        break;
      case 'copy-onboarding-prompt':
        withButtonTask(trigger, async () => {
          const ok = await copyText(ONBOARDING_PROMPT);
          if (ok) toast('已复制开场 Prompt。', 'success');
          else toast('复制失败，请手动选择文本复制。', 'error');
        });
        break;
      case 'refresh-onboarding':
        onboarding.loaded = false;
        onboarding.error = null;
        loadOnboardingStatus();
        break;
      default:
        break;
    }
  }

  /* ------------------------------------------------------------------ */
  /* 深链、快捷键、速查与 KPI 折叠                                        */
  /* ------------------------------------------------------------------ */

  function parseDeepLink(search) {
    let params;
    try {
      params = new URLSearchParams(search || '');
    } catch (error) {
      return null;
    }
    const link = {};
    const wp = Number(params.get('wp'));
    if (Number.isFinite(wp) && wp > 0) {
      link.wp = Math.trunc(wp);
      const tab = String(params.get('tab') || '').toLowerCase();
      if (DRAWER_TAB_KEYS.has(tab)) link.tab = tab;
    }
    const decision = Number(params.get('decision'));
    if (Number.isFinite(decision) && decision > 0) link.decision = Math.trunc(decision);
    const initiative = Number(params.get('initiative'));
    if (Number.isInteger(initiative) && initiative > 0) link.initiative = initiative;
    if (params.get('view') === 'harness') link.view = 'harness';
    return Object.keys(link).length ? link : null;
  }

  function applyDeepLink(link) {
    if (!link) return;
    if (link.initiative) {
      const target = findInitiative(link.initiative);
      if (target) {
        revealInitiative(target, true);
        if (applyAutoViewForStatus(target.status)) renderBoard();
      }
      else toast(`深链指向的需求单 #${link.initiative} 不存在。`, 'error');
    }
    if (link.wp) {
      const pkg = findPackage(link.wp);
      if (pkg) {
        // 所属需求单被范围或筛选挡住时，自动切到它所在分组并选中，保证看板可见；随后再打开详情抽屉。
        const initiative = findInitiative(pkg.initiative_id);
        revealInitiative(initiative, false);
        if (initiative && applyAutoViewForStatus(initiative.status)) renderBoard();
        openPackage(link.wp, link.tab || 'overview');
      } else {
        toast(`深链指向的工作包 #${link.wp} 不存在。`, 'error');
      }
    }
    if (link.decision) {
      const decision = findDecision(link.decision);
      if (decision) {
        state.inboxExpanded = true;
        if (decisionTier(decision) === 'ARCHITECT') state.architectInboxExpanded = true;
        state.activeDecisionId = decision.id;
        renderInbox();
        const card = decisionCardElement(decision.id);
        if (card) {
          card.scrollIntoView({ block: 'center' });
          card.focus({ preventScroll: true });
        }
      } else {
        toast(`未找到待裁决单 #${link.decision}，可能已批复或不存在。`, 'error');
      }
    }
    if (link.view === 'harness') openHarnessDialog();
  }

  function consumePendingDeepLink() {
    const link = state.pendingDeepLink;
    if (!link) return;
    state.pendingDeepLink = null;
    applyDeepLink(link);
  }

  function handlePanelDeepLink(raw) {
    if (typeof raw !== 'string' || !raw) return;
    let path = raw;
    try {
      const parsed = JSON.parse(raw);
      if (parsed && typeof parsed.path === 'string') path = parsed.path;
    } catch (error) {
      /* plain path string */
    }
    if (path.charAt(0) !== '/') return;
    const now = Date.now();
    if (path === lastPanelLink.path && now - lastPanelLink.at < 1500) return;
    lastPanelLink = { path, at: now };
    const queryAt = path.indexOf('?');
    const link = parseDeepLink(queryAt >= 0 ? path.slice(queryAt + 1) : '');
    if (!link) return;
    if (!state.booted) state.pendingDeepLink = link;
    else applyDeepLink(link);
  }

  function wireDeepLinks() {
    window.addEventListener('storage', (event) => {
      if (event.key === DEEPLINK_STORAGE_KEY && event.newValue) handlePanelDeepLink(event.newValue);
    });
    try {
      if (typeof BroadcastChannel === 'function') {
        deepLinkChannel = new BroadcastChannel(DEEPLINK_CHANNEL_NAME);
        deepLinkChannel.onmessage = (event) => {
          if (typeof event.data === 'string') handlePanelDeepLink(event.data);
        };
      }
    } catch (error) {
      /* BroadcastChannel is optional; localStorage storage 事件同样能把深链送进主窗口 */
    }
    window.addEventListener('popstate', () => {
      const link = parseDeepLink(window.location.search);
      if (link) applyDeepLink(link);
    });
  }

  function toggleHelpDialog() {
    const dialog = $('#help-dialog');
    if (!dialog) return;
    if (dialog.open) dialog.close();
    else dialog.showModal();
  }

  function closeHelpDialog() {
    const dialog = $('#help-dialog');
    if (dialog && dialog.open) dialog.close();
  }

  function applyKpiStrip() {
    const strip = $('#kpi-strip');
    const button = $('#kpi-toggle');
    if (strip) strip.hidden = Boolean(state.kpiCollapsed);
    if (button) {
      button.setAttribute('aria-expanded', state.kpiCollapsed ? 'false' : 'true');
      button.title = state.kpiCollapsed ? '展开 KPI 概览' : '折叠 KPI 概览';
    }
  }

  function initKpiStrip() {
    try {
      state.kpiCollapsed = localStorage.getItem(KPI_STORAGE_KEY) === '1';
    } catch (error) {
      state.kpiCollapsed = false;
    }
    applyKpiStrip();
  }

  function toggleKpiStrip() {
    state.kpiCollapsed = !state.kpiCollapsed;
    try {
      localStorage.setItem(KPI_STORAGE_KEY, state.kpiCollapsed ? '1' : '0');
    } catch (error) {
      /* preference still applies for this page */
    }
    applyKpiStrip();
  }

  // 启动画面的折纸蜂巢来自惰性 template；克隆时改写成唯一渐变 id，避免与顶栏标志撞 id。
  function materializeBootMark() {
    const template = $('#boot-mark-template');
    if (!template) return;
    const mark = template.content.firstElementChild;
    if (!mark) return;
    const clone = mark.cloneNode(true);
    const gradient = clone.querySelector('linearGradient');
    if (gradient) {
      gradient.id = 'ah-origami-bg-boot';
      for (const node of clone.querySelectorAll('[fill]')) {
        const fill = node.getAttribute('fill');
        if (fill && fill.includes('url(#ah-origami-bg)')) {
          node.setAttribute('fill', fill.replace('url(#ah-origami-bg)', 'url(#ah-origami-bg-boot)'));
        }
      }
    }
    template.replaceWith(clone);
  }

  function isEditingTarget(target) {
    return target instanceof Element && Boolean(target.closest('input, textarea, select, [contenteditable="true"], [contenteditable=""]'));
  }

  function isInteractiveTarget(target) {
    return target instanceof Element && Boolean(target.closest('button, a, input, textarea, select, summary, [role="button"], [role="tab"], [contenteditable="true"], [contenteditable=""]'));
  }

  function moveActiveDecision(direction) {
    const { human, architect } = splitDecisions();
    // 主人优先在置顶的「待主人拍板」里移动；只有审阅席事项时再落到审阅席分组。
    const pool = human.length ? human : architect;
    if (!pool.length) return;
    let index = pool.findIndex((item) => item.id === state.activeDecisionId);
    if (index < 0) index = direction > 0 ? -1 : 0;
    const next = (index + direction + pool.length) % pool.length;
    state.activeDecisionId = pool[next].id;
    state.inboxExpanded = true;
    if (decisionTier(pool[next]) === 'ARCHITECT') state.architectInboxExpanded = true;
    renderInbox();
    const card = decisionCardElement(state.activeDecisionId);
    if (card) {
      card.focus({ preventScroll: true });
      card.scrollIntoView({ block: 'nearest' });
    }
  }

  function focusRecommendedAction() {
    if (!state.decisions.length) return false;
    const { human } = splitDecisions();
    const firstDecision = human.length ? human[0] : state.decisions[0];
    if (!findDecision(state.activeDecisionId)) state.activeDecisionId = firstDecision.id;
    const activeDecision = findDecision(state.activeDecisionId);
    if (activeDecision && decisionTier(activeDecision) === 'ARCHITECT') state.architectInboxExpanded = true;
    if (!state.inboxExpanded) {
      state.inboxExpanded = true;
      renderInbox();
    }
    const card = decisionCardElement(state.activeDecisionId);
    if (!card) return false;
    const preferred = card.querySelector('[data-recommended="true"]:not(:disabled)');
    const fallback = card.querySelector('button[data-action="resolve-decision"]:not(:disabled)');
    const takeover = card.querySelector('[data-action="takeover-decision"]');
    const target = preferred || fallback || takeover;
    if (!target) return false;
    target.focus({ preventScroll: true });
    target.scrollIntoView({ block: 'nearest' });
    return true;
  }

  function handleActionKeydown(event) {
    const sidebarShortcut = (event.ctrlKey || event.metaKey)
      && !event.altKey
      && !event.shiftKey
      && String(event.key || '').toLowerCase() === 'b';
    if (sidebarShortcut) {
      const current = event.target instanceof Element ? event.target : null;
      if (current && isEditingTarget(current)) return;
      event.preventDefault();
      toggleInitiativeSidebar();
      return;
    }
    if (event.defaultPrevented || event.ctrlKey || event.metaKey || event.altKey) return;
    const target = event.target instanceof Element ? event.target : null;
    if (!target) return;
    if ((event.key === 'Enter' || event.key === ' ') && target.matches('.pkg-card[data-action="open-package"], .list-row[data-action="open-package"]')) {
      event.preventDefault();
      target.click();
      return;
    }
    if (event.key === 'Escape' && isMobileSidebar() && state.sidebarMobileOpen) {
      event.preventDefault();
      closeSidebarDrawer();
      return;
    }
    if (isEditingTarget(target)) return;

    if (event.key === 'ArrowRight' || event.key === 'ArrowLeft') {
      const tab = target.closest('.drawer-tab');
      if (tab) {
        const index = DRAWER_TABS.findIndex((item) => item.key === tab.dataset.tab);
        if (index >= 0) {
          const step = event.key === 'ArrowRight' ? 1 : -1;
          const next = DRAWER_TABS[(index + step + DRAWER_TABS.length) % DRAWER_TABS.length];
          event.preventDefault();
          setDrawerTab(next.key);
        }
      }
      return;
    }

    const anyDialog = document.querySelector('dialog[open]');
    const helpDialog = $('#help-dialog');
    const onlyHelpOpen = Boolean(helpDialog && helpDialog.open && anyDialog === helpDialog);
    if (event.key === '?' || (event.key === '/' && event.shiftKey)) {
      if (!anyDialog || onlyHelpOpen) {
        event.preventDefault();
        toggleHelpDialog();
      }
      return;
    }
    if (event.key === 'Escape') {
      if (!anyDialog && (state.usagePanelOpen || state.initiativeMoreOpen)) {
        state.usagePanelOpen = false;
        state.initiativeMoreOpen = false;
        renderInitiativeToolbar();
        return;
      }
      if (!anyDialog && state.inboxExpanded) {
        state.inboxExpanded = false;
        renderInbox();
      }
      return;
    }
    if (anyDialog) return;
    if (event.key === 'j' || event.key === 'J') {
      event.preventDefault();
      moveActiveDecision(1);
      return;
    }
    if (event.key === 'k' || event.key === 'K') {
      event.preventDefault();
      moveActiveDecision(-1);
      return;
    }
    if (event.key === 'Enter') {
      if (isInteractiveTarget(target)) return;
      if (focusRecommendedAction()) event.preventDefault();
    }
  }

  /* ------------------------------------------------------------------ */
  /* 主题、对话框与启动                                                  */
  /* ------------------------------------------------------------------ */

  const THEME_KEY = 'agent-hub-theme';

  function currentTheme() {
    const explicit = document.documentElement.dataset.theme;
    if (explicit === 'light' || explicit === 'dark') return explicit;
    return window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
  }

  function updateThemeButton() {
    const button = $('#theme-btn');
    if (!button) return;
    const dark = currentTheme() === 'dark';
    button.innerHTML = dark ? ICONS.sun : ICONS.moon;
    const label = dark ? '切换到亮色主题' : '切换到暗色主题';
    button.title = label;
    button.setAttribute('aria-label', label);
  }

  function applyStoredTheme() {
    let stored = null;
    try {
      stored = localStorage.getItem(THEME_KEY);
    } catch (error) {
      stored = null;
    }
    if (stored === 'light' || stored === 'dark') document.documentElement.dataset.theme = stored;
    updateThemeButton();
  }

  function toggleTheme() {
    const next = currentTheme() === 'dark' ? 'light' : 'dark';
    document.documentElement.dataset.theme = next;
    try {
      localStorage.setItem(THEME_KEY, next);
    } catch (error) {
      /* theme still applies for this page */
    }
    updateThemeButton();
  }

  function dialogsOutsideClick(dialog) {
    dialog.addEventListener('click', (event) => {
      if (event.target !== dialog) return;
      const rect = dialog.getBoundingClientRect();
      const outside = event.clientX < rect.left || event.clientX > rect.right || event.clientY < rect.top || event.clientY > rect.bottom;
      if (outside) dialog.close();
    });
  }

  function wireDialogs() {
    const drawer = $('#detail-drawer');
    const modal = $('#modal');
    dialogsOutsideClick(modal);
    dialogsOutsideClick(drawer);
    const help = $('#help-dialog');
    if (help) dialogsOutsideClick(help);
    drawer.addEventListener('close', () => {
      drawer.dataset.packageId = '';
      drawer.dataset.tab = '';
      if (state.selectedPackageId !== null) {
        state.selectedPackageId = null;
        state.detail = null;
        state.detailTab = 'overview';
        detailSeq += 1;
        renderBoard();
      }
    });
  }

  // 切回窗口时的兜底刷新：SSE 漏事件或休眠后徽标可能过期，10 秒内不重复。
  function autoRefreshOnReturn() {
    if (!state.booted) return;
    const now = Date.now();
    if (now - lastAutoRefreshAt < FOCUS_REFRESH_MIN_INTERVAL) return;
    lastAutoRefreshAt = now;
    refreshAll();
  }

  // F22：SSE 断线超过阈值时显示全局横幅，并低频轮询 refreshAll 兜底（不再新增 /api/status 调用点）。
  function startStaleFallbackMonitoring() {
    if (staleTickTimer !== null) return;
    staleTickTimer = setInterval(() => {
      if (!state.booted) return;
      applyStaleBanner();
      if (document.hidden || sse.kind === 'live' || !sse.lostSince) return;
      const now = Date.now();
      if (now - sse.lostSince < SSE_STALE_THRESHOLD_MS) return;
      if (now - lastStalePollAt < SSE_STALE_POLL_INTERVAL_MS) return;
      lastStalePollAt = now;
      refreshAll();
    }, 1000);
  }

  function wireStaticControls() {
    $('#refresh-btn').addEventListener('click', () => {
      const button = $('#refresh-btn');
      button.setAttribute('aria-busy', 'true');
      refreshAll({ manual: true });
    });
    $('#theme-btn').addEventListener('click', toggleTheme);
    $('#new-initiative-btn').addEventListener('click', openCreateInitiativeModal);
    $('#help-btn').addEventListener('click', toggleHelpDialog);
    $('#kpi-toggle').addEventListener('click', toggleKpiStrip);
    $('#inbox-toggle').addEventListener('click', () => setInboxExpanded(!state.inboxExpanded));
    $('#boot-retry').addEventListener('click', () => withButtonTask($('#boot-retry'), retryBoot));
    $('#sync-retry-btn').addEventListener('click', () => withButtonTask($('#sync-retry-btn'), async () => {
      await refreshAll({ manual: true });
    }));
    wireInitiativeSidebar();

    const media = window.matchMedia ? window.matchMedia('(prefers-color-scheme: dark)') : null;
    if (media && typeof media.addEventListener === 'function') {
      media.addEventListener('change', () => {
        if (!document.documentElement.dataset.theme) updateThemeButton();
      });
    }

    window.addEventListener('online', () => {
      if (!sse.source) {
        if (sse.timer) {
          clearTimeout(sse.timer);
          sse.timer = null;
        }
        sse.attempt = 0;
        connectSse();
      }
    });

    window.addEventListener('storage', (event) => {
      if (event.key !== THEME_KEY) return;
      if (event.newValue === 'light' || event.newValue === 'dark') {
        document.documentElement.dataset.theme = event.newValue;
        updateThemeButton();
      }
    });

    // 回到前台立即对账并记下时间戳，紧随其后的 focus 不再重复刷新。
    document.addEventListener('visibilitychange', () => {
      if (document.hidden || !state.booted) return;
      lastAutoRefreshAt = Date.now();
      refreshAll();
    });
    window.addEventListener('focus', autoRefreshOnReturn);
  }

  function start() {
    if (document.getElementById('panel-bridge-cluster')) {
      // /panel 上 #panel-bridge-cluster 归 panel.js 唯一渲染与轮询；只有 panel.js 缺席时才回退旧管线，
      // 避免两个脚本同时轮询 /api/status、各写一份 aria-live 节流状态。
      if (window.__AH_PANEL_BRIDGE_OWNER__ !== 'panel') startPanelBridgeBadge();
      return;
    }
    materializeBootMark();
    initKpiStrip();
    initAutoCollapseEmpty();
    initSidebarState();
    applyStoredTheme();
    state.pendingDeepLink = parseDeepLink(window.location.search);
    wireDialogs();
    wireHarnessDialog();
    wireDeepLinks();
    wireStaticControls();
    document.addEventListener('click', handleActionClick);
    document.addEventListener('keydown', handleActionKeydown);
    // 首屏先渲染四端「未知」占位，再等 /api/harness/seats 返回后按已选交付席收窄。
    renderBridgeBadge();
    startStaleFallbackMonitoring();
    loadDeliverySeats();
    loadInitial();
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', start, { once: true });
  } else {
    start();
  }
})();
