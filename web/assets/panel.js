/* Agent Hub 悬浮小窗面板 — 原生 ES2020，无外部依赖；所有服务端文本先转义再拼 HTML。 */
(() => {
  'use strict';

  /* ------------------------------------------------------------------ */
  /* 常量                                                                */
  /* ------------------------------------------------------------------ */

  const TOKEN_THRESHOLD = 400000;
  // 单包「暂停」后的可撤销窗口：与主工作台一致的 5 秒内撤销。
  const PACKAGE_PAUSE_UNDO_MS = 5000;
  const ACTIVE_DELIVERY = new Set(['IN_DEV', 'GATE_CHECKING', 'IN_REVIEW', 'MERGING']);
  const WAITING_STATUSES = new Set(['DRAFT', 'READY_FOR_DEV', 'BLOCKED_BY_DEP']);
  const PAUSED_STATUSES = new Set(['PAUSED', 'BLOCKED_ON_HUMAN']);
  const THEME_KEY = 'agent-hub-theme';
  const DEEPLINK_STORAGE_KEY = 'agent-hub-deeplink';
  const DEEPLINK_CHANNEL_NAME = 'agent-hub-deeplink';
  const DRAFT_STORAGE_KEY = 'agent-hub-panel-drafts';
  // 切回窗口时的兜底刷新最小间隔：SSE 漏事件或休眠后徽标可能过期，但不连刷。
  const FOCUS_REFRESH_MIN_INTERVAL = 10000;
  // SSE 断线超过该时长就提示数据可能过期；不支持 SSE 时按 30 秒轮询兜底。
  const STALE_AFTER_MS = 20000;
  const POLL_FALLBACK_MS = 30000;
  // 与主看板一致的 SSE 增量事件白名单；其余事件回退全量刷新。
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
  const RUNNING_ORDER = [
    'IN_DEV',
    'GATE_CHECKING',
    'IN_REVIEW',
    'MERGING',
    'BLOCKED_ON_HUMAN',
    'PAUSED',
    'READY_FOR_DEV',
    'BLOCKED_BY_DEP',
    'DRAFT',
  ];
  const BRIDGE_ENDS = [
    { client: 'dsh_bridge', short: 'DSH', seat: 'dsh_desktop' },
    { client: 'pi_bridge', short: 'Pi', seat: 'pi_agent' },
    { client: 'codex_bridge', short: 'Codex', seat: 'codex_cli' },
    { client: 'claude_bridge', short: 'Claude', seat: 'claude_code' },
  ];

  const STATUS_LABELS = {
    DRAFT: '草稿',
    BLOCKED_BY_DEP: '等待依赖',
    READY_FOR_DEV: '待开发',
    IN_DEV: '开发中',
    GATE_CHECKING: '门禁检查中',
    IN_REVIEW: '待审阅',
    MERGING: '合入中',
    DONE: '已完成',
    BLOCKED_ON_HUMAN: '待裁决',
    PAUSED: '已暂停',
    CANCELLED: '已取消',
  };

  const INITIATIVE_LABELS = {
    ACTIVE: '活跃',
    PAUSED: '已急停',
    COMPLETED: '已收口',
    CANCELLED: '已取消',
  };

  const DECISION_KIND_LABELS = {
    REWORK_BREAKER: '返工熔断',
    BLUEPRINT_BOUNDARY: '蓝图边界',
    MERGE_CONFLICT: '合入冲突',
    EXECUTION_ANOMALY: '执行异常',
    HIGH_RISK: '高风险',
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

  // 裁决卡主按钮下的单行后果说明：说清按下后会发生什么，避免只看到动作名。
  const ACTION_CONSEQUENCES = {
    ACCEPT_ADVICE: '按审阅席建议继续推进；该裁决单随之关闭。',
    RESET_RETRIES_AND_CONTINUE: '清零返工计数并继续当前工作包；该裁决单随之关闭。',
    UPDATE_BLUEPRINT: '提交新蓝图修订并解除阻塞；该裁决单随之关闭。',
    APPROVE_HIGH_RISK: '放行后回到阻塞前状态继续流转；不等于合入主干。',
  };

  // 主行动候选顺序：推荐动作优先；「指令批示」与「取消工作包」始终留在次级/危险区。
  const PRIMARY_ACTION_ORDER = [
    'ACCEPT_ADVICE',
    'APPROVE_HIGH_RISK',
    'UPDATE_BLUEPRINT',
    'RESET_RETRIES_AND_CONTINUE',
  ];

  const ACTION_SHORTCUTS = {
    ACCEPT_ADVICE: 'A',
    DIRECTIVE: 'D',
    RESET_RETRIES_AND_CONTINUE: 'R',
    CANCEL_WORK_PACKAGE: 'C',
  };

  const ERROR_CODE_HUMAN = {
    validation_error: '提交内容不符合要求',
    forbidden: '没有写操作权限',
    protected_branch: '受保护分支不能直接操作',
    not_found: '对象不存在，可能已被他端处理',
    conflict: '操作与当前状态冲突，可能已被他端先处理',
    internal_error: '服务暂时不可用',
    git_error: 'Git 操作失败',
    git_conflict: 'Git 分支或工作树状态冲突',
    dsh_bridge_offline: 'DSH 桥接当前离线，请先打开 DSH Desktop',
    method_not_allowed: '该操作当前不被支持',
  };

  const SEAT_LABELS = {
    architect: '审阅席',
    lead: '交付席',
  };

  const TABS = ['overview', 'decisions', 'running'];
  const GLOBAL_ERROR_KEY = 'global';

  const ICONS = {
    check: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m5 12 4.5 4.5L19 6.5"/></svg>',
    warning: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 3 2.8 20h18.4L12 3Z"/><path d="M12 9v5"/><circle cx="12" cy="17" r=".8" fill="currentColor" stroke="none"/></svg>',
    play: '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M8 5v14l11-7L8 5Z"/></svg>',
    pause: '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M7 5h3.5v14H7zM13.5 5H17v14h-3.5z"/></svg>',
    inbox: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M4 13h4l1.5 3h5L16 13h4"/><path d="M6 5h12l2 8v6H4v-6l2-8Z"/></svg>',
    clock: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="8"/><path d="M12 7.5V12l3 1.8"/></svg>',
    x: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><path d="m6 6 12 12M18 6 6 18"/></svg>',
    chevronDown: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m6 9 6 6 6-6"/></svg>',
  };

  /* ------------------------------------------------------------------ */
  /* 状态                                                                */
  /* ------------------------------------------------------------------ */

  const state = {
    status: null,
    initiatives: [],
    packages: [],
    decisions: [],
    initiativeMap: new Map(),
    packageMap: new Map(),
    sessions: new Map(),
    sessionsLoaded: false,
    sessionsComplete: false,
    deliverySeats: null,
    loadedOnce: false,
    initialError: null,
    syncError: null,
    lastDataAt: null,
    activeTab: 'overview',
    architectExpanded: false,
    ownerTakeover: new Set(),
    expandedDecisions: new Set(),
    rawEvidenceOpen: new Set(),
    draftComments: new Map(),
    draftMeta: new Map(),
    draftRestored: new Set(),
    draftNotices: [],
    draftsNotified: false,
    invalidDecisionKeys: new Set(),
    busyDecisions: new Set(),
    busyPackages: new Set(),
    globalBusy: false,
    refreshing: false,
    sessionsBusy: false,
    readOnly: false,
    readOnlyHttp: 0,
    readOnlyText: '',
    decisionFilters: { tier: 'all', kind: 'all' },
    activeDecisionKey: null,
    inlineErrors: new Map(),
    retryOps: new Map(),
    helpOpen: false,
    moreOpen: false,
    panelBridgeSig: '',
  };

  const sse = {
    source: null,
    timer: null,
    cursor: 0,
    attempt: 0,
    openedOnce: false,
    hadFailure: false,
    initialized: false,
    label: '连接中',
    kind: 'connecting',
    disconnectedAt: null,
    staleTimer: null,
    stale: false,
    pollTimer: null,
  };

  let eventRefreshTimer = null;
  let pendingSseEvents = [];
  let pendingSseFull = false;
  let stateEpoch = 0;
  let refreshPromise = null;
  let refreshQueued = false;
  let confirmCtx = null;
  let blueprintCtx = null;
  let blueprintToken = 0;
  let controlCtx = null;
  let smokeSent = false;
  let lastAutoRefreshAt = 0;

  const $ = (selector, root = document) => root.querySelector(selector);
  const numberFormat = new Intl.NumberFormat('zh-CN');

  // 与主看板同一口径：75% 琥珀 / 95% 橙红 / 100% 轮转徽标。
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

  function wpStatusClass(status) {
    const raw = String(status ?? '');
    return Object.prototype.hasOwnProperty.call(STATUS_LABELS, raw) ? `wp-status--${raw.toLowerCase()}` : '';
  }

  /* ------------------------------------------------------------------ */
  /* 基础工具                                                            */
  /* ------------------------------------------------------------------ */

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

  function isObj(value) {
    return value !== null && typeof value === 'object' && !Array.isArray(value);
  }

  function hasText(value) {
    return typeof value === 'string' && value.trim() !== '';
  }

  function toCount(value) {
    if (value === null || value === undefined || value === '' || typeof value === 'boolean') return null;
    const n = Number(value);
    return Number.isFinite(n) && n >= 0 ? Math.trunc(n) : null;
  }

  function requireId(value) {
    if (value === null || value === undefined || value === '') return null;
    const n = Number(value);
    if (!Number.isInteger(n) || n <= 0 || !Number.isSafeInteger(n)) return null;
    return n;
  }

  function decisionKey(value) {
    const n = requireId(value);
    return n === null ? `raw:${String(value ?? '')}` : `id:${n}`;
  }

  function decisionErrorKey(key) {
    return `decision:${key}`;
  }

  function packageErrorKey(id) {
    return `pkg:${id}`;
  }

  function formatNumber(value) {
    const n = Number(value);
    return Number.isFinite(n) ? numberFormat.format(n) : '0';
  }

  function pad2(value) {
    return String(value).padStart(2, '0');
  }

  function formatClock(timestamp) {
    const n = Number(timestamp);
    const date = new Date(Number.isFinite(n) && n > 0 ? n : Date.now());
    return `${pad2(date.getHours())}:${pad2(date.getMinutes())}`;
  }

  function errorMessage(error) {
    if (!error) return '未知错误';
    if (typeof error === 'string') return error;
    return error.message || String(error);
  }

  function hasChinese(text) {
    return /[\u4e00-\u9fff]/.test(String(text ?? ''));
  }

  // 错误码 / HTTP 状态映射成人话，避免把英文或裸状态码直接甩给主人。
  function humanErrorMessage(error) {
    if (!error) return '未知错误';
    const status = Number(error.status);
    if (status === 401) return '登录凭证已失效，请重新打开页面或桌面端后再试。';
    if (status === 403) return '当前为只读权限，不能执行写操作。';
    const code = typeof error.code === 'string' ? error.code : '';
    if (code && Object.prototype.hasOwnProperty.call(ERROR_CODE_HUMAN, code)) {
      const mapped = ERROR_CODE_HUMAN[code];
      const raw = errorMessage(error);
      if (hasChinese(raw) && raw !== mapped) return `${mapped}：${raw}`;
      return mapped;
    }
    if (status === 400) return '提交内容不符合要求，请检查后再试。';
    if (status === 404) return '对象不存在，可能已被他端处理。';
    if (status === 409) return '操作与当前状态冲突，可能已被他端先处理；请刷新后重试。';
    if (status >= 500) return '服务暂时不可用，请稍后重试。';
    const raw = errorMessage(error);
    return hasChinese(raw) ? raw : `操作失败（${code || (Number.isFinite(status) ? status : '未知错误')}）`;
  }

  function isReadOnlyFailure(error) {
    const status = Number(error && error.status);
    return status === 401 || status === 403;
  }

  function markReadOnly(error) {
    if (!isReadOnlyFailure(error)) return false;
    if (!state.readOnly) {
      state.readOnly = true;
      state.readOnlyHttp = Number(error.status);
      state.readOnlyText = Number(error.status) === 401
        ? '只读模式：登录凭证已失效（HTTP 401），已禁用批复、急停等写操作，请重新打开页面或桌面端。'
        : '只读模式：当前账号没有写操作权限（HTTP 403），已禁用批复、急停等写操作。';
    }
    return true;
  }

  function activeDelivery(status) {
    return ACTIVE_DELIVERY.has(status);
  }

  // 与主看板 / 后端同一口径：在途、待裁决或暂停但阻塞前仍占槽。
  function occupiesDeliverySlot(pkg) {
    if (!isObj(pkg)) return false;
    if (activeDelivery(pkg.status)) return true;
    if (pkg.status === 'BLOCKED_ON_HUMAN') return activeDelivery(pkg.blocked_from);
    if (pkg.status === 'PAUSED') {
      if (activeDelivery(pkg.paused_from)) return true;
      if (pkg.paused_from === 'BLOCKED_ON_HUMAN') return activeDelivery(pkg.blocked_from);
    }
    return false;
  }

  function statusRank(status) {
    const index = RUNNING_ORDER.indexOf(String(status ?? ''));
    return index === -1 ? RUNNING_ORDER.length : index;
  }

  function idSortValue(value) {
    const n = Number(value);
    return Number.isFinite(n) ? n : Number.MAX_SAFE_INTEGER;
  }

  function getOpenInitiatives() {
    return state.initiatives
      .filter((item) => item.status === 'ACTIVE' || item.status === 'PAUSED')
      .slice()
      .sort((a, b) => idSortValue(a.id) - idSortValue(b.id));
  }

  function getRunningPackages() {
    return state.packages
      .filter((item) => item.status !== 'DONE' && item.status !== 'CANCELLED')
      .slice()
      .sort((a, b) => {
        const rankA = statusRank(a.status);
        const rankB = statusRank(b.status);
        if (rankA !== rankB) return rankA - rankB;
        return idSortValue(a.id) - idSortValue(b.id);
      });
  }

  function findDecisionById(value) {
    const id = requireId(value);
    if (id === null) return null;
    return state.decisions.find((item) => requireId(item.id) === id) || null;
  }

  function findDecisionByKey(key) {
    return state.decisions.find((item) => decisionKey(item.id) === key) || null;
  }

  function decisionCounts() {
    const summary = isObj(state.status) ? state.status : null;
    const decisions = summary && isObj(summary.decisions) ? summary.decisions : null;
    let human = decisions ? toCount(decisions.open_human) : null;
    let architect = decisions ? toCount(decisions.open_architect) : null;
    let total = decisions ? toCount(decisions.open) : null;
    if (human === null && state.loadedOnce) human = splitDecisions().human.length;
    if (architect === null && state.loadedOnce) architect = splitDecisions().architect.length;
    if (total === null && human !== null && architect !== null) total = human + architect;
    return { human, architect, total };
  }

  function openDecisionCount() {
    const counts = decisionCounts();
    if (counts.human !== null) return counts.human;
    return state.loadedOnce ? splitDecisions().human.length : 0;
  }

  function architectDecisionCount() {
    const counts = decisionCounts();
    if (counts.architect !== null) return counts.architect;
    return state.loadedOnce ? splitDecisions().architect.length : 0;
  }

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
    if (!brief || !isObj(brief)) return null;
    return brief;
  }

  function adviceLabelFor(decision) {
    if (decisionTier(decision) === 'ARCHITECT') return '系统提示';
    const brief = decisionBrief(decision);
    if (brief || decision.kind === 'BLUEPRINT_BOUNDARY') return '审阅席建议';
    return '系统提示';
  }

  /* ------------------------------------------------------------------ */
  /* 宿主与 IPC                                                          */
  /* ------------------------------------------------------------------ */

  function getIpc() {
    if (window.ipc && typeof window.ipc.postMessage === 'function') return window.ipc;
    return null;
  }

  function isAttachedMode() {
    return window.__AGENT_HUB_SERVICE_MODE__ === 'attached';
  }

  function applyHostInfo() {
    const hostEl = $('#host-address');
    if (hostEl) {
      const host = location.host || `${location.hostname || '127.0.0.1'}${location.port ? `:${location.port}` : ''}`;
      let short = host;
      if (location.port) short = `:${location.port}`;
      else if (location.hostname === '127.0.0.1' || location.hostname === 'localhost') short = '本机';
      else if (location.hostname) short = location.hostname;
      hostEl.textContent = short;
      hostEl.title = `当前服务地址：${host}`;
      hostEl.setAttribute('aria-label', `当前服务地址 ${host}`);
    }
    const modeEl = $('#service-mode');
    const attached = isAttachedMode();
    if (modeEl) {
      modeEl.hidden = !attached;
      modeEl.textContent = attached ? '附着模式' : '';
    }
    const quitBtn = $('#quit-btn');
    if (quitBtn) {
      const hasIpc = Boolean(getIpc());
      quitBtn.hidden = !hasIpc;
      quitBtn.disabled = false;
      quitBtn.title = hasIpc ? '退出桌面端' : '退出仅在桌面端可用';
    }
  }

  function sendSmokeReadyOnce() {
    if (window.__AGENT_HUB_SMOKE__ !== true) return;
    if (smokeSent) return;
    const ipc = getIpc();
    if (!ipc) return;
    smokeSent = true;
    try {
      ipc.postMessage(JSON.stringify({ action: 'smoke_ready', view: 'panel' }));
    } catch (error) {
      /* 宿主通道不可用时忽略，不留下控制台报错 */
    }
  }

  /* ------------------------------------------------------------------ */
  /* API                                                                 */
  /* ------------------------------------------------------------------ */

  async function api(path, options = {}) {
    let response;
    try {
      const init = { method: options.method || 'GET', cache: 'no-store' };
      if (options.body !== undefined) {
        init.headers = { 'Content-Type': 'application/json' };
        init.body = JSON.stringify(options.body);
      }
      response = await fetch(path, init);
    } catch (error) {
      throw new Error('无法连接 Agent Hub，请确认本机服务仍在运行。');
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
      const code = isObj(data) && isObj(data.error) && typeof data.error.code === 'string' ? data.error.code : '';
      const detail = isObj(data) && isObj(data.error) && hasText(data.error.message)
        ? data.error.message
        : `请求失败（HTTP ${response.status}）`;
      const failure = new Error(detail);
      failure.status = response.status;
      failure.code = code;
      throw failure;
    }
    return data;
  }

  function expectObject(value, label) {
    if (!isObj(value)) throw new Error(`${label}返回格式异常。`);
    return value;
  }

  function asObjectList(value) {
    if (!Array.isArray(value)) return [];
    return value.filter((item) => isObj(item));
  }

  /* ------------------------------------------------------------------ */
  /* SSE 实时事件流                                                      */
  /* ------------------------------------------------------------------ */

  function setConnection(kind, label) {
    sse.kind = kind;
    sse.label = label;
    const indicator = $('#sse-indicator');
    const text = $('#sse-label');
    if (indicator) {
      indicator.className = `sse sse--${kind}`;
      indicator.title = `实时事件流：${label}`;
    }
    if (text) text.textContent = label;
    renderSseTooltip();
  }

  function clearStaleState() {
    if (sse.staleTimer) {
      clearTimeout(sse.staleTimer);
      sse.staleTimer = null;
    }
    sse.disconnectedAt = null;
    sse.stale = false;
    renderStaleBanner();
  }

  function markStale() {
    if (sse.kind === 'live' || sse.kind === 'polling') return;
    sse.stale = true;
    renderStaleBanner();
  }

  function noteSseDisconnected() {
    if (sse.kind === 'polling') return;
    if (sse.disconnectedAt === null) sse.disconnectedAt = Date.now();
    if (sse.staleTimer) return;
    const elapsed = Date.now() - sse.disconnectedAt;
    const wait = Math.max(0, STALE_AFTER_MS - elapsed);
    sse.staleTimer = setTimeout(() => {
      sse.staleTimer = null;
      markStale();
    }, wait);
  }

  function startPollingFallback() {
    if (sse.pollTimer !== null) return;
    sse.stale = false;
    sse.disconnectedAt = null;
    if (sse.staleTimer) {
      clearTimeout(sse.staleTimer);
      sse.staleTimer = null;
    }
    sse.pollTimer = setInterval(() => {
      if (document.hidden) return;
      fire(refreshAll());
    }, POLL_FALLBACK_MS);
    renderStaleBanner();
  }

  function connectSse() {
    if (sse.source) return;
    if (typeof EventSource === 'undefined') {
      setConnection('polling', '30 秒轮询');
      startPollingFallback();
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
      source = new EventSource(`/api/events?client=panel${query}`);
    } catch (error) {
      scheduleReconnect();
      return;
    }
    sse.source = source;

    source.onopen = () => {
      if (sse.source !== source) return;
      const wasReconnect = sse.openedOnce || sse.attempt > 0 || sse.hadFailure;
      sse.openedOnce = true;
      sse.attempt = 0;
      sse.hadFailure = false;
      clearStaleState();
      setConnection('live', '实时已连接');
      if (wasReconnect) {
        // 断线重连或此前加载失败后，以全量快照对账。
        fire(refreshAll());
      }
    };

    source.onmessage = (message) => {
      if (sse.source !== source) return;
      let event = null;
      try {
        event = JSON.parse(message.data);
      } catch (error) {
        return;
      }
      const id = Number(event && event.id);
      if (Number.isFinite(id)) {
        if (id <= sse.cursor) return;
        if (sse.cursor > 0 && id > sse.cursor + 1) pendingSseFull = true;
        sse.cursor = Math.trunc(id);
      }
      pendingSseEvents.push(event);
      scheduleEventRefresh();
    };

    // 纯内存瞬时事件：没有 id、不进游标；只把订阅快照原地合入 state.status 并立刻刷新桥接徽标，零额外请求。
    source.addEventListener('subscribers_changed', (message) => {
      if (sse.source !== source) return;
      applySubscribersSnapshot(message && message.data);
    });

    source.onerror = () => {
      if (sse.source !== source) return;
      sse.hadFailure = true;
      try {
        source.close();
      } catch (error) {
        /* ignore */
      }
      sse.source = null;
      noteSseDisconnected();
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
    const byClient = payload && isObj(payload) ? payload.sse_subscribers_by_client : null;
    if (!isObj(byClient)) return;
    if (!isObj(state.status)) return;
    // 原地合入：保留 state.status 的其余字段与对象引用，徽标与订阅数提示只依赖这两个字段。
    const total = Number(payload.sse_subscribers);
    if (Number.isFinite(total)) state.status.sse_subscribers = total;
    state.status.sse_subscribers_by_client = byClient;
    renderBridgeBadge();
    renderSseTooltip();
  }

  function scheduleReconnect() {
    if (sse.source) return;
    if (sse.pollTimer !== null) return;
    if (sse.timer) clearTimeout(sse.timer);
    noteSseDisconnected();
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

  function retrySse() {
    if (sse.pollTimer !== null) {
      fire(refreshAll({ manual: true }));
      return;
    }
    if (sse.timer) {
      clearTimeout(sse.timer);
      sse.timer = null;
    }
    if (sse.source) {
      try {
        sse.source.close();
      } catch (error) {
        /* ignore */
      }
      sse.source = null;
    }
    sse.attempt = 0;
    clearStaleState();
    setConnection('connecting', '连接中');
    connectSse();
    fire(refreshAll({ manual: true }));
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
    if (!state.loadedOnce) return;
    if (full) {
      fire(refreshAll());
      return;
    }
    if (!events.length) return;
    try {
      await applyEventPatch(events);
    } catch (error) {
      fire(refreshAll());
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
    const epoch = ++stateEpoch;
    const types = new Set(events.map((event) => event.event_type));
    const packageIds = [...new Set(events.map((event) => Number(event.work_package_id)))];
    const wantsDecisions = [...types].some((type) => DECISION_EVENT_TYPES.has(type));
    const requests = [api('/api/status')];
    for (const id of packageIds) requests.push(api(`/api/work-packages/${id}`));
    if (wantsDecisions) requests.push(api('/api/decisions?status=OPEN'));
    let responses;
    try {
      responses = await Promise.all(requests);
    } catch (error) {
      markReadOnly(error);
      throw error;
    }
    if (epoch !== stateEpoch) return;
    state.status = expectObject(responses[0], '状态接口');
    for (let index = 0; index < packageIds.length; index += 1) {
      const fresh = expectObject(responses[index + 1], '工作包详情');
      const at = state.packages.findIndex((pkg) => Number(pkg.id) === packageIds[index]);
      if (at >= 0) state.packages[at] = fresh;
      else state.packages.push(fresh);
    }
    if (wantsDecisions) {
      state.decisions = asObjectList(responses[responses.length - 1]);
    }
    state.loadedOnce = true;
    state.syncError = null;
    state.lastDataAt = Date.now();
    rebuildMaps();
    pruneWorkingState();
    await refreshSessions(packageIds);
    if (epoch !== stateEpoch) return;
    renderAll();
  }

  /* ------------------------------------------------------------------ */
  /* 数据刷新                                                            */
  /* ------------------------------------------------------------------ */

  function rebuildMaps() {
    const initiativeMap = new Map();
    for (const item of state.initiatives) {
      const id = requireId(item.id);
      if (id !== null) initiativeMap.set(id, item);
    }
    state.initiativeMap = initiativeMap;

    const packageMap = new Map();
    for (const item of state.packages) {
      const id = requireId(item.id);
      if (id !== null) packageMap.set(id, item);
    }
    state.packageMap = packageMap;
  }

  function draftKeyLabel(key) {
    return key.startsWith('id:') ? `#${key.slice(3)}` : `「${key}」`;
  }

  function pruneWorkingState() {
    const openKeys = new Set(state.decisions.map((item) => decisionKey(item.id)));
    const lost = [];
    for (const key of Array.from(state.draftComments.keys())) {
      if (!openKeys.has(key) && !state.busyDecisions.has(key)) {
        const meta = state.draftMeta.get(key);
        const savedAt = meta && Number.isFinite(meta.updatedAt) ? meta.updatedAt : Date.now();
        lost.push({ key, savedAt });
        state.draftComments.delete(key);
        state.draftMeta.delete(key);
        state.draftRestored.delete(key);
      }
    }
    if (lost.length) {
      writeDraftStore();
      for (const item of lost) {
        const text = `裁决单 ${draftKeyLabel(item.key)} 已被他端处理，你未提交的批注草稿（${formatClock(item.savedAt)} 保存）已失效。`;
        state.draftNotices.push({ id: `${Date.now()}-${item.key}`, text });
      }
      toast(`有 ${lost.length} 条批注草稿对应的裁决单已被他端处理，未提交内容不再可用。`, 'warn');
    }
    for (const key of Array.from(state.expandedDecisions)) {
      if (!openKeys.has(key)) state.expandedDecisions.delete(key);
    }
    for (const key of Array.from(state.rawEvidenceOpen)) {
      if (!openKeys.has(key)) state.rawEvidenceOpen.delete(key);
    }
    for (const key of Array.from(state.ownerTakeover)) {
      const decision = state.decisions.find((item) => decisionKey(item.id) === key);
      if (!decision || decisionTier(decision) !== 'ARCHITECT') state.ownerTakeover.delete(key);
    }
    for (const key of Array.from(state.inlineErrors.keys())) {
      if (key.startsWith('decision:')) {
        const dKey = key.slice('decision:'.length);
        if (!openKeys.has(dKey) && !state.busyDecisions.has(dKey)) {
          state.inlineErrors.delete(key);
          state.retryOps.delete(key);
        }
      } else if (key.startsWith('pkg:')) {
        const id = requireId(key.slice('pkg:'.length));
        if (id !== null && !state.packageMap.has(id)) {
          state.inlineErrors.delete(key);
          state.retryOps.delete(key);
        }
      }
    }
    for (const key of Array.from(state.invalidDecisionKeys)) {
      if (!openKeys.has(key)) state.invalidDecisionKeys.delete(key);
    }
  }

  async function fetchPkgSessions(id) {
    try {
      const data = await api(`/api/work-packages/${encodeURIComponent(String(id))}/sessions`);
      if (!isObj(data)) throw new Error('会话链返回格式异常。');
      const sessions = asObjectList(data.sessions);
      let latest = null;
      let latestSeq = -Infinity;
      for (const session of sessions) {
        if (session.status !== 'ACTIVE') continue;
        const seq = Number(session.seq);
        if (!Number.isFinite(seq)) continue;
        if (!latest || seq > latestSeq) {
          latest = session;
          latestSeq = seq;
        }
      }
      return { latest, shouldRotate: data.should_rotate === true, error: null };
    } catch (error) {
      markReadOnly(error);
      return { latest: null, shouldRotate: false, error: humanErrorMessage(error) };
    }
  }

  async function refreshSessions(onlyIds = null) {
    const restrict = Array.isArray(onlyIds) ? new Set(onlyIds.map(String)) : null;
    const running = getRunningPackages();
    const previous = state.sessions instanceof Map ? state.sessions : new Map();
    const next = new Map();
    const targets = [];
    for (const pkg of running) {
      const id = requireId(pkg.id);
      if (id === null) continue;
      if (!restrict || restrict.has(String(pkg.id))) targets.push({ pkg, id });
      else if (previous.has(id)) next.set(id, previous.get(id));
    }
    await Promise.all(
      targets.map(async ({ id }) => {
        const result = await fetchPkgSessions(id);
        const prev = previous.get(id);
        if (result.error) {
          if (prev) {
            // 保留上一次会话链数据，同时标记失败原因。
            next.set(id, {
              latest: prev.latest || null,
              shouldRotate: prev.shouldRotate === true,
              error: result.error,
              preserved: true,
            });
          } else {
            next.set(id, { latest: null, shouldRotate: false, error: result.error, preserved: false });
          }
        } else {
          next.set(id, {
            latest: result.latest,
            shouldRotate: result.shouldRotate,
            error: null,
            preserved: false,
          });
        }
      }),
    );
    // 每次刷新都只保留当前在途集合的 sessions，离开或收口后旧数据不参与计数（F21）。
    state.sessions = next;
    state.sessionsLoaded = true;
    let complete = true;
    for (const pkg of running) {
      const id = requireId(pkg.id);
      if (id === null) {
        complete = false;
        break;
      }
      const entry = next.get(id);
      if (!entry || (entry.error && !entry.preserved)) {
        complete = false;
        break;
      }
    }
    state.sessionsComplete = complete;
  }

  function setRefreshBusy(busy) {
    state.refreshing = Boolean(busy);
    const refreshBtn = $('#refresh-btn');
    if (refreshBtn) {
      refreshBtn.disabled = Boolean(busy);
      if (busy) refreshBtn.setAttribute('aria-busy', 'true');
      else refreshBtn.removeAttribute('aria-busy');
    }
    const retryBtn = $('#connection-retry');
    if (retryBtn) retryBtn.disabled = Boolean(busy);
  }

  function updateBanner() {
    const banner = $('#connection-banner');
    const text = $('#connection-banner-text');
    if (!banner || !text) return;
    let message = '';
    if (state.readOnly && !state.loadedOnce) {
      message = '';
    } else if (state.syncError) {
      message = `刷新失败：${state.syncError}。正在显示上一次数据。`;
    } else if (state.initialError) {
      message = `连接失败：${state.initialError}。`;
    }
    if (!message) {
      banner.hidden = true;
      text.textContent = '';
      return;
    }
    text.textContent = message;
    banner.hidden = false;
  }

  function deliverySeatsFromPayload(payload) {
    if (!isObj(payload)) return null;
    const seats = isObj(payload.seats) ? payload.seats : payload;
    let leads = [];
    if (Array.isArray(seats.tech_leads)) leads = seats.tech_leads.filter((item) => typeof item === 'string');
    else if (hasText(seats.tech_lead)) leads = [seats.tech_lead];
    return { tech_leads: leads.slice() };
  }

  async function runRefresh(options = {}) {
    setRefreshBusy(true);
    const epoch = ++stateEpoch;
    try {
      const seatsPromise = api('/api/harness/seats').catch(() => null);
      try {
        const responses = await Promise.all([
          api('/api/status'),
          api('/api/initiatives'),
          api('/api/work-packages'),
          api('/api/decisions?status=OPEN'),
          seatsPromise,
        ]);
        if (epoch !== stateEpoch) return false;
        const status = expectObject(responses[0], '状态接口');
        const initiatives = asObjectList(responses[1]);
        const packages = asObjectList(responses[2]);
        const decisions = asObjectList(responses[3]);
        const seats = deliverySeatsFromPayload(responses[4]);

        state.status = status;
        state.initiatives = initiatives;
        state.packages = packages;
        state.decisions = decisions;
        if (seats) state.deliverySeats = seats;
        state.loadedOnce = true;
        state.initialError = null;
        state.syncError = null;
        state.lastDataAt = Date.now();
        rebuildMaps();
        pruneWorkingState();
      } catch (error) {
        markReadOnly(error);
        const message = humanErrorMessage(error);
        if (!state.loadedOnce) state.initialError = message;
        else state.syncError = message;
        renderAll();
        if (options.manual && !state.readOnly) toast(`刷新失败：${message}`, 'error');
        return false;
      }

      // 首屏起就拉取全部在途工作包的会话链，让「需要关注」准确计入 Token 水位（F1）；
      // 非运行中 Tab 也照常拉取，只是不重绘隐藏 Tab。
      try {
        await refreshSessions();
      } catch (error) {
        /* 会话链是逐包容错请求，这里仅兜底，不影响主数据 */
        state.sessionsComplete = false;
      }
      if (epoch !== stateEpoch) return false;

      renderAll();
      return true;
    } finally {
      setRefreshBusy(false);
    }
  }

  function refreshAll(options = {}) {
    if (refreshPromise) {
      refreshQueued = true;
      return refreshPromise;
    }
    refreshPromise = runRefresh(options).finally(() => {
      refreshPromise = null;
      if (refreshQueued) {
        refreshQueued = false;
        fire(refreshAll());
      }
    });
    return refreshPromise;
  }

  function fire(promise) {
    try {
      Promise.resolve(promise).catch((error) => {
        toast(errorMessage(error), 'error');
      });
    } catch (error) {
      toast(errorMessage(error), 'error');
    }
  }

  /* ------------------------------------------------------------------ */
  /* Toast / 对话框基础                                                  */
  /* ------------------------------------------------------------------ */

  function toast(message, tone = 'info', options = {}) {
    const region = $('#toast-region');
    if (!region) return null;
    while (region.children.length >= 3) region.firstElementChild.remove();
    const node = document.createElement('div');
    node.className = `toast toast--${tone}`;
    const text = document.createElement('span');
    text.className = 'toast-text';
    text.textContent = String(message ?? '');
    node.append(text);
    if (options && hasText(options.actionLabel)) {
      const action = document.createElement('button');
      action.type = 'button';
      action.className = 'toast-action';
      action.textContent = String(options.actionLabel);
      action.addEventListener('click', async () => {
        if (action.disabled) return;
        action.disabled = true;
        try {
          if (typeof options.onAction === 'function') await options.onAction();
        } catch (error) {
          toast(`操作失败：${humanErrorMessage(error)}`, 'error');
        } finally {
          if (node.isConnected) node.remove();
        }
      });
      node.append(action);
    }
    const close = document.createElement('button');
    close.type = 'button';
    close.className = 'toast-close';
    close.setAttribute('aria-label', '关闭提示');
    close.textContent = '×';
    close.addEventListener('click', () => node.remove());
    node.append(close);
    region.append(node);
    const fallbackDuration = tone === 'error' ? 6000 : 3800;
    const duration = options && Number.isFinite(options.duration) ? Math.max(1000, options.duration) : fallbackDuration;
    setTimeout(() => {
      if (!node.isConnected) return;
      node.classList.add('is-leaving');
      setTimeout(() => {
        if (node.isConnected) node.remove();
      }, 200);
    }, duration);
    return node;
  }

  function openDialog(dialog) {
    if (!dialog || dialog.open) return;
    if (typeof dialog.showModal === 'function') {
      try {
        dialog.showModal();
        return;
      } catch (error) {
        /* fall through to open attribute */
      }
    }
    dialog.setAttribute('open', '');
  }

  function closeDialog(dialog) {
    if (!dialog) return;
    if (typeof dialog.close === 'function' && dialog.open) {
      try {
        dialog.close();
        return;
      } catch (error) {
        /* fall through */
      }
    }
    dialog.removeAttribute('open');
  }

  function showDialogError(element, message) {
    if (!element) return;
    const textEl = element.querySelector('[data-role="dialog-error-text"]');
    if (textEl) textEl.textContent = String(message ?? '');
    else element.textContent = String(message ?? '');
    element.hidden = false;
  }

  function clearDialogError(element) {
    if (!element) return;
    const textEl = element.querySelector('[data-role="dialog-error-text"]');
    if (textEl) textEl.textContent = '';
    else element.textContent = '';
    element.hidden = true;
  }

  function setDialogBusy(dialog, busy, primary) {
    if (!dialog) return;
    for (const button of dialog.querySelectorAll('.dlg-foot button')) {
      button.disabled = Boolean(busy) || state.readOnly;
    }
    if (primary && primary.isConnected) {
      if (busy) primary.setAttribute('aria-busy', 'true');
      else primary.removeAttribute('aria-busy');
    }
  }

  function setInlineError(key, message, retryFn) {
    state.inlineErrors.set(key, { message: String(message ?? '') });
    if (typeof retryFn === 'function') state.retryOps.set(key, retryFn);
    else state.retryOps.delete(key);
  }

  function clearInlineError(key) {
    state.inlineErrors.delete(key);
    state.retryOps.delete(key);
  }

  function inlineErrorHtml(key) {
    const entry = state.inlineErrors.get(key);
    if (!entry) return '';
    const hasRetry = state.retryOps.has(key);
    let retry = '';
    if (hasRetry) {
      const disabled = state.readOnly;
      retry = `<button type="button" class="btn btn--xs" data-action="retry-op" data-retry-key="${esc(key)}"${disabled ? ' disabled title="只读模式：已禁用写操作"' : ''}>重试</button>`;
    }
    return `<div class="inline-error" data-role="inline-error" data-error-key="${esc(key)}" role="alert"><span class="inline-error-text">${esc(entry.message)}</span>${retry}</div>`;
  }

  function fillInlineErrorContainer(container, key) {
    if (!container) return;
    const entry = state.inlineErrors.get(key);
    if (!entry) {
      container.hidden = true;
      container.textContent = '';
      return;
    }
    container.hidden = false;
    container.textContent = '';
    const text = document.createElement('span');
    text.className = 'inline-error-text';
    text.textContent = entry.message;
    container.appendChild(text);
    if (state.retryOps.has(key)) {
      const button = document.createElement('button');
      button.type = 'button';
      button.className = 'btn btn--xs';
      button.dataset.action = 'retry-op';
      button.dataset.retryKey = key;
      button.textContent = '重试';
      if (state.readOnly) {
        button.disabled = true;
        button.title = '只读模式：已禁用写操作';
      }
      container.appendChild(button);
    }
  }

  async function retryInline(key) {
    const fn = state.retryOps.get(key);
    if (typeof fn !== 'function') return;
    if (state.readOnly) {
      toast('只读模式：已禁用写操作。', 'warn');
      return;
    }
    clearInlineError(key);
    renderAll();
    try {
      await fn();
    } catch (error) {
      toast(humanErrorMessage(error), 'error');
    }
  }

  /* ------------------------------------------------------------------ */
  /* 渲染：通用                                                          */
  /* ------------------------------------------------------------------ */

  function emptyHtml(kind, title, sub, icon) {
    if (kind === 'loading') {
      return `<div class="empty-state empty-state--loading"><span class="spinner" aria-hidden="true"></span><span class="empty-title">${esc(title || '正在读取…')}</span><span class="empty-sub">${esc(sub || '')}</span></div>`;
    }
    const cls = kind === 'error' ? 'empty-state empty-state--error' : 'empty-state';
    const glyph = icon || (kind === 'error' ? ICONS.warning : ICONS.inbox);
    return `<div class="${cls}">${glyph}<span class="empty-title">${esc(title)}</span><span class="empty-sub">${esc(sub)}</span></div>`;
  }

  function statusGlyph(status) {
    if (activeDelivery(status)) return ICONS.play;
    if (status === 'PAUSED') return ICONS.pause;
    if (status === 'BLOCKED_ON_HUMAN') return ICONS.warning;
    if (status === 'DONE') return ICONS.check;
    if (status === 'CANCELLED') return ICONS.x;
    return ICONS.clock;
  }

  function initiativeGlyph(status) {
    if (status === 'ACTIVE') return ICONS.play;
    if (status === 'PAUSED') return ICONS.pause;
    if (status === 'COMPLETED') return ICONS.check;
    if (status === 'CANCELLED') return ICONS.x;
    return ICONS.clock;
  }

  function statusBadge(status) {
    const raw = String(status ?? '');
    const label = STATUS_LABELS[raw] || raw || '未知状态';
    const cls = ['badge', wpStatusClass(raw)].filter(Boolean).join(' ');
    return `<span class="${cls}" title="状态码：${esc(raw || 'UNKNOWN')}"><span class="badge-glyph" aria-hidden="true">${statusGlyph(raw)}</span>${esc(label)}</span>`;
  }

  function initiativeStatusBadge(status, globallyPaused) {
    const raw = String(status ?? '');
    let label;
    if (raw === 'ACTIVE') label = '活跃';
    else if (raw === 'PAUSED') label = globallyPaused ? '已全局急停' : '已急停';
    else label = INITIATIVE_LABELS[raw] || raw || '未知状态';
    const tone = raw === 'ACTIVE'
      ? 'badge--ok'
      : raw === 'PAUSED'
        ? 'badge--danger'
        : raw === 'COMPLETED'
          ? 'badge--info'
          : '';
    const cls = ['badge', tone].filter(Boolean).join(' ');
    return `<span class="${cls}" title="状态码：${esc(raw || 'UNKNOWN')}"><span class="badge-glyph" aria-hidden="true">${initiativeGlyph(raw)}</span>${esc(label)}</span>`;
  }

  /* ------------------------------------------------------------------ */
  /* 渲染：系统状态、桥接、横幅                                          */
  /* ------------------------------------------------------------------ */

  function renderStatusPill() {
    const pill = $('#status-pill');
    const text = $('#status-pill-text');
    if (!pill) return;
    const globallyPaused = Boolean(state.status && state.status.globally_paused === true);
    let kind = 'pill--running';
    let label = '运行中';
    let title = '自动流转运行中';
    if (globallyPaused) {
      kind = 'pill--paused';
      label = '已全局急停';
      title = '全局急停已开启：自动流转冻结';
    } else if (isAttachedMode()) {
      kind = 'pill--attached';
      label = '附着模式';
      title = '附着模式：连接既有本机服务';
    }
    pill.className = `status-pill ${kind}`;
    pill.title = title;
    if (text) text.textContent = label;
  }

  function bridgeClientKind(summary, client) {
    if (!summary || typeof summary !== 'object') return 'unknown';
    const byClient = summary.sse_subscribers_by_client;
    if (!byClient || typeof byClient !== 'object'
      || !Object.prototype.hasOwnProperty.call(byClient, client)) {
      return 'unknown';
    }
    const raw = byClient[client];
    if (raw === null || raw === undefined || raw === '') return 'unknown';
    const count = Number(raw);
    if (!Number.isFinite(count)) return 'unknown';
    return count > 0 ? 'online' : 'offline';
  }

  function bridgeBadgeKind(summary) {
    const dsh = bridgeClientKind(summary, 'dsh_bridge');
    const pi = bridgeClientKind(summary, 'pi_bridge');
    const codex = bridgeClientKind(summary, 'codex_bridge');
    const claude = bridgeClientKind(summary, 'claude_bridge');
    const kinds = [dsh, pi, codex, claude];
    if (kinds.includes('online')) return 'online';
    if (kinds.includes('offline')) return 'offline';
    return 'unknown';
  }

  function bridgeBadgeDetail(summary) {
    const dsh = bridgeClientKind(summary, 'dsh_bridge');
    const pi = bridgeClientKind(summary, 'pi_bridge');
    const codex = bridgeClientKind(summary, 'codex_bridge');
    const claude = bridgeClientKind(summary, 'claude_bridge');
    const label = (kind) => (kind === 'online' ? '在线' : kind === 'offline' ? '离线' : '未知');
    return { dsh, pi, codex, claude, text: `DSH ${label(dsh)} · Pi ${label(pi)}` };
  }

  function bridgeEndState(end, summary) {
    const byClient = summary && isObj(summary.sse_subscribers_by_client)
      ? summary.sse_subscribers_by_client
      : null;
    let count = null;
    if (byClient && Object.prototype.hasOwnProperty.call(byClient, end.client)) {
      const raw = byClient[end.client];
      if (raw !== null && raw !== undefined && raw !== '') {
        const num = Number(raw);
        if (Number.isFinite(num)) count = Math.max(0, Math.trunc(num));
      }
    }
    const configured = Boolean(state.deliverySeats
      && Array.isArray(state.deliverySeats.tech_leads)
      && state.deliverySeats.tech_leads.includes(end.seat));
    let kind = 'unknown';
    if (count !== null) {
      if (count > 0) kind = 'online';
      else if (configured) kind = 'offline';
      else kind = 'unconfigured';
    }
    return { count, kind, configured };
  }

  function bridgeEndAriaLabel(end, st) {
    if (st.kind === 'online') return `${end.short} 桥接在线，${st.count} 个连接`;
    if (st.kind === 'offline') return `${end.short} 桥接离线：已配置为交付席，当前 0 个连接`;
    if (st.kind === 'unconfigured') return `${end.short} 未启用为交付席，当前 0 个连接`;
    return `${end.short} 桥接状态未知`;
  }

  function bridgeEndTitle(end, st) {
    return bridgeEndAriaLabel(end, st);
  }

  function renderPanelBridgeCluster() {
    const cluster = $('#panel-bridge-cluster');
    if (!cluster) return;
    const summary = isObj(state.status) ? state.status : null;
    const states = BRIDGE_ENDS.map((end) => ({ end, ...bridgeEndState(end, summary) }));
    const sig = states.map((s) => `${s.end.client}:${s.kind}:${s.count === null ? '' : s.count}`).join('|');
    if (state.panelBridgeSig === sig) return;
    state.panelBridgeSig = sig;
    while (cluster.firstChild) cluster.removeChild(cluster.firstChild);
    for (const st of states) {
      const end = st.end;
      const node = document.createElement('span');
      node.className = `panel-bridge-end panel-bridge-end--${st.kind}`;
      node.dataset.panelBridge = end.client;
      node.dataset.bridgeKind = st.kind;
      node.setAttribute('aria-label', bridgeEndAriaLabel(end, st));
      node.setAttribute('title', bridgeEndTitle(end, st));
      const dot = document.createElement('span');
      dot.className = 'panel-bridge-end-dot';
      dot.setAttribute('aria-hidden', 'true');
      const name = document.createElement('span');
      name.className = 'panel-bridge-end-name';
      name.textContent = end.short;
      const count = document.createElement('span');
      count.className = 'panel-bridge-end-count';
      count.textContent = st.count === null ? '—' : formatNumber(st.count);
      node.append(dot, name, count);
      cluster.appendChild(node);
    }
    cluster.setAttribute('title', states.map((s) => bridgeEndTitle(s.end, s)).join(' · '));
    cluster.setAttribute('aria-label', `四端桥接连接状态：${states.map((s) => bridgeEndAriaLabel(s.end, s)).join('；')}`);
  }

  function renderBridgeBadge() {
    const badge = $('#bridge-badge');
    if (badge) {
      const kind = bridgeBadgeKind(state.status);
      const detail = bridgeBadgeDetail(state.status);
      const label = $('#bridge-badge-label');
      badge.className = `bridge-badge bridge-badge--${kind}`;
      badge.dataset.dshBridge = detail.dsh;
      badge.dataset.piBridge = detail.pi;
      if (label) label.textContent = detail.text;
      const note = $('#bridge-strip-note');
      const byClient = state.status && isObj(state.status.sse_subscribers_by_client)
        ? state.status.sse_subscribers_by_client
        : null;
      const counts = [];
      if (byClient && detail.dsh !== 'unknown') counts.push(`DSH 连接 ${formatNumber(Number(byClient.dsh_bridge))} 个`);
      if (byClient && detail.pi !== 'unknown') counts.push(`Pi 连接 ${formatNumber(Number(byClient.pi_bridge))} 个`);
      const statusText = `DSH 桥接${detail.dsh === 'online' ? '在线' : detail.dsh === 'offline' ? '离线' : '未知'} · Pi 桥接${detail.pi === 'online' ? '在线' : detail.pi === 'offline' ? '离线' : '未知'}`;
      badge.title = kind === 'unknown'
        ? `${statusText}：当前服务端未返回按客户端统计（sse_subscribers_by_client）`
        : `${statusText}${counts.length ? ` · ${counts.join('，')}` : ''}`;
      if (note) {
        note.textContent = kind === 'unknown'
          ? '等待按端统计'
          : `DSH ${byClient && detail.dsh !== 'unknown' ? formatNumber(Number(byClient.dsh_bridge)) : '—'} · Pi ${byClient && detail.pi !== 'unknown' ? formatNumber(Number(byClient.pi_bridge)) : '—'}`;
      }
    }
    renderPanelBridgeCluster();
  }

  function renderGlobalControl() {
    const button = $('#global-control');
    if (!button) return;
    const paused = Boolean(state.status && state.status.globally_paused === true);
    button.classList.toggle('btn--danger', !paused);
    button.classList.toggle('btn--primary', paused);
    button.textContent = paused ? '恢复运行' : '全局急停';
    button.title = state.readOnly
      ? '只读模式：已禁用写操作'
      : (paused ? '恢复全局自动流转（需确认将恢复的需求单）' : '立即冻结全部自动流转（单击即生效）');
    button.disabled = state.globalBusy || state.readOnly;
    if (state.globalBusy) button.setAttribute('aria-busy', 'true');
    else button.removeAttribute('aria-busy');
  }

  function renderFrozenBanner() {
    const banner = $('#frozen-banner');
    const text = $('#frozen-banner-text');
    if (!banner || !text) return;
    const paused = Boolean(state.status && state.status.globally_paused === true);
    if (!paused) {
      banner.hidden = true;
      text.textContent = '';
      return;
    }
    const frozen = getRunningPackages().length;
    text.textContent = state.loadedOnce
      ? `已全局急停：自动流转已冻结（在途 ${formatNumber(frozen)} 个）。恢复运行前不会推进新的工作包。`
      : '已全局急停：自动流转已冻结。恢复运行前不会推进新的工作包。';
    banner.hidden = false;
  }

  function renderReadOnlyBanner() {
    const banner = $('#readonly-banner');
    const text = $('#readonly-banner-text');
    if (!banner || !text) return;
    if (!state.readOnly) {
      banner.hidden = true;
      text.textContent = '';
      return;
    }
    text.textContent = state.readOnlyText || '只读模式：已禁用批复、急停等写操作。';
    banner.hidden = false;
  }

  function renderStaleBanner() {
    const banner = $('#stale-banner');
    const text = $('#stale-banner-text');
    if (!banner || !text) return;
    if (!sse.stale || !state.loadedOnce) {
      banner.hidden = true;
      text.textContent = '';
      return;
    }
    const when = state.lastDataAt ? formatClock(state.lastDataAt) : '--:--';
    text.textContent = `数据可能过期（显示 ${when} 的数据）`;
    banner.hidden = false;
  }

  function renderGlobalError() {
    fillInlineErrorContainer($('#global-error'), GLOBAL_ERROR_KEY);
  }

  function syncReadOnlyControls() {
    if (!state.readOnly) return;
    const selectors = [
      '#global-control',
      '#decisions-list button[data-action="resolve"]',
      '#decisions-list button[data-action="resolve-next"]',
      '#decisions-list textarea[data-role="decision-comment"]',
      '#running-list button[data-action="pkg-control"]',
      '#confirm-dialog button[data-action="confirm-submit"]',
      '#blueprint-dialog button[data-action="blueprint-submit"]',
      '#control-dialog button[data-action="control-confirm"]',
      '[data-action="retry-op"]',
    ];
    for (const node of document.querySelectorAll(selectors.join(','))) {
      if (!(node instanceof HTMLButtonElement || node instanceof HTMLTextAreaElement)) continue;
      node.disabled = true;
      node.title = '只读模式：已禁用写操作';
    }
  }

  function renderSseTooltip() {
    const indicator = $('#sse-indicator');
    if (!indicator) return;
    const summary = isObj(state.status) ? state.status : null;
    const subscribers = summary && summary.sse_subscribers !== undefined && summary.sse_subscribers !== null
      ? toCount(summary.sse_subscribers)
      : null;
    const base = `实时事件流：${sse.label || '连接中'}`;
    indicator.title = subscribers === null ? base : `${base} · SSE 在线订阅 ${formatNumber(subscribers)}`;
  }

  /* ------------------------------------------------------------------ */
  /* 渲染：统计与 Tab                                                    */
  /* ------------------------------------------------------------------ */

  function attentionSnapshot() {
    const running = getRunningPackages();
    const runningIds = new Set();
    for (const pkg of running) {
      const id = requireId(pkg.id);
      if (id !== null) runningIds.add(id);
    }
    let nearKnown = state.sessionsLoaded === true && state.sessionsComplete === true;
    let near = 0;
    if (nearKnown) {
      for (const id of runningIds) {
        const entry = state.sessions instanceof Map ? state.sessions.get(id) : null;
        if (!entry || (entry.error && !entry.preserved)) {
          nearKnown = false;
          break;
        }
        const latest = entry.latest || null;
        const used = latest ? Math.max(0, Number(latest.token_used) || 0) : 0;
        const level = tokenLevel(used);
        if (level === 'warn' || level === 'critical' || level === 'rotate' || entry.shouldRotate === true) near += 1;
      }
    }
    return { near: nearKnown ? near : null, nearKnown };
  }

  function renderSlotCells(loaded, occupied, capacity) {
    const container = $('#stat-slots-cells');
    if (!container) return;
    const cells = container.querySelectorAll('.slot-cell');
    const lit = loaded && capacity > 0 && occupied > 0
      ? Math.max(1, Math.min(4, Math.ceil((Math.min(occupied, capacity) / capacity) * 4)))
      : 0;
    cells.forEach((cell, index) => cell.classList.toggle('is-lit', index < lit));
    container.classList.toggle('is-saturated', loaded && capacity > 0 && occupied >= capacity);
    container.setAttribute('aria-label', loaded
      ? `并发槽位：已占 ${formatNumber(occupied)} / 上限 ${formatNumber(capacity)}`
      : '并发槽位占用，正在读取');
  }

  function renderStats() {
    const loaded = state.loadedOnce;
    const openInitiatives = loaded ? getOpenInitiatives() : [];
    const activeCount = openInitiatives.filter((item) => item.status === 'ACTIVE').length;
    const pausedCount = openInitiatives.filter((item) => item.status === 'PAUSED').length;

    const counts = decisionCounts();
    const human = counts.human;
    const architect = counts.architect;
    const urgent = human !== null && human > 0;
    const hero = $('#stat-hero');
    if (hero) {
      hero.classList.toggle('is-urgent', human !== null && human > 0);
      hero.setAttribute('aria-label', urgent
        ? `待拍板 ${formatNumber(human)} 条需要你处理，点击查看待裁决`
        : (human === null ? '待拍板，正在读取' : `待拍板 ${formatNumber(human)} 条，点击查看待裁决`));
      hero.title = urgent ? '有需要你拍板的事项，点击直达待裁决' : '查看待裁决';
    }
    const decisionsEl = $('#stat-decisions');
    if (decisionsEl) decisionsEl.textContent = human === null ? '—' : formatNumber(human);
    const decisionsNote = $('#stat-decisions-note');
    if (decisionsNote) {
      const noteBase = `等你看 ${human === null ? '—' : formatNumber(human)} · 审阅席在处理 ${architect === null ? '—' : formatNumber(architect)}`;
      decisionsNote.textContent = urgent ? `${noteBase} · 点击查看 →` : noteBase;
      decisionsNote.title = '待主人拍板：需要你一句话决定的裁决单；审阅席处置中：审阅席先在权限内处置的技术事项。';
    }

    const openIds = new Set();
    let capacity = 0;
    for (const initiative of openInitiatives) {
      const id = requireId(initiative.id);
      if (id !== null) openIds.add(id);
      const max = Number(initiative.max_concurrency);
      if (Number.isFinite(max) && max > 0) capacity += Math.trunc(max);
    }
    let occupied = 0;
    let runningCount = 0;
    for (const pkg of state.packages) {
      const initiativeId = requireId(pkg.initiative_id);
      if (initiativeId === null || !openIds.has(initiativeId)) continue;
      if (occupiesDeliverySlot(pkg)) occupied += 1;
      if (activeDelivery(pkg.status)) runningCount += 1;
    }
    const slotsEl = $('#stat-slots');
    if (slotsEl) slotsEl.textContent = loaded ? `${formatNumber(occupied)}/${formatNumber(capacity)}` : '—';
    const slotsNote = $('#stat-slots-note');
    if (slotsNote) slotsNote.textContent = loaded
      ? `正在跑 ${formatNumber(runningCount)} 个 · 最多 ${formatNumber(capacity)} 个`
      : '正在跑 — 个 · 最多 — 个';
    renderSlotCells(loaded, occupied, capacity);

    const openEl = $('#stat-open-initiatives');
    if (openEl) openEl.textContent = loaded ? formatNumber(openInitiatives.length) : '—';
    const openNote = $('#stat-open-initiatives-note');
    if (openNote) openNote.textContent = loaded
      ? `进行中 ${formatNumber(activeCount)} 个 · 已急停 ${formatNumber(pausedCount)} 个`
      : '进行中 — 个 · 已急停 — 个';

    const attention = attentionSnapshot();
    const attentionEl = $('#stat-attention');
    const attentionNote = $('#stat-attention-note');
    if (attentionEl) {
      if (!state.loadedOnce || !attention.nearKnown) attentionEl.textContent = '—';
      else attentionEl.textContent = formatNumber(attention.near);
    }
    if (attentionNote) {
      if (!state.loadedOnce) attentionNote.textContent = '正在读取…';
      else if (!attention.nearKnown) attentionNote.textContent = '临近轮转（Token ≥75%）· Token 水位未取到，显示 —';
      else attentionNote.textContent = '临近轮转（Token ≥75%）';
      attentionNote.title = '需要关注仅统计在途工作包中活跃会话 Token 用量 ≥75% 的临近轮转数量；待拍板另见上方主卡与待裁决页签，不在此重复叠加。';
    }
    renderSseTooltip();
  }

  function renderTabCounts() {
    const countEl = $('#tab-decisions-count');
    const archEl = $('#tab-decisions-architect');
    const button = $('#tab-btn-decisions');
    const counts = decisionCounts();
    const human = counts.human;
    const architect = counts.architect;
    const known = human !== null;
    const hasArchitect = architect !== null && architect > 0;
    if (countEl) countEl.textContent = known ? formatNumber(human) : '…';
    if (archEl) {
      if (known && hasArchitect) {
        archEl.hidden = false;
        archEl.textContent = `审阅席 ${formatNumber(architect)}`;
      } else {
        archEl.hidden = true;
        archEl.textContent = '';
      }
    }
    if (button) {
      button.setAttribute('aria-label', known
        ? `待裁决 ${formatNumber(human)} 条待主人拍板${hasArchitect ? `，审阅席处置中 ${formatNumber(architect)} 条` : ''}`
        : '待裁决，正在读取');
      button.title = known
        ? `待主人拍板 ${formatNumber(human)} 条${hasArchitect ? `、审阅席处置中 ${formatNumber(architect)} 条` : ''}`
        : '正在读取待裁决单';
    }
  }

  function applyTabs() {
    for (const name of TABS) {
      const button = document.getElementById(`tab-btn-${name}`);
      const panel = document.getElementById(`tab-${name}`);
      const selected = name === state.activeTab;
      if (button) {
        button.setAttribute('aria-selected', selected ? 'true' : 'false');
        button.tabIndex = selected ? 0 : -1;
      }
      if (panel) panel.hidden = !selected;
    }
  }

  function switchTab(name, focusTab) {
    if (!TABS.includes(name)) return;
    const changed = state.activeTab !== name;
    state.activeTab = name;
    applyTabs();
    const main = $('#panel-main');
    if (main) main.scrollTop = 0;
    if (focusTab) {
      const button = document.getElementById(`tab-btn-${name}`);
      if (button) button.focus();
    }
    renderAll();
    if (name === 'running' && changed) loadRunningSessions();
  }

  async function loadRunningSessions() {
    if (state.sessionsBusy) return;
    state.sessionsBusy = true;
    try {
      await refreshSessions();
    } catch (error) {
      /* 会话链逐包容错，不影响主数据 */
    } finally {
      state.sessionsBusy = false;
    }
    if (state.activeTab === 'running') {
      renderAll();
    }
  }

  function onTabKeydown(event) {
    const target = event.target instanceof Element ? event.target : null;
    if (!target || !target.closest('[role="tab"]')) return;
    const current = TABS.indexOf(state.activeTab);
    let next = current;
    if (event.key === 'ArrowRight') next = (current + 1) % TABS.length;
    else if (event.key === 'ArrowLeft') next = (current - 1 + TABS.length) % TABS.length;
    else if (event.key === 'Home') next = 0;
    else if (event.key === 'End') next = TABS.length - 1;
    else return;
    event.preventDefault();
    switchTab(TABS[next], true);
  }

  /* ------------------------------------------------------------------ */
  /* 渲染：概览                                                          */
  /* ------------------------------------------------------------------ */

  function renderInitiativesList() {
    const container = $('#initiatives-list');
    const meta = $('#initiatives-meta');
    if (!container) return;

    if (!state.loadedOnce) {
      if (state.initialError) {
        container.innerHTML = emptyHtml('error', '暂时没有数据', '请按顶部横幅提示重试。');
        if (meta) meta.textContent = '—';
      } else {
        container.innerHTML = emptyHtml('loading', '正在读取…', '正在加载未结需求单与工作包进度。');
        if (meta) meta.textContent = '—';
      }
      return;
    }

    const open = getOpenInitiatives();
    if (meta) meta.textContent = `${formatNumber(open.length)} 个未结需求单`;
    if (!open.length) {
      container.innerHTML = emptyHtml('empty', '暂无未结需求单', '所有需求单都已收口或取消；新建需求单后会显示在这里。');
      return;
    }

    const globallyPaused = Boolean(state.status && state.status.globally_paused === true);
    const counts = new Map();
    for (const pkg of state.packages) {
      const initiativeId = requireId(pkg.initiative_id);
      if (initiativeId === null) continue;
      let entry = counts.get(initiativeId);
      if (!entry) {
        entry = { total: 0, done: 0 };
        counts.set(initiativeId, entry);
      }
      entry.total += 1;
      if (pkg.status === 'DONE' || pkg.status === 'CANCELLED') entry.done += 1;
    }

    container.innerHTML = open.map((initiative) => {
      const id = requireId(initiative.id);
      const entry = id !== null ? counts.get(id) : null;
      const total = entry ? entry.total : 0;
      const done = entry ? entry.done : 0;
      const pct = total > 0 ? Math.max(0, Math.min(100, (done / total) * 100)) : 0;
      const pctText = total > 0 ? `${Math.round(pct)}%` : '0%';
      const rawId = initiative.id ?? '';
      const code = hasText(initiative.code) ? initiative.code : `#${String(rawId)}`;
      const title = hasText(initiative.title) ? initiative.title : '未命名需求单';
      const href = id !== null ? `/?initiative=${encodeURIComponent(String(id))}` : '/';
      return `<a class="init-card" href="${esc(href)}" data-action="open-initiative-main" data-initiative-id="${esc(rawId)}" aria-label="打开需求单 ${esc(code)} 的主看板" title="打开主看板并定位到该需求单">
        <div class="init-top">
          <span class="init-code">${esc(code)}</span>
          ${initiativeStatusBadge(initiative.status, globallyPaused)}
          <span class="init-open-hint" aria-hidden="true">主看板 ↗</span>
        </div>
        <h3 class="init-title">${esc(title)}</h3>
        <div class="init-progress">
          <div class="meter" role="progressbar" aria-label="需求单 ${esc(code)} 完成度" aria-valuemin="0" aria-valuemax="${total}" aria-valuenow="${done}"><span style="width:${pct.toFixed(2)}%"></span></div>
          <span class="init-progress-text">已收口 ${formatNumber(done)} / ${formatNumber(total)} · ${esc(pctText)}</span>
        </div>
      </a>`;
    }).join('');
  }

  /* ------------------------------------------------------------------ */
  /* 渲染：待裁决单                                                      */
  /* ------------------------------------------------------------------ */

  function normalizeOptionEffects(value) {
    const effects = [];
    if (!value) return effects;
    if (typeof value === 'string') {
      if (value.trim()) effects.push({ option: '', effect: value.trim() });
      return effects;
    }
    if (Array.isArray(value)) {
      for (const item of value) {
        if (typeof item === 'string' && item.trim()) {
          effects.push({ option: '', effect: item.trim() });
        } else if (isObj(item)) {
          const option = hasText(item.option) ? item.option : (hasText(item.label) ? item.label : (hasText(item.name) ? item.name : ''));
          const effect = hasText(item.effect)
            ? item.effect
            : (hasText(item.consequence) ? item.consequence : (hasText(item.description) ? item.description : (hasText(item.detail) ? item.detail : '')));
          if (option || effect) effects.push({ option: option.trim(), effect: effect.trim() });
        }
      }
      return effects;
    }
    if (isObj(value)) {
      for (const [option, effect] of Object.entries(value)) {
        if (hasText(effect)) effects.push({ option: String(option), effect });
        else if (effect !== null && effect !== undefined) {
          effects.push({ option: String(option), effect: isObj(effect) ? JSON.stringify(effect) : String(effect) });
        }
      }
    }
    return effects;
  }

  function renderPanelOptions(decision, brief) {
    const options = Array.isArray(decision.options)
      ? decision.options.filter((item) => typeof item === 'string' && item.trim() !== '')
      : [];
    const effects = normalizeOptionEffects(brief && brief.option_effects);
    if (!options.length && !effects.length) return '';
    const label = effects.length ? '选项后果说明' : '备选方案';
    const used = new Set();
    const rows = [];
    for (const option of options) {
      const matched = effects.find((item) => item.option === option || item.option === option.trim());
      if (matched) used.add(matched);
      const effect = matched && hasText(matched.effect) ? `<span class="dec-option-effect">后果：${esc(matched.effect)}</span>` : '';
      rows.push(`<li><span class="dec-option-label">${esc(option)}</span>${effect}</li>`);
    }
    for (const item of effects) {
      if (used.has(item)) continue;
      if (!item.option && !item.effect) continue;
      const option = item.option ? `<span class="dec-option-label">${esc(item.option)}</span>` : '';
      const effect = item.effect ? `<span class="dec-option-effect">${item.option ? `后果：${esc(item.effect)}` : esc(item.effect)}</span>` : '';
      rows.push(`<li>${option}${effect}</li>`);
    }
    return `<div class="dec-extra-body"><span class="field-label">${esc(label)}</span><ol class="dec-options">${rows.join('')}</ol></div>`;
  }

  function packageLabelOf(decision) {
    const pkgId = requireId(decision.work_package_id);
    const pkg = pkgId !== null ? state.packageMap.get(pkgId) : null;
    if (!pkg) return pkgId !== null ? `工作包 #${pkgId}` : `工作包 #${String(decision.work_package_id ?? '?')}`;
    const code = hasText(pkg.code) ? pkg.code : `#${pkgId}`;
    return hasText(pkg.title) ? `${code} · ${pkg.title}` : code;
  }

  function shortcutForAction(action) {
    return Object.prototype.hasOwnProperty.call(ACTION_SHORTCUTS, action) ? ACTION_SHORTCUTS[action] : '';
  }

  // 每张裁决卡只挑一个主行动：推荐动作优先，其次按固定顺序取非危险、非批示动作。
  function pickPrimaryAction(actions, recommendedAction) {
    if (recommendedAction && recommendedAction !== 'CANCEL_WORK_PACKAGE' && recommendedAction !== 'DIRECTIVE') return recommendedAction;
    return PRIMARY_ACTION_ORDER.find((action) => actions.includes(action)) || null;
  }

  function renderDecisionCard(decision, group) {
    const key = decisionKey(decision.id);
    const rawId = decision.id ?? '';
    const idAttr = esc(rawId);
    const kindRaw = String(decision.kind ?? '');
    const knownKind = Object.prototype.hasOwnProperty.call(DECISION_KIND_LABELS, kindRaw);
    const kindLabel = DECISION_KIND_LABELS[kindRaw] || '未知红线';
    const tier = decisionTier(decision);
    const brief = decisionBrief(decision);
    const takeover = tier === 'ARCHITECT' && state.ownerTakeover.has(key);

    const pkgId = requireId(decision.work_package_id);
    const pkg = pkgId !== null ? state.packageMap.get(pkgId) : null;
    const pkgTitle = pkg && hasText(pkg.title) ? pkg.title : null;
    const pkgCode = pkg && hasText(pkg.code) ? pkg.code : null;
    const code = hasText(decision.code) ? decision.code : (pkgCode || `#${String(rawId)}`);

    const pkgLine = pkg
      ? `<span class="dec-pkg-label">关联工作包</span><span class="dec-pkg-code mono" title="工作包 #${esc(pkgId)}">${esc(pkgCode || `#${pkgId}`)}</span>${pkgTitle ? `<span class="dec-pkg-title">${esc(pkgTitle)}</span>` : ''}`
      : `<span class="dec-pkg-label">关联工作包</span><span class="dec-pkg-code mono">${esc(pkgId !== null ? `#${pkgId}` : `#${String(decision.work_package_id ?? '?')}`)}</span><span class="dec-pkg-title">未找到对应工作包</span>`;

    const backgroundRaw = typeof decision.background === 'string' ? decision.background : '';
    const expanded = state.expandedDecisions.has(key);
    const collapsible = hasText(backgroundRaw) && (backgroundRaw.length > 80 || backgroundRaw.includes('\n'));
    const safeBgId = `dec-bg-${String(rawId).replace(/[^a-zA-Z0-9_-]/g, '_') || 'x'}`;

    const adviceLabel = adviceLabelFor(decision);
    const advice = hasText(decision.architect_advice) ? decision.architect_advice : '';

    let briefHtml = '';
    if (brief) {
      const parts = [];
      if (hasText(brief.why_human)) parts.push(`<p class="dec-brief-why"><strong>为什么需要你拍板：</strong>${esc(brief.why_human)}</p>`);
      if (hasText(brief.summary)) parts.push(`<p><strong>发生了什么：</strong>${esc(brief.summary)}</p>`);
      if (hasText(brief.impact)) parts.push(`<p><strong>影响范围：</strong>${esc(brief.impact)}</p>`);
      if (parts.length) briefHtml = `<div class="dec-brief">${parts.join('')}</div>`;
    }
    let bgHtml = '';
    if (!briefHtml && hasText(backgroundRaw)) {
      bgHtml = `<div class="dec-bg-block">
        <span class="field-label">阻塞背景</span>
        <p class="dec-bg${expanded ? ' is-expanded' : ''}" id="${safeBgId}" title="${esc(backgroundRaw)}">${esc(backgroundRaw)}</p>
        ${collapsible ? `<button type="button" class="link-btn" data-action="toggle-bg" data-decision-id="${idAttr}" aria-expanded="${expanded ? 'true' : 'false'}" aria-controls="${safeBgId}">${expanded ? '收起' : '展开全文'}</button>` : ''}
      </div>`;
    }

    const optionsHtml = renderPanelOptions(decision, brief);
    const adviceHtml = advice
      ? `<div class="dec-extra-body"><p><strong>${esc(adviceLabel)}：</strong>${esc(advice)}</p></div>`
      : '';
    const extraHtml = optionsHtml || adviceHtml
      ? `<div class="dec-extra dec-static">${optionsHtml}${adviceHtml}</div>`
      : '';

    const rawEvidence = hasText(decision.raw_evidence)
      ? `<details class="dec-extra dec-raw"><summary>原始证据</summary><pre class="dec-pre">${esc(decision.raw_evidence)}</pre></details>`
      : '';

    const actions = Array.isArray(DECISION_ACTIONS[kindRaw]) ? DECISION_ACTIONS[kindRaw] : [];
    const busy = state.busyDecisions.has(key);
    const writeDisabled = busy || state.readOnly;
    const recommendedAction = typeof decision.recommended_action === 'string' && actions.includes(decision.recommended_action)
      ? decision.recommended_action
      : null;
    const primaryAction = pickPrimaryAction(actions, recommendedAction);

    const tierBadge = tier === 'HUMAN'
      ? `<span class="tier-badge tier-badge--human" title="待主人拍板：需要你一句话决定">待主人拍板</span>`
      : `<span class="tier-badge tier-badge--architect" title="审阅席处置中：审阅席先在权限内处置">审阅席处置中</span>`;

    let footerHtml = '';
    if (tier === 'ARCHITECT' && !takeover) {
      footerHtml = `<p class="dec-note">该事项由审阅席优先处置，通常无需主人介入；如审阅席未及时处理，可由主人直接接管裁决。</p>
        <div class="dec-actions dec-actions--secondary"><button type="button" class="btn btn--sm btn--warn-ghost" data-action="takeover" data-decision-id="${idAttr}" aria-expanded="false">由主人接管裁决</button></div>`;
    } else {
      const draft = state.draftComments.has(key) ? state.draftComments.get(key) : '';
      const meta = state.draftMeta.get(key);
      const restored = meta && meta.restored && state.draftRestored.has(key);
      const draftNote = restored
        ? `<span class="draft-note" data-role="draft-note">已恢复 ${esc(formatClock(meta.updatedAt))} 保存的批注草稿（未提交）</span>`
        : '';
      const invalid = state.invalidDecisionKeys.has(key);
      const textarea = `<textarea class="dec-comment${invalid ? ' is-invalid' : ''}" data-role="decision-comment" data-decision-id="${idAttr}" rows="2" placeholder="批注（可选；指令批示必填）" aria-label="批注（裁决单 ${esc(code)}）"${writeDisabled ? ' disabled' : ''}>${esc(draft)}</textarea>`;

      const disabledTitle = state.readOnly ? '只读模式：已禁用写操作' : '正在提交，请稍候';

      // 单一推荐主按钮：把最该做的动作放大成药丸式主动作，下面紧跟一行后果说明。
      let primaryButtonHtml = '<p class="dec-note">未知裁决类型，暂无法在面板批复。</p>';
      if (primaryAction) {
        const primaryLabel = ACTION_LABELS[primaryAction] || primaryAction;
        const primaryShortcut = shortcutForAction(primaryAction);
        const primaryAttrs = ['data-recommended="true"'];
        if (primaryShortcut) primaryAttrs.push(`aria-keyshortcuts="${primaryShortcut}"`);
        if (writeDisabled) {
          primaryAttrs.push('disabled');
          primaryAttrs.push(`title="${disabledTitle}"`);
        } else if (primaryShortcut) {
          primaryAttrs.push(`title="快捷键 ${primaryShortcut}"`);
        }
        const consequence = ACTION_CONSEQUENCES[primaryAction] || '提交后该裁决单随之关闭。';
        primaryButtonHtml = `<div class="dec-primary-action">
          <button type="button" class="btn btn--sm btn--primary is-recommended" data-action="resolve" data-decision-id="${idAttr}" data-resolution="${esc(primaryAction)}" ${primaryAttrs.join(' ')}>${esc(primaryLabel)} <span class="recommended-tag">推荐</span></button>
          <p class="dec-consequence">后果：${esc(consequence)}</p>
        </div>`;
      }

      // 次级动作行：指令批示固定降级为描边按钮，其余备选动作与「同意并下一条」收进同一行。
      const secondaryButtons = [];
      for (const action of actions) {
        if (action === primaryAction || action === 'CANCEL_WORK_PACKAGE') continue;
        const label = ACTION_LABELS[action] || action;
        const shortcut = shortcutForAction(action);
        const attrs = [];
        if (shortcut) attrs.push(`aria-keyshortcuts="${shortcut}"`);
        if (writeDisabled) {
          attrs.push('disabled');
          attrs.push(`title="${disabledTitle}"`);
        } else if (action === 'DIRECTIVE') {
          attrs.push('title="快捷键 D（需先填写批注）"');
        } else if (shortcut) {
          attrs.push(`title="快捷键 ${shortcut}"`);
        }
        secondaryButtons.push(`<button type="button" class="btn btn--sm" data-action="resolve" data-decision-id="${idAttr}" data-resolution="${esc(action)}"${attrs.length ? ` ${attrs.join(' ')}` : ''}>${esc(label)}</button>`);
      }
      if (actions.includes('ACCEPT_ADVICE')) {
        const attrs = writeDisabled ? ` disabled title="${disabledTitle}"` : '';
        secondaryButtons.push(`<button type="button" class="link-btn dec-next-link" data-action="resolve-next" data-decision-id="${idAttr}" data-resolution="ACCEPT_ADVICE"${attrs}>同意并下一条 →</button>`);
      }
      if (takeover) {
        secondaryButtons.push(`<button type="button" class="btn btn--sm" data-action="takeover" data-decision-id="${idAttr}" aria-expanded="true">交还审阅席</button>`);
      }
      const secondaryHtml = secondaryButtons.length
        ? `<div class="dec-actions dec-actions--secondary" role="group" aria-label="其他动作">${secondaryButtons.join('')}</div>`
        : '';

      // 不可逆动作隔到卡片底部危险区，与日常动作分开。
      let dangerHtml = '';
      if (actions.includes('CANCEL_WORK_PACKAGE')) {
        const attrs = ['aria-keyshortcuts="C"'];
        if (writeDisabled) {
          attrs.push('disabled');
          attrs.push(`title="${disabledTitle}"`);
        } else {
          attrs.push('title="快捷键 C（会先二次确认）"');
        }
        dangerHtml = `<div class="dec-danger-zone" data-role="danger-zone">
          <div class="dec-danger-copy">
            <span class="dec-danger-label">不可逆操作</span>
            <span class="dec-danger-hint">取消后工作包不能通过正常流转恢复，并关闭该裁决单。</span>
          </div>
          <button type="button" class="btn btn--sm btn--danger-ghost" data-action="resolve" data-decision-id="${idAttr}" data-resolution="CANCEL_WORK_PACKAGE" ${attrs.join(' ')}>取消工作包</button>
        </div>`;
      }
      const takeoverNote = takeover
        ? '<p class="dec-note dec-note--takeover">已切换为主人接管：批复会以主人身份提交并写入裁决记录。</p>'
        : '';
      const errorHtml = inlineErrorHtml(decisionErrorKey(key));
      footerHtml = `${takeoverNote}
        ${textarea}
        ${draftNote}
        ${errorHtml}
        ${primaryButtonHtml}
        ${secondaryHtml}
        ${dangerHtml}`;
    }

    return `<article class="decision-card${knownKind ? ` kind-${kindRaw.toLowerCase()}` : ''}${tier === 'ARCHITECT' ? ' decision-card--architect' : ' decision-card--human'}" data-decision-id="${idAttr}" data-owner-tier="${tier}" tabindex="-1" role="group" aria-label="裁决单 ${esc(code)}">
      <div class="dec-head">
        ${tierBadge}
        <span class="dec-code" title="裁决单编号">${esc(code)}</span>
        <span class="dec-id" title="裁决单 #${esc(rawId)}">#${esc(rawId)}</span>
      </div>
      <h3 class="dec-title" title="裁决类型：${esc(kindLabel)}"><span class="kind-dot" aria-hidden="true"></span>${esc(kindLabel)}</h3>
      <div class="dec-pkg">${pkgLine}</div>
      <button type="button" class="link-btn dec-main-link" data-action="open-decision-main" data-decision-id="${idAttr}" title="在主窗口定位并展开该裁决单">在主窗口查看裁决 →</button>
      ${briefHtml}
      ${bgHtml}
      ${extraHtml}
      ${rawEvidence}
      ${footerHtml}
    </article>`;
  }

  function decisionSignature(decision, group) {
    const key = decisionKey(decision.id);
    const pkgId = requireId(decision.work_package_id);
    const pkg = pkgId !== null ? state.packageMap.get(pkgId) : null;
    const errorEntry = state.inlineErrors.get(decisionErrorKey(key));
    const meta = state.draftMeta.get(key);
    return JSON.stringify({
      id: decision.id,
      code: decision.code,
      kind: decision.kind,
      status: decision.status,
      owner_tier: decision.owner_tier,
      recommended_action: decision.recommended_action,
      background: decision.background,
      options: decision.options,
      architect_advice: decision.architect_advice,
      human_brief: decision.human_brief,
      raw_evidence: decision.raw_evidence,
      work_package_id: decision.work_package_id,
      group,
      pkgCode: pkg ? pkg.code : null,
      pkgTitle: pkg ? pkg.title : null,
      takeover: state.ownerTakeover.has(key),
      busy: state.busyDecisions.has(key),
      expanded: state.expandedDecisions.has(key),
      invalid: state.invalidDecisionKeys.has(key),
      draft: state.draftComments.get(key) || '',
      draftRestored: Boolean(meta && meta.restored && state.draftRestored.has(key)),
      draftSavedAt: meta ? meta.updatedAt : null,
      readOnly: state.readOnly,
      error: errorEntry ? errorEntry.message : '',
      retry: state.retryOps.has(decisionErrorKey(key)),
    });
  }

  function applyCardOpenState(card, decision) {
    const details = card.querySelector('details.dec-raw');
    if (!details) return;
    const key = decisionKey(decision.id);
    if (state.rawEvidenceOpen.has(key)) details.setAttribute('open', '');
    else details.removeAttribute('open');
  }

  function renderDecisionNotices() {
    const container = $('#decision-notices');
    if (!container) return;
    if (!state.draftNotices.length) {
      container.hidden = true;
      container.textContent = '';
      return;
    }
    container.hidden = false;
    container.innerHTML = state.draftNotices.map((notice) => `<div class="dec-notice"><span class="dec-notice-text">${esc(notice.text)}</span><button type="button" class="btn btn--xs" data-action="dismiss-draft-notice" data-notice-id="${esc(notice.id)}">知道了</button></div>`).join('');
  }

  function filteredDecisionGroups() {
    const { human, architect } = splitDecisions();
    const { tier, kind } = state.decisionFilters;
    const matchesKind = (decision) => kind === 'all' || String(decision.kind ?? '') === kind;
    const humanVisible = (tier === 'all' || tier === 'human') ? human.filter(matchesKind) : [];
    const architectVisible = (tier === 'all' || tier === 'architect') ? architect.filter(matchesKind) : [];
    return {
      human: humanVisible,
      architect: architectVisible,
      totalHuman: human.length,
      totalArchitect: architect.length,
    };
  }

  function decisionSkeletonHtml() {
    return `<section class="dec-group dec-group--human" data-dec-group="human" aria-label="待主人拍板" hidden>
        <header class="dec-group-head">
          <span class="tier-badge tier-badge--human" title="待主人拍板：需要你一句话决定">待主人拍板</span>
          <span class="dec-group-count" data-role="human-count">0</span>
          <span class="dec-group-hint">需要你拍板或放行的事项</span>
        </header>
        <div class="dec-group-cards" data-dec-cards="human"></div>
      </section>
      <p class="dec-empty-line" data-role="human-empty" hidden></p>
      <section class="dec-group dec-group--architect" data-dec-group="architect" aria-label="审阅席处置中" hidden>
        <button type="button" class="dec-group-toggle" data-action="toggle-architect-group" aria-expanded="false" aria-controls="architect-decisions">
          <span class="dec-group-caret" aria-hidden="true">${ICONS.chevronDown}</span>
          <span class="tier-badge tier-badge--architect" title="审阅席处置中：审阅席先在权限内处置">审阅席处置中</span>
          <span class="dec-group-count" data-role="architect-count">0</span>
          <span class="dec-group-hint">审阅席先在权限内处置，通常无需主人介入</span>
          <span class="dec-group-toggle-label" data-role="architect-toggle-label">展开</span>
        </button>
        <div id="architect-decisions" class="dec-group-cards" data-dec-cards="architect" hidden></div>
      </section>
      <p class="dec-empty-line" data-role="architect-empty" hidden></p>
      <p class="dec-empty-line" data-role="all-empty" hidden>待裁决收件箱为空，无需主人介入。</p>`;
  }

  function updateDecisionSkeleton(list, human, architect) {
    const humanGroup = list.querySelector('[data-dec-group="human"]');
    const architectGroup = list.querySelector('[data-dec-group="architect"]');
    if (!humanGroup || !architectGroup) return;
    const humanEmpty = list.querySelector('[data-role="human-empty"]');
    const architectEmpty = list.querySelector('[data-role="architect-empty"]');
    const allEmpty = list.querySelector('[data-role="all-empty"]');
    const humanCount = humanGroup.querySelector('[data-role="human-count"]');
    const architectCount = architectGroup.querySelector('[data-role="architect-count"]');
    const toggle = architectGroup.querySelector('[data-action="toggle-architect-group"]');
    const toggleLabel = architectGroup.querySelector('[data-role="architect-toggle-label"]');
    const architectCards = architectGroup.querySelector('[data-dec-cards="architect"]');
    const filtered = state.decisionFilters.tier !== 'all' || state.decisionFilters.kind !== 'all';
    const showHuman = human.length > 0;
    const showArchitect = architect.length > 0;
    humanGroup.hidden = !showHuman;
    architectGroup.hidden = !showArchitect;
    if (humanCount) humanCount.textContent = formatNumber(human.length);
    if (architectCount) architectCount.textContent = formatNumber(architect.length);
    const architectExpanded = showArchitect && (state.architectExpanded || state.decisionFilters.tier === 'architect');
    if (toggle) toggle.setAttribute('aria-expanded', architectExpanded ? 'true' : 'false');
    if (toggleLabel) toggleLabel.textContent = architectExpanded ? '收起' : '展开';
    if (architectCards) architectCards.hidden = !architectExpanded;
    architectGroup.classList.toggle('is-expanded', architectExpanded);

    if (!showHuman && !showArchitect) {
      if (allEmpty) {
        allEmpty.hidden = false;
        allEmpty.textContent = filtered ? '没有符合筛选条件的裁决单。' : '待裁决收件箱为空，无需主人介入。';
      }
      if (humanEmpty) humanEmpty.hidden = true;
      if (architectEmpty) architectEmpty.hidden = true;
      return;
    }
    if (allEmpty) allEmpty.hidden = true;
    if (humanEmpty) {
      humanEmpty.hidden = showHuman;
      if (!showHuman) {
        humanEmpty.textContent = filtered
          ? '没有符合筛选条件、需要你拍板的事项。'
          : (showArchitect ? '当前没有需要你拍板的事项；审阅席正在处理技术事项。' : '当前没有需要你拍板的事项。');
      }
    }
    if (architectEmpty) {
      architectEmpty.hidden = showArchitect;
      if (!showArchitect) {
        architectEmpty.textContent = filtered
          ? '没有符合筛选条件的审阅席事项。'
          : '审阅席当前没有待处置的技术事项。';
      }
    }
  }

  function captureFocusSnapshot() {
    const active = document.activeElement;
    if (!(active instanceof HTMLElement)) return null;
    const card = active.closest ? active.closest('.decision-card') : null;
    if (!card || !(card instanceof HTMLElement)) return null;
    const snap = {
      cardKey: decisionKey(card.dataset.decisionId),
      role: active.dataset ? (active.dataset.role || '') : '',
      action: active.dataset ? (active.dataset.action || '') : '',
      resolution: active.dataset ? (active.dataset.resolution || '') : '',
      selectionStart: null,
      selectionEnd: null,
    };
    if (active instanceof HTMLTextAreaElement) {
      snap.selectionStart = active.selectionStart;
      snap.selectionEnd = active.selectionEnd;
    }
    return snap;
  }

  function findDecisionCardByKey(key) {
    const cards = document.querySelectorAll('#decisions-list .decision-card');
    for (const card of cards) {
      if (card instanceof HTMLElement && decisionKey(card.dataset.decisionId) === key) return card;
    }
    return null;
  }

  function restoreFocusSnapshot(snap) {
    if (!snap) return;
    const active = document.activeElement;
    if (active && active !== document.body && active.closest && active.closest('.decision-card')) return;
    const card = findDecisionCardByKey(snap.cardKey);
    if (!card) return;
    let target = null;
    if (snap.role === 'decision-comment') {
      target = card.querySelector('[data-role="decision-comment"]');
    } else if (snap.action) {
      let selector = `[data-action="${snap.action}"]`;
      if (snap.resolution) selector += `[data-resolution="${snap.resolution}"]`;
      target = card.querySelector(selector);
    }
    if (!target) target = card.querySelector('button:not(:disabled), textarea:not(:disabled)') || card;
    if (target instanceof HTMLElement) {
      target.focus({ preventScroll: true });
      if (target instanceof HTMLTextAreaElement && typeof snap.selectionStart === 'number') {
        try {
          target.setSelectionRange(snap.selectionStart, snap.selectionEnd);
        } catch (error) {
          /* ignore */
        }
      }
    }
  }

  function createDecisionCardNode(decision, group, sig) {
    const template = document.createElement('template');
    template.innerHTML = renderDecisionCard(decision, group).trim();
    const node = template.content.firstElementChild;
    if (node instanceof HTMLElement) {
      node.dataset.renderSig = sig;
      applyCardOpenState(node, decision);
      if (state.activeDecisionKey === decisionKey(decision.id)) node.classList.add('is-active');
    }
    return node;
  }

  function reconcileDecisionCards(container, decisions, group, forceKeys) {
    if (!container) return;
    const existing = new Map();
    for (const node of Array.from(container.children)) {
      if (!(node instanceof HTMLElement) || !node.classList.contains('decision-card')) continue;
      existing.set(decisionKey(node.dataset.decisionId), node);
    }
    const desiredKeys = new Set(decisions.map((decision) => decisionKey(decision.id)));
    for (const [key, node] of Array.from(existing.entries())) {
      if (desiredKeys.has(key)) continue;
      node.remove();
      existing.delete(key);
      if (state.activeDecisionKey === key) state.activeDecisionKey = null;
    }
    const ordered = [];
    for (const decision of decisions) {
      const key = decisionKey(decision.id);
      const sig = decisionSignature(decision, group);
      let card = existing.get(key) || null;
      const focusedInside = card ? card.contains(document.activeElement) : false;
      if (card && card.dataset.renderSig === sig) {
        // 按 decision key 比对签名：数据未变时沿用原 DOM，不触发任何重绘。
      } else if (card && focusedInside && !forceKeys.has(key)) {
        // 聚焦中的裁决卡跳过重绘，避免打断输入；失焦后的下一次渲染再追上数据。
      } else {
        const node = createDecisionCardNode(decision, group, sig);
        if (!(node instanceof HTMLElement)) continue;
        if (card) card.replaceWith(node);
        existing.set(key, node);
        card = node;
      }
      if (card) ordered.push(card);
    }
    let cursor = container.firstElementChild;
    for (const node of ordered) {
      if (node === cursor) {
        cursor = cursor.nextElementSibling;
        continue;
      }
      container.insertBefore(node, cursor || null);
    }
    for (const [key, node] of Array.from(existing.entries())) {
      if (!desiredKeys.has(key) && node.parentNode === container) node.remove();
    }
  }

  function renderDecisions(options = {}) {
    const list = $('#decisions-list');
    const meta = $('#decisions-meta');
    const filtersEl = $('.dec-filters');
    if (!list) return;
    const tierSelect = $('#dec-filter-tier');
    const kindSelect = $('#dec-filter-kind');
    if (tierSelect instanceof HTMLSelectElement) tierSelect.value = state.decisionFilters.tier;
    if (kindSelect instanceof HTMLSelectElement) kindSelect.value = state.decisionFilters.kind;

    if (!state.loadedOnce) {
      if (filtersEl) filtersEl.hidden = true;
      if (state.initialError) {
        list.innerHTML = emptyHtml('error', '暂时没有数据', '请按顶部横幅提示重试。');
        if (meta) meta.textContent = '—';
      } else {
        list.innerHTML = emptyHtml('loading', '正在读取…', '正在加载裁决收件箱。');
        if (meta) meta.textContent = '—';
      }
      return;
    }

    const snap = captureFocusSnapshot();
    const { human, architect, totalHuman, totalArchitect } = filteredDecisionGroups();
    const filtered = state.decisionFilters.tier !== 'all' || state.decisionFilters.kind !== 'all';
    // F7：裁决总数 ≤1 且未启用筛选时，筛选条没有存在意义，自动收起给卡片让位。
    if (filtersEl) filtersEl.hidden = (totalHuman + totalArchitect) <= 1 && !filtered;
    if (meta) {
      meta.textContent = filtered
        ? `筛选中 ${formatNumber(human.length + architect.length)} 张 · 共 ${formatNumber(totalHuman + totalArchitect)} 张`
        : `待主人拍板 ${formatNumber(totalHuman)} 张 · 审阅席处置中 ${formatNumber(totalArchitect)} 张`;
    }
    renderDecisionNotices();
    if (!list.querySelector('[data-dec-group="human"]')) {
      list.innerHTML = decisionSkeletonHtml();
    }
    updateDecisionSkeleton(list, human, architect);
    const forceKeys = new Set((Array.isArray(options.forceKeys) ? options.forceKeys : []).map((value) => decisionKey(value)));
    const humanContainer = list.querySelector('[data-dec-cards="human"]');
    const architectContainer = list.querySelector('[data-dec-cards="architect"]');
    reconcileDecisionCards(humanContainer, human, 'human', forceKeys);
    if (architectContainer && !architectContainer.hidden) {
      reconcileDecisionCards(architectContainer, architect, 'architect', forceKeys);
    }
    restoreFocusSnapshot(snap);
  }

  /* ------------------------------------------------------------------ */
  /* 渲染：在途工作包                                                    */
  /* ------------------------------------------------------------------ */

  function renderRunningCard(pkg) {
    const id = requireId(pkg.id);
    const rawId = pkg.id ?? '';
    const idAttr = esc(rawId);
    const code = hasText(pkg.code) ? pkg.code : `WP #${String(rawId)}`;
    const title = hasText(pkg.title) ? pkg.title : '未命名工作包';

    const initiativeId = requireId(pkg.initiative_id);
    const initiative = initiativeId !== null ? state.initiativeMap.get(initiativeId) : null;
    const initiativeLabel = initiative && hasText(initiative.code)
      ? initiative.code
      : initiativeId !== null
        ? `需求单 #${initiativeId}`
        : `需求单 #${String(pkg.initiative_id ?? '?')}`;

    const rawStatus = String(pkg.status ?? '');
    const isPaused = rawStatus === 'PAUSED';
    const busy = id !== null && state.busyPackages.has(id);
    const writeDisabled = busy || state.readOnly || id === null;
    const badgeCls = ['badge', wpStatusClass(rawStatus)].filter(Boolean).join(' ');
    const pausedFromRaw = String(pkg.paused_from ?? '');
    const pauseSource = isPaused && hasText(STATUS_LABELS[pausedFromRaw])
      ? `<span class="wp-substate" title="暂停前状态码：${esc(pausedFromRaw)}">暂停自「${esc(STATUS_LABELS[pausedFromRaw])}」</span>`
      : '';

    let sessionHtml = '';
    let rotateWarning = false;

    if (id === null) {
      sessionHtml = '<div class="wp-session wp-session--empty wp-session--error">工作包标识无效，无法读取会话链。</div>';
    } else {
      const entry = state.sessions.get(id);
      if (!entry) {
        sessionHtml = '<div class="wp-session wp-session--empty">正在读取会话链…</div>';
      } else if (!entry.latest) {
        if (entry.error && !entry.preserved) {
          sessionHtml = `<div class="wp-session wp-session--empty wp-session--error">会话链读取失败：${esc(entry.error)}</div>`;
        } else {
          sessionHtml = '<div class="wp-session wp-session--empty">暂无活跃会话</div>';
          if (entry.error && entry.preserved) {
            sessionHtml += `<div class="session-note" title="${esc(entry.error)}">会话链刷新失败，显示上次数据</div>`;
          }
        }
      } else {
        const session = entry.latest;
        const used = Math.max(0, Number(session.token_used) || 0);
        const level = tokenLevel(used);
        const overToken = level === 'rotate';
        const shouldRotateFlag = entry.shouldRotate === true;
        const needRotate = overToken || shouldRotateFlag;
        rotateWarning = needRotate;

        const rawPct = TOKEN_THRESHOLD > 0 ? (used / TOKEN_THRESHOLD) * 100 : 0;
        const barPct = Math.max(0, Math.min(100, rawPct));
        const pctText = rawPct >= 100
          ? '100%+'
          : `${rawPct > 0 && rawPct < 10 ? rawPct.toFixed(1) : rawPct.toFixed(0)}%`;

        const reasons = [];
        if (overToken) reasons.push(`Token 用量 ${formatNumber(used)} 已达阈值 ${formatNumber(TOKEN_THRESHOLD)}`);
        if (shouldRotateFlag) reasons.push('后端会话链标记应轮转（should_rotate）');
        const reasonTitle = reasons.join('；');

        const seq = Number(session.seq);
        const seqPart = Number.isFinite(seq) ? ` · 第 ${esc(String(Math.trunc(seq)))} 任` : '';
        const seatRaw = String(session.seat ?? '');
        const seatLabel = SEAT_LABELS[seatRaw] || '';
        let levelBadge = '';
        if (needRotate) {
          levelBadge = `<span class="rotate-warn" title="${esc(reasonTitle)}">${ICONS.warning}<span>应轮转</span></span>`;
        } else if (level === 'critical') {
          levelBadge = '<span class="token-badge token-badge--critical">即将轮转</span>';
        } else if (level === 'warn') {
          levelBadge = '<span class="token-badge token-badge--warn">临近轮转</span>';
        }
        const meterTone = needRotate ? ' is-rotate' : (level === 'normal' ? '' : ` is-${level}`);
        const harnessText = hasText(session.harness) ? session.harness : '';
        const staleNote = entry.error
          ? `<div class="session-note" title="${esc(entry.error)}">会话链刷新失败，显示上次数据</div>`
          : '';

        sessionHtml = `<div class="wp-session">
          <div class="session-top">
            <span class="session-tag">最新活跃会话${seqPart}</span>
            ${seatLabel ? `<span class="session-seat">${esc(seatLabel)}</span>` : ''}
            ${levelBadge}
          </div>
          ${staleNote}
          <div class="token-row">
            <span class="field-label">上下文水位</span>
            <span class="token-num"><strong>${formatNumber(used)}</strong> / ${formatNumber(TOKEN_THRESHOLD)}<span class="token-pct">${esc(pctText)}</span></span>
          </div>
          <div class="meter meter--token${meterTone}" role="progressbar" aria-label="活跃会话 Token 用量" aria-valuemin="0" aria-valuemax="${TOKEN_THRESHOLD}" aria-valuenow="${Math.min(Math.trunc(used), TOKEN_THRESHOLD)}">
            <span style="width:${barPct.toFixed(2)}%"></span>
          </div>
          ${harnessText ? `<div class="token-foot" title="${esc(harnessText)}">执行端：${esc(harnessText)}</div>` : ''}
        </div>`;
      }
    }

    const controlLabel = isPaused ? '恢复' : '暂停';
    const controlIcon = isPaused ? ICONS.play : ICONS.pause;
    const controlClass = isPaused ? 'btn btn--sm btn--primary' : 'btn btn--sm btn--danger-ghost';
    const controlTitle = state.readOnly
      ? '只读模式：已禁用写操作'
      : (isPaused ? '恢复该工作包' : '暂停该工作包（5 秒内可撤销；不是全局急停）');
    const control = `<button type="button" class="${controlClass}" data-action="pkg-control" data-package-id="${idAttr}" title="${controlTitle}"${writeDisabled ? ' disabled' : ''}>${controlIcon}<span>${controlLabel}</span></button>`;
    const errorHtml = id !== null ? inlineErrorHtml(packageErrorKey(id)) : '';
    const statusLabel = STATUS_LABELS[rawStatus] || rawStatus || '未知状态';

    return `<article class="wp-card${rotateWarning ? ' has-rotate' : ''}" data-package-id="${idAttr}">
      <div class="wp-head">
        <span class="wp-code">${esc(code)}</span>
        <span class="${badgeCls}" title="状态码：${esc(rawStatus || 'UNKNOWN')}"><span class="badge-glyph" aria-hidden="true">${statusGlyph(rawStatus)}</span>${esc(statusLabel)}</span>
      </div>
      <h3 class="wp-title">${esc(title)}</h3>
      <div class="wp-meta">
        <span class="wp-init" title="所属需求单">${esc(initiativeLabel)}</span>
        ${pauseSource}
        <button type="button" class="link-btn wp-main-link" data-action="open-package-main" data-package-id="${idAttr}" title="在主窗口打开该工作包的会话链">主窗口查看 →</button>
      </div>
      ${sessionHtml}
      ${errorHtml}
      <div class="wp-foot">
        <span class="wp-foot-note">${busy ? '正在提交操作…' : ''}</span>
        ${control}
      </div>
    </article>`;
  }

  function renderRunningTab() {
    const list = $('#running-list');
    const meta = $('#running-meta');
    if (!list) return;

    if (!state.loadedOnce) {
      if (state.initialError) {
        list.innerHTML = emptyHtml('error', '暂时没有数据', '请按顶部横幅提示重试。');
        if (meta) meta.textContent = '—';
      } else {
        list.innerHTML = emptyHtml('loading', '正在读取…', '正在加载在途工作包与会话链。');
        if (meta) meta.textContent = '—';
      }
      return;
    }

    const running = getRunningPackages();
    const activeItems = running.filter((pkg) => activeDelivery(pkg.status));
    const waitingItems = running.filter((pkg) => !activeDelivery(pkg.status) && WAITING_STATUSES.has(pkg.status));
    const pausedItems = running.filter((pkg) => PAUSED_STATUSES.has(pkg.status));
    const otherItems = running.filter((pkg) => !activeDelivery(pkg.status) && !WAITING_STATUSES.has(pkg.status) && !PAUSED_STATUSES.has(pkg.status));
    if (otherItems.length) waitingItems.push(...otherItems);
    if (meta) meta.textContent = `${formatNumber(running.length)} 个在途工作包 · 正在跑 ${formatNumber(activeItems.length)} 个`;
    if (!running.length) {
      list.innerHTML = emptyHtml('empty', '暂无在途工作包', '所有工作包都已收口或取消；调度启动后会出现在这里。', ICONS.check);
      return;
    }
    const groups = [
      { key: 'active', title: '正在跑', items: activeItems },
      { key: 'waiting', title: '等待依赖或待开发', items: waitingItems },
      { key: 'paused', title: '已暂停或待裁决', items: pausedItems },
    ];
    list.innerHTML = groups.filter((group) => group.items.length).map((group) => `<section class="running-group running-group--${group.key}" aria-label="${group.title}">
        <h3 class="running-group-title">${group.title} <span class="running-group-count">${formatNumber(group.items.length)}</span></h3>
        <div class="running-group-cards">${group.items.map(renderRunningCard).join('')}</div>
      </section>`).join('');
  }

  function renderAll() {
    renderStatusPill();
    renderBridgeBadge();
    renderGlobalControl();
    renderFrozenBanner();
    renderReadOnlyBanner();
    renderStats();
    renderTabCounts();
    applyTabs();
    renderGlobalError();
    renderStaleBanner();
    // 只重绘当前可见 Tab；隐藏 Tab 的 DOM 留在原处，切回来时再渲染最新 state。
    if (state.activeTab === 'overview') {
      renderInitiativesList();
    } else if (state.activeTab === 'decisions') {
      renderDecisions();
    } else if (state.activeTab === 'running') {
      renderRunningTab();
    }
    updateBanner();
    renderSseTooltip();
    syncReadOnlyControls();
  }

  /* ------------------------------------------------------------------ */
  /* 操作：裁决单                                                        */
  /* ------------------------------------------------------------------ */

  function setDecisionBusyDom(rawId, disabled) {
    const key = decisionKey(rawId);
    const cards = document.querySelectorAll('#decisions-list .decision-card');
    for (const card of cards) {
      if (!(card instanceof HTMLElement)) continue;
      if (decisionKey(card.dataset.decisionId) !== key) continue;
      const nodes = card.querySelectorAll('button[data-action="resolve"], button[data-action="resolve-next"], textarea[data-role="decision-comment"]');
      for (const node of nodes) {
        if (!(node instanceof HTMLButtonElement || node instanceof HTMLTextAreaElement)) continue;
        node.disabled = Boolean(disabled) || state.readOnly;
        if (node instanceof HTMLButtonElement) {
          if (disabled) node.setAttribute('aria-busy', 'true');
          else node.removeAttribute('aria-busy');
        }
      }
    }
  }

  function currentHumanDecisionKeys() {
    const list = $('#decisions-list');
    if (!list) return [];
    return Array.from(list.querySelectorAll('.dec-group--human .decision-card'))
      .map((card) => decisionKey(card.dataset.decisionId));
  }

  function announce(message) {
    const node = $('#panel-announcer');
    if (!node) return;
    node.textContent = '';
    setTimeout(() => {
      if (node.isConnected) node.textContent = String(message ?? '');
    }, 40);
  }

  function announceRemaining(prefix) {
    const counts = decisionCounts();
    const remaining = counts.human === null ? splitDecisions().human.length : counts.human;
    announce(`${prefix}，剩余 ${formatNumber(remaining)} 条待拍板。`);
  }

  function setActiveDecisionByKey(key) {
    state.activeDecisionKey = key || null;
    const cards = document.querySelectorAll('#decisions-list .decision-card');
    for (const card of cards) {
      if (!(card instanceof HTMLElement)) continue;
      card.classList.toggle('is-active', decisionKey(card.dataset.decisionId) === key);
    }
  }

  function focusNextDecision(orderBefore, resolvedKey) {
    const list = $('#decisions-list');
    if (!list) return;
    let nextKey = null;
    if (Array.isArray(orderBefore)) {
      const idx = orderBefore.indexOf(resolvedKey);
      for (let i = idx + 1; i < orderBefore.length; i += 1) {
        if (findDecisionByKey(orderBefore[i])) {
          nextKey = orderBefore[i];
          break;
        }
      }
      if (!nextKey) {
        for (let i = 0; i < orderBefore.length; i += 1) {
          if (orderBefore[i] !== resolvedKey && findDecisionByKey(orderBefore[i])) {
            nextKey = orderBefore[i];
            break;
          }
        }
      }
    }
    if (!nextKey) {
      const first = list.querySelector('.dec-group--human .decision-card');
      if (first instanceof HTMLElement) nextKey = decisionKey(first.dataset.decisionId);
    }
    if (!nextKey) {
      const tabButton = $('#tab-btn-decisions');
      if (tabButton instanceof HTMLElement) tabButton.focus();
      return;
    }
    const card = findDecisionCardByKey(nextKey);
    if (!card) return;
    const target = card.querySelector('button[data-recommended="true"]:not(:disabled), button[data-action="resolve"]:not(:disabled)') || card;
    if (target instanceof HTMLElement) {
      target.focus({ preventScroll: true });
      card.scrollIntoView({ block: 'nearest' });
    }
    setActiveDecisionByKey(nextKey);
  }

  function clearDraft(key) {
    state.draftComments.delete(key);
    state.draftMeta.delete(key);
    state.draftRestored.delete(key);
    writeDraftStore();
  }

  async function submitResolution(decision, action, comment, options = {}) {
    const errorTarget = options.errorTarget || null;
    const key = decisionKey(decision && decision.id);
    const inlineKey = decisionErrorKey(key);
    const ownerDialog = errorTarget && errorTarget.closest ? errorTarget.closest('dialog') : null;
    const fromDialog = Boolean(ownerDialog && ownerDialog.open);
    const fail = (message, retryFn = null) => {
      if (fromDialog) {
        showDialogError(errorTarget, message);
      } else {
        setInlineError(inlineKey, message, retryFn);
        renderDecisions({ forceKeys: [decision && decision.id] });
      }
      return false;
    };

    const id = requireId(decision && decision.id);
    if (id === null) return fail('裁决单标识无效，无法提交批复。');
    if (state.busyDecisions.has(key)) return false;
    if (state.readOnly) return fail('只读模式：已禁用批复操作。');

    const payload = { action };
    const trimmedComment = typeof comment === 'string' ? comment.trim() : '';
    if (trimmedComment) payload.comment = trimmedComment;

    if (action === 'DIRECTIVE' && !trimmedComment) return fail('指令批示必须填写批注内容。');
    if (action === 'UPDATE_BLUEPRINT') {
      const markdown = typeof options.blueprintMarkdown === 'string' ? options.blueprintMarkdown : '';
      if (!markdown.trim()) return fail('新蓝图正文不能为空。');
      payload.blueprint_markdown = markdown;
    }

    clearInlineError(inlineKey);
    state.invalidDecisionKeys.delete(key);
    state.busyDecisions.add(key);
    setDecisionBusyDom(decision.id, true);
    const retry = async () => {
      const orderBefore = currentHumanDecisionKeys();
      const ok = await submitResolution(decision, action, comment, { ...options, errorTarget: null });
      if (ok) focusNextDecision(orderBefore, key);
    };
    try {
      await api(`/api/decisions/${encodeURIComponent(String(id))}/resolve`, { method: 'POST', body: payload });
      clearDraft(key);
      state.expandedDecisions.delete(key);
      state.rawEvidenceOpen.delete(key);
      const actionLabel = ACTION_LABELS[action] || action;
      toast(options.advance ? `已同意并提交：${actionLabel}。` : `已提交批复：${actionLabel}。`, 'success');
      await refreshAll();
      announceRemaining(`已批复：${actionLabel}`);
      return true;
    } catch (error) {
      const auth = markReadOnly(error);
      if (auth) renderAll();
      return fail(`提交失败：${humanErrorMessage(error)}`, auth ? null : retry);
    } finally {
      state.busyDecisions.delete(key);
      setDecisionBusyDom(decision.id, false);
    }
  }

  async function handleResolveClick(trigger, options = {}) {
    const decision = findDecisionById(trigger.dataset.decisionId);
    if (!decision) {
      toast('找不到该裁决单，数据可能已刷新。', 'error');
      return;
    }
    const action = String(trigger.dataset.resolution || '');
    const kindRaw = String(decision.kind ?? '');
    const allowed = Array.isArray(DECISION_ACTIONS[kindRaw]) ? DECISION_ACTIONS[kindRaw] : [];
    if (!allowed.includes(action)) {
      toast('该裁决单不支持此动作。', 'error');
      return;
    }
    const key = decisionKey(decision.id);
    if (state.busyDecisions.has(key)) return;
    if (state.readOnly) {
      toast('只读模式：已禁用写操作。', 'warn');
      return;
    }
    const card = trigger.closest('.decision-card');
    const textarea = card ? card.querySelector('[data-role="decision-comment"]') : null;
    const comment = textarea instanceof HTMLTextAreaElement ? String(textarea.value ?? '') : '';
    const advance = options.advance === true || trigger.dataset.action === 'resolve-next';

    clearInlineError(decisionErrorKey(key));
    if (action === 'DIRECTIVE' && !comment.trim()) {
      if (textarea instanceof HTMLTextAreaElement) {
        textarea.classList.add('is-invalid');
        textarea.setAttribute('aria-invalid', 'true');
        textarea.focus();
      }
      state.invalidDecisionKeys.add(key);
      setInlineError(decisionErrorKey(key), '指令批示必须填写批注内容。', null);
      renderDecisions({ forceKeys: [decision.id] });
      return;
    }

    if (action === 'UPDATE_BLUEPRINT') {
      await openBlueprintDialog(decision, comment);
      return;
    }
    if (action === 'CANCEL_WORK_PACKAGE' || action === 'APPROVE_HIGH_RISK') {
      openConfirmDialog(decision, action, comment, options);
      return;
    }
    const orderBefore = currentHumanDecisionKeys();
    const ok = await submitResolution(decision, action, comment, { advance });
    if (ok) focusNextDecision(orderBefore, key);
  }

  function openConfirmDialog(decision, action, comment, options = {}) {
    const dialog = $('#confirm-dialog');
    if (!dialog) return;
    const trimmedComment = comment.trim();
    confirmCtx = {
      decision,
      action,
      comment: trimmedComment,
      busy: false,
      orderBefore: currentHumanDecisionKeys(),
    };

    const kindRaw = String(decision.kind ?? '');
    const kindLabel = DECISION_KIND_LABELS[kindRaw] || kindRaw || '未知红线';
    const code = hasText(decision.code) ? decision.code : `#${String(decision.id ?? '')}`;
    const isCancel = action === 'CANCEL_WORK_PACKAGE';
    const heading = isCancel ? '确认取消工作包' : '确认放行高风险';
    const copyText = isCancel
      ? '取消后工作包将标记为已取消，不能通过正常流转恢复；该裁决单随之关闭。'
      : '放行后工作包将回到阻塞前状态并继续流转；放行不等于合入主干。';
    const submitLabel = isCancel ? '确认取消工作包' : '确认放行高风险';
    const submitClass = isCancel ? 'btn btn--sm btn--danger' : 'btn btn--sm btn--primary';
    const commentBlock = trimmedComment ? `<p class="dlg-quote">附带批注：${esc(trimmedComment)}</p>` : '';

    dialog.innerHTML = `<div class="dlg-wrap">
      <div class="dlg-head">
        <h2 id="confirm-title">${esc(heading)}</h2>
        <p class="dlg-sub">裁决单 ${esc(code)} · ${esc(kindLabel)}</p>
      </div>
      <div class="dlg-body">
        <p class="dlg-context">${esc(packageLabelOf(decision))}</p>
        <p class="dlg-copy">${esc(copyText)}</p>
        ${commentBlock}
        <div class="dlg-error" data-role="dialog-error" role="alert" hidden><span data-role="dialog-error-text"></span><button type="button" class="btn btn--xs" data-action="confirm-submit">重试</button></div>
      </div>
      <div class="dlg-foot">
        <button type="button" class="btn btn--sm btn--ghost" data-action="dialog-cancel" data-dialog="confirm">取消</button>
        <button type="button" class="${submitClass}" data-action="confirm-submit">${esc(submitLabel)}</button>
      </div>
    </div>`;
    openDialog(dialog);
  }

  async function handleConfirmSubmit(trigger) {
    const ctx = confirmCtx;
    const dialog = $('#confirm-dialog');
    if (!ctx || !dialog || ctx.busy) return;
    ctx.busy = true;
    setDialogBusy(dialog, true, trigger);
    const errorEl = dialog.querySelector('[data-role="dialog-error"]');
    clearDialogError(errorEl);
    let ok = false;
    try {
      ok = await submitResolution(ctx.decision, ctx.action, ctx.comment, { errorTarget: errorEl });
    } finally {
      ctx.busy = false;
      if (ok) {
        const resolvedKey = decisionKey(ctx.decision.id);
        const orderBefore = ctx.orderBefore;
        closeDialog(dialog);
        focusNextDecision(orderBefore, resolvedKey);
      } else if (dialog.open) {
        setDialogBusy(dialog, false, trigger);
      }
    }
  }

  /* ------------------------------------------------------------------ */
  /* 操作：在线编辑新蓝图                                                */
  /* ------------------------------------------------------------------ */

  function renderBlueprintLoading(dialog, decision, message) {
    const code = hasText(decision.code) ? decision.code : `#${String(decision.id ?? '')}`;
    dialog.innerHTML = `<div class="dlg-wrap">
      <div class="dlg-head">
        <h2 id="blueprint-title">在线编辑新蓝图</h2>
        <p class="dlg-sub">读取所属需求单的当前蓝图…</p>
      </div>
      <div class="dlg-body">
        <p class="dlg-context">裁决单 ${esc(code)}</p>
        <p class="dlg-copy dlg-loading">${esc(message)}</p>
        <div class="dlg-error" data-role="dialog-error" hidden></div>
      </div>
      <div class="dlg-foot">
        <button type="button" class="btn btn--sm btn--ghost" data-action="dialog-cancel" data-dialog="blueprint">取消</button>
      </div>
    </div>`;
  }

  function renderBlueprintForm(dialog, ctx, initiative) {
    const decision = ctx.decision;
    const code = hasText(decision.code) ? decision.code : `#${String(decision.id ?? '')}`;
    const kindRaw = String(decision.kind ?? '');
    const kindLabel = DECISION_KIND_LABELS[kindRaw] || kindRaw || '未知红线';
    const initiativeCode = hasText(initiative.code) ? initiative.code : `#${String(initiative.id ?? ctx.initiativeId)}`;
    const version = initiative.blueprint_version === null || initiative.blueprint_version === undefined
      ? '—'
      : String(initiative.blueprint_version);
    const blueprint = typeof initiative.blueprint_markdown === 'string' ? initiative.blueprint_markdown : '';
    const commentBlock = ctx.comment ? `<p class="dlg-quote">附带批注：${esc(ctx.comment)}</p>` : '';

    dialog.innerHTML = `<div class="dlg-wrap">
      <div class="dlg-head">
        <h2 id="blueprint-title">在线编辑新蓝图</h2>
        <p class="dlg-sub">${esc(initiativeCode)} · 当前 v${esc(version)} · 提交即修订并解除阻塞</p>
      </div>
      <div class="dlg-body">
        <p class="dlg-context">裁决单 ${esc(code)} · ${esc(kindLabel)} · ${esc(packageLabelOf(decision))}</p>
        <label class="dlg-label" for="blueprint-input">新蓝图正文（Markdown，必填）</label>
        <textarea id="blueprint-input" class="blueprint-input" data-role="blueprint-input" rows="10" spellcheck="false" placeholder="目标、架构约束与验收准则…">${esc(blueprint)}</textarea>
        ${commentBlock}
        <div class="dlg-error" data-role="dialog-error" role="alert" hidden><span data-role="dialog-error-text"></span><button type="button" class="btn btn--xs" data-action="blueprint-submit">重试</button></div>
      </div>
      <div class="dlg-foot">
        <button type="button" class="btn btn--sm btn--ghost" data-action="dialog-cancel" data-dialog="blueprint">取消</button>
        <button type="button" class="btn btn--sm btn--primary" data-action="blueprint-submit">保存并提交批复</button>
      </div>
    </div>`;

    const textarea = dialog.querySelector('#blueprint-input');
    if (textarea instanceof HTMLTextAreaElement) textarea.focus();
  }

  function renderBlueprintError(dialog, ctx, message) {
    const decision = ctx.decision;
    const code = hasText(decision.code) ? decision.code : `#${String(decision.id ?? '')}`;
    dialog.innerHTML = `<div class="dlg-wrap">
      <div class="dlg-head">
        <h2 id="blueprint-title">在线编辑新蓝图</h2>
        <p class="dlg-sub">无法读取当前蓝图</p>
      </div>
      <div class="dlg-body">
        <p class="dlg-context">裁决单 ${esc(code)}</p>
        <div class="dlg-error" role="alert">${esc(message)}</div>
      </div>
      <div class="dlg-foot">
        <button type="button" class="btn btn--sm btn--ghost" data-action="dialog-cancel" data-dialog="blueprint">取消</button>
        <button type="button" class="btn btn--sm" data-action="blueprint-retry">重试</button>
      </div>
    </div>`;
  }

  async function loadBlueprint(token) {
    const ctx = blueprintCtx;
    const dialog = $('#blueprint-dialog');
    if (!ctx || !dialog || ctx.token !== token) return;
    ctx.loaded = false;
    try {
      const initiative = await api(`/api/initiatives/${encodeURIComponent(String(ctx.initiativeId))}`);
      if (!blueprintCtx || blueprintCtx.token !== token || !dialog.open) return;
      if (!isObj(initiative)) throw new Error('需求单返回格式异常。');
      blueprintCtx.loaded = true;
      renderBlueprintForm(dialog, blueprintCtx, initiative);
    } catch (error) {
      if (!blueprintCtx || blueprintCtx.token !== token || !dialog.open) return;
      markReadOnly(error);
      renderBlueprintError(dialog, ctx, humanErrorMessage(error));
      if (state.readOnly) renderAll();
    }
  }

  async function openBlueprintDialog(decision, comment) {
    const pkgId = requireId(decision.work_package_id);
    const pkg = pkgId !== null ? state.packageMap.get(pkgId) : null;
    if (!pkg) {
      toast('未找到关联工作包，无法定位所属需求单。', 'error');
      return;
    }
    const initiativeId = requireId(pkg.initiative_id);
    if (initiativeId === null) {
      toast('所属需求单标识无效，无法编辑蓝图。', 'error');
      return;
    }
    const dialog = $('#blueprint-dialog');
    if (!dialog) return;
    const token = ++blueprintToken;
    blueprintCtx = {
      decision,
      comment: comment.trim(),
      initiativeId,
      token,
      busy: false,
      loaded: false,
    };
    renderBlueprintLoading(dialog, decision, '正在读取当前蓝图…');
    openDialog(dialog);
    await loadBlueprint(token);
  }

  async function handleBlueprintRetry() {
    const ctx = blueprintCtx;
    const dialog = $('#blueprint-dialog');
    if (!ctx || !dialog) return;
    renderBlueprintLoading(dialog, ctx.decision, '正在重新读取当前蓝图…');
    await loadBlueprint(ctx.token);
  }

  async function handleBlueprintSubmit(trigger) {
    const ctx = blueprintCtx;
    const dialog = $('#blueprint-dialog');
    if (!ctx || !dialog || ctx.busy || !ctx.loaded) return;

    const textarea = dialog.querySelector('[data-role="blueprint-input"]');
    const value = textarea instanceof HTMLTextAreaElement ? String(textarea.value ?? '') : '';
    const errorEl = dialog.querySelector('[data-role="dialog-error"]');

    if (!value.trim()) {
      if (textarea instanceof HTMLTextAreaElement) {
        textarea.classList.add('is-invalid');
        textarea.focus();
      }
      showDialogError(errorEl, '新蓝图正文不能为空。');
      return;
    }
    if (textarea instanceof HTMLTextAreaElement) textarea.classList.remove('is-invalid');
    clearDialogError(errorEl);

    const orderBefore = currentHumanDecisionKeys();
    const resolvedKey = decisionKey(ctx.decision.id);
    ctx.busy = true;
    setDialogBusy(dialog, true, trigger);
    let ok = false;
    try {
      ok = await submitResolution(ctx.decision, 'UPDATE_BLUEPRINT', ctx.comment, {
        blueprintMarkdown: value,
        errorTarget: errorEl,
      });
    } finally {
      ctx.busy = false;
      if (ok) {
        closeDialog(dialog);
        focusNextDecision(orderBefore, resolvedKey);
      } else if (dialog.open) {
        setDialogBusy(dialog, false, trigger);
      }
    }
  }

  /* ------------------------------------------------------------------ */
  /* 操作：全局 / 单包 / 宿主                                            */
  /* ------------------------------------------------------------------ */

  // 恢复运行前确认（与主工作台同一护栏）：列明将恢复的活跃需求单与在途工作包数，确认后才解冻。
  function openControlDialog() {
    const dialog = $('#control-dialog');
    if (!dialog) return;
    const activeInitiatives = getOpenInitiatives();
    const pausedInitiatives = activeInitiatives.filter((item) => item.status === 'PAUSED');
    const resumableIds = new Set();
    for (const item of activeInitiatives) {
      const id = requireId(item.id);
      if (id !== null) resumableIds.add(id);
    }
    const capacity = activeInitiatives.reduce((sum, item) => {
      const max = Number(item.max_concurrency);
      return sum + (Number.isFinite(max) && max > 0 ? Math.trunc(max) : 0);
    }, 0);
    const inFlight = getRunningPackages().filter((pkg) => {
      const initiativeId = requireId(pkg.initiative_id);
      return initiativeId !== null && resumableIds.has(initiativeId);
    });
    const initiativeCodes = activeInitiatives.slice(0, 6).map((item) => {
      const code = hasText(item.code) ? item.code : `#${String(item.id ?? '?')}`;
      return `${code}（${item.status === 'PAUSED' ? '已急停' : '活跃'} · 并发 ${formatNumber(item.max_concurrency)}）`;
    });
    const initiativeMore = activeInitiatives.length > initiativeCodes.length ? ` 等 ${formatNumber(activeInitiatives.length)} 个` : '';
    const initiativeList = initiativeCodes.length
      ? `<span class="dlg-list-note">${esc(initiativeCodes.join('、'))}${esc(initiativeMore)}</span>`
      : '';
    const pkgCodes = inFlight.slice(0, 6).map((pkg) => (hasText(pkg.code) ? pkg.code : `#${String(pkg.id ?? '?')}`));
    const pkgMore = inFlight.length > pkgCodes.length ? ` 等 ${formatNumber(inFlight.length)} 个` : '';
    const pkgList = pkgCodes.length
      ? `<span class="dlg-list-note">${esc(pkgCodes.join('、'))}${esc(pkgMore)}</span>`
      : '';
    const countText = (value) => (state.loadedOnce ? formatNumber(value) : '—');
    controlCtx = { busy: false };
    dialog.innerHTML = `<div class="dlg-wrap">
      <div class="dlg-head">
        <h2 id="control-title">恢复运行（解除全局急停）</h2>
        <p class="dlg-sub">解冻前请确认将恢复的活跃需求单与在途工作包</p>
      </div>
      <div class="dlg-body">
        <p class="dlg-context">自动流转当前已冻结；恢复后会立即解冻认领、流转与门禁提交。</p>
        <ul class="dlg-list">
          <li>将恢复的活跃需求单：<strong>${countText(activeInitiatives.length)}</strong> 个${pausedInitiatives.length ? `（其中已急停 ${formatNumber(pausedInitiatives.length)} 个）` : ''}${initiativeList}</li>
          <li>在途工作包：<strong>${countText(inFlight.length)}</strong> 个${pkgList}</li>
          <li>并发配置：合计 <strong>${countText(capacity)}</strong> 个交付槽位</li>
        </ul>
        <div class="dlg-error" data-role="dialog-error" role="alert" hidden><span data-role="dialog-error-text"></span><button type="button" class="btn btn--xs" data-action="control-confirm">重试</button></div>
      </div>
      <div class="dlg-foot">
        <button type="button" class="btn btn--sm btn--ghost" data-action="control-cancel">暂不恢复</button>
        <button type="button" class="btn btn--sm btn--primary" data-action="control-confirm">确认恢复运行</button>
      </div>
    </div>`;
    openDialog(dialog);
  }

  async function handleControlConfirm(trigger) {
    const dialog = $('#control-dialog');
    if (!controlCtx || !dialog || controlCtx.busy) return;
    if (state.readOnly) {
      toast('只读模式：已禁用写操作。', 'warn');
      return;
    }
    controlCtx.busy = true;
    setDialogBusy(dialog, true, trigger);
    const errorEl = dialog.querySelector('[data-role="dialog-error"]');
    clearDialogError(errorEl);
    let ok = false;
    try {
      ok = await performGlobalControl(true, errorEl);
    } finally {
      controlCtx.busy = false;
      if (ok) {
        closeDialog(dialog);
      } else if (dialog.open) {
        // F6：失败时不关窗，错误留在 .dlg-error 内，用户可就地重试。
        setDialogBusy(dialog, false, trigger);
      }
    }
  }

  async function performGlobalControl(paused, errorTarget = null) {
    if (state.globalBusy) return false;
    if (state.readOnly) {
      toast('只读模式：已禁用写操作。', 'warn');
      return false;
    }
    state.globalBusy = true;
    if (!errorTarget) {
      clearInlineError(GLOBAL_ERROR_KEY);
      renderGlobalControl();
      renderGlobalError();
    }
    try {
      await api(paused ? '/api/control/resume' : '/api/control/pause', { method: 'POST' });
      toast(paused ? '已恢复全局运行。' : '已全局急停：自动流转已冻结。', paused ? 'success' : 'warn');
      await refreshAll();
      return true;
    } catch (error) {
      const auth = markReadOnly(error);
      const actionText = paused ? '恢复运行失败' : '全局急停失败';
      const message = `${actionText}：${humanErrorMessage(error)}`;
      if (errorTarget) showDialogError(errorTarget, message);
      else setInlineError(GLOBAL_ERROR_KEY, message, auth ? null : () => performGlobalControl(paused));
      renderAll();
      return false;
    } finally {
      state.globalBusy = false;
      renderGlobalControl();
    }
  }

  // 撤销单包暂停：撤销 Toast 上的按钮被点击后立即恢复该工作包。
  async function undoPackagePause(packageId, code) {
    const id = requireId(packageId);
    if (id === null) return;
    if (state.readOnly) {
      toast('只读模式：已禁用写操作。', 'warn');
      return;
    }
    try {
      await api(`/api/work-packages/${encodeURIComponent(String(id))}/resume`, { method: 'POST' });
      toast(`已撤销暂停：工作包 ${code} 已恢复。`, 'success');
      await refreshAll();
    } catch (error) {
      markReadOnly(error);
      toast(`撤销暂停失败：${humanErrorMessage(error)}`, 'error');
      renderAll();
    }
  }

  async function performPackageControl(packageId, paused, trigger) {
    const id = requireId(packageId);
    if (id === null) {
      toast('工作包标识无效，无法操作。', 'error');
      return;
    }
    if (state.busyPackages.has(id)) return;
    if (state.readOnly) {
      toast('只读模式：已禁用写操作。', 'warn');
      return;
    }
    const pkg = state.packageMap.get(id);
    const code = pkg && hasText(pkg.code) ? pkg.code : `#${id}`;
    const errorKey = packageErrorKey(id);
    state.busyPackages.add(id);
    clearInlineError(errorKey);
    if (trigger instanceof HTMLButtonElement) {
      trigger.disabled = true;
      trigger.setAttribute('aria-busy', 'true');
    }
    renderRunningTab();
    try {
      await api(`/api/work-packages/${encodeURIComponent(String(id))}/${paused ? 'pause' : 'resume'}`, { method: 'POST' });
      if (paused) {
        // F2：单包控制改名「暂停」，暂停后提供 5 秒可撤销 Toast，避免误触把工作包停住。
        const undoSeconds = Math.round(PACKAGE_PAUSE_UNDO_MS / 1000);
        toast(`工作包 ${code} 已暂停，${undoSeconds} 秒内可撤销。`, 'warn', {
          actionLabel: '撤销暂停',
          duration: PACKAGE_PAUSE_UNDO_MS,
          onAction: () => undoPackagePause(id, code),
        });
      } else {
        toast(`工作包 ${code} 已恢复。`, 'success');
      }
      await refreshAll();
    } catch (error) {
      const auth = markReadOnly(error);
      const actionText = paused ? '暂停失败' : '恢复失败';
      setInlineError(
        errorKey,
        `工作包 ${code} ${actionText}：${humanErrorMessage(error)}`,
        auth ? null : () => performPackageControl(id, paused, null),
      );
      renderRunningTab();
      if (auth) renderAll();
    } finally {
      state.busyPackages.delete(id);
      if (state.activeTab === 'running') renderRunningTab();
    }
  }

  function handleOpenMain(path = '/') {
    const ipc = getIpc();
    if (ipc) {
      // 桌面端 IPC 只接受白名单动作（open_main），深链经同源 localStorage / BroadcastChannel 交给主窗口。
      try {
        localStorage.setItem(DEEPLINK_STORAGE_KEY, path);
      } catch (error) {
        /* BroadcastChannel 仍可送达 */
      }
      try {
        if (typeof BroadcastChannel === 'function') {
          const channel = new BroadcastChannel(DEEPLINK_CHANNEL_NAME);
          channel.postMessage(path);
          channel.close();
        }
      } catch (error) {
        /* localStorage storage 事件仍可送达 */
      }
      try {
        ipc.postMessage(JSON.stringify({ action: 'open_main' }));
      } catch (error) {
        toast('无法通知桌面端。', 'error');
      }
      return;
    }
    try {
      const opened = window.open(path, '_blank');
      if (opened) {
        try { opened.opener = null; } catch (error) { /* ignore */ }
      } else {
        location.assign(path);
      }
    } catch (error) {
      toast('无法打开主窗口。', 'error');
    }
  }

  function handleOpenDecisionMain(trigger) {
    const id = requireId(trigger.dataset.decisionId);
    if (id === null) return;
    handleOpenMain(`/?decision=${encodeURIComponent(String(id))}`);
  }

  function handleOpenPackageMain(trigger) {
    const id = requireId(trigger.dataset.packageId);
    if (id === null) return;
    handleOpenMain(`/?wp=${encodeURIComponent(String(id))}&tab=sessions`);
  }

  function handleOpenInitiativeMain(trigger) {
    const id = requireId(trigger.dataset.initiativeId);
    if (id === null) {
      handleOpenMain('/');
      return;
    }
    handleOpenMain(`/?initiative=${encodeURIComponent(String(id))}`);
  }

  /* ------------------------------------------------------------------ */
  /* 主题：与主看板、使用指南共用 localStorage['agent-hub-theme']         */
  /* ------------------------------------------------------------------ */

  function currentTheme() {
    const explicit = document.documentElement.dataset.theme;
    if (explicit === 'light' || explicit === 'dark') return explicit;
    return window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
  }

  function updateThemeButton() {
    const button = $('#theme-btn');
    if (!button) return;
    const dark = currentTheme() === 'dark';
    const label = dark ? '切换到亮色主题' : '切换到暗色主题';
    button.textContent = label;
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

  function handleQuit() {
    const ipc = getIpc();
    if (!ipc) {
      applyHostInfo();
      toast('退出仅在桌面端可用。', 'info');
      return;
    }
    try {
      ipc.postMessage(JSON.stringify({ action: 'quit' }));
    } catch (error) {
      toast('无法通知桌面端退出。', 'error');
    }
  }

  /* ------------------------------------------------------------------ */
  /* 草稿持久化                                                          */
  /* ------------------------------------------------------------------ */

  function readDraftStore() {
    try {
      const raw = sessionStorage.getItem(DRAFT_STORAGE_KEY);
      if (!raw) return {};
      const parsed = JSON.parse(raw);
      return isObj(parsed) ? parsed : {};
    } catch (error) {
      return {};
    }
  }

  function writeDraftStore() {
    const payload = {};
    for (const [key, text] of state.draftComments.entries()) {
      if (!hasText(text)) continue;
      const meta = state.draftMeta.get(key);
      payload[key] = {
        text,
        updatedAt: meta && Number.isFinite(meta.updatedAt) ? meta.updatedAt : Date.now(),
      };
    }
    try {
      if (Object.keys(payload).length) sessionStorage.setItem(DRAFT_STORAGE_KEY, JSON.stringify(payload));
      else sessionStorage.removeItem(DRAFT_STORAGE_KEY);
    } catch (error) {
      /* 隐私模式等场景下 sessionStorage 不可用时退回内存草稿 */
    }
  }

  function loadDrafts() {
    const stored = readDraftStore();
    for (const [key, entry] of Object.entries(stored)) {
      if (!isObj(entry) || typeof entry.text !== 'string' || !entry.text.trim()) continue;
      state.draftComments.set(key, entry.text);
      const updatedAt = Number(entry.updatedAt);
      state.draftMeta.set(key, {
        updatedAt: Number.isFinite(updatedAt) && updatedAt > 0 ? updatedAt : Date.now(),
        restored: true,
      });
      state.draftRestored.add(key);
    }
  }

  /* ------------------------------------------------------------------ */
  /* 帮助 popover / 更多菜单                                             */
  /* ------------------------------------------------------------------ */

  function setHelpOpen(open, restoreFocus) {
    const next = Boolean(open);
    state.helpOpen = next;
    const popover = $('#help-popover');
    const button = $('#help-btn');
    if (popover) popover.hidden = !next;
    if (button) button.setAttribute('aria-expanded', next ? 'true' : 'false');
    if (next) {
      if (state.moreOpen) setMoreOpen(false, false);
      if (popover) popover.focus({ preventScroll: true });
    } else if (restoreFocus && button instanceof HTMLElement) {
      button.focus({ preventScroll: true });
    }
  }

  function toggleHelp() {
    const next = !state.helpOpen;
    if (next) {
      setHelpOpen(true, false);
    } else {
      setHelpOpen(false, false);
      const button = $('#help-btn');
      if (button instanceof HTMLElement) button.focus({ preventScroll: true });
    }
  }

  function setMoreOpen(open, restoreFocus) {
    const next = Boolean(open);
    state.moreOpen = next;
    const menu = $('#more-menu');
    const button = $('#more-btn');
    if (menu) menu.hidden = !next;
    if (button) button.setAttribute('aria-expanded', next ? 'true' : 'false');
    if (next) {
      if (state.helpOpen) setHelpOpen(false, false);
      const first = menu ? menu.querySelector('.menu-item') : null;
      if (first instanceof HTMLElement) first.focus({ preventScroll: true });
    } else if (restoreFocus && button instanceof HTMLElement) {
      button.focus({ preventScroll: true });
    }
  }

  function toggleMore() {
    const next = !state.moreOpen;
    if (next) {
      setMoreOpen(true, false);
    } else {
      setMoreOpen(false, false);
      const button = $('#more-btn');
      if (button instanceof HTMLElement) button.focus({ preventScroll: true });
    }
  }

  /* ------------------------------------------------------------------ */
  /* 事件委托                                                            */
  /* ------------------------------------------------------------------ */

  function handleAction(trigger) {
    const action = trigger.dataset.action;
    switch (action) {
      case 'switch-tab':
        switchTab(trigger.dataset.tab);
        break;
      case 'hero-decisions':
        switchTab('decisions', true);
        break;
      case 'global-control':
        if (state.globalBusy || state.readOnly) return;
        // F2：急停一键即时生效（紧急刹车零阻力）；恢复运行前弹确认框列明将恢复的活跃需求单与在途工作包。
        if (state.status && state.status.globally_paused === true) openControlDialog();
        else fire(performGlobalControl(false));
        break;
      case 'refresh':
        if (state.refreshing) return;
        fire(refreshAll({ manual: true }));
        break;
      case 'toggle-bg': {
        const key = decisionKey(trigger.dataset.decisionId);
        if (state.expandedDecisions.has(key)) state.expandedDecisions.delete(key);
        else state.expandedDecisions.add(key);
        renderDecisions({ forceKeys: [trigger.dataset.decisionId] });
        break;
      }
      case 'toggle-architect-group':
        state.architectExpanded = !state.architectExpanded;
        renderDecisions();
        break;
      case 'takeover': {
        const key = decisionKey(trigger.dataset.decisionId);
        const decision = findDecisionByKey(key);
        if (!decision || decisionTier(decision) !== 'ARCHITECT') break;
        if (state.ownerTakeover.has(key)) state.ownerTakeover.delete(key);
        else state.ownerTakeover.add(key);
        renderDecisions({ forceKeys: [decision.id] });
        break;
      }
      case 'resolve':
        fire(handleResolveClick(trigger));
        break;
      case 'resolve-next':
        fire(handleResolveClick(trigger, { advance: true }));
        break;
      case 'pkg-control': {
        const id = requireId(trigger.dataset.packageId);
        const pkg = id !== null ? state.packageMap.get(id) : null;
        if (!pkg) {
          toast('找不到该工作包，数据可能已刷新。', 'error');
          return;
        }
        const isPaused = pkg.status === 'PAUSED';
        fire(performPackageControl(id, !isPaused, trigger));
        break;
      }
      case 'open-main':
        handleOpenMain();
        break;
      case 'open-harness-main':
        handleOpenMain('/?view=harness');
        break;
      case 'open-decision-main':
        handleOpenDecisionMain(trigger);
        break;
      case 'open-package-main':
        handleOpenPackageMain(trigger);
        break;
      case 'open-initiative-main':
        handleOpenInitiativeMain(trigger);
        break;
      case 'toggle-theme':
        toggleTheme();
        break;
      case 'toggle-help':
        toggleHelp();
        break;
      case 'toggle-more':
        toggleMore();
        break;
      case 'retry-sse':
        retrySse();
        break;
      case 'retry-op':
        fire(retryInline(trigger.dataset.retryKey || ''));
        break;
      case 'dismiss-draft-notice': {
        const noticeId = trigger.dataset.noticeId || '';
        state.draftNotices = state.draftNotices.filter((notice) => notice.id !== noticeId);
        renderDecisionNotices();
        break;
      }
      case 'control-cancel':
        closeDialog($('#control-dialog'));
        break;
      case 'control-confirm':
        fire(handleControlConfirm(trigger));
        break;
      case 'quit':
        handleQuit();
        break;
      case 'dialog-cancel': {
        const which = trigger.dataset.dialog;
        closeDialog(which === 'blueprint' ? $('#blueprint-dialog') : which === 'control' ? $('#control-dialog') : $('#confirm-dialog'));
        break;
      }
      case 'confirm-submit':
        fire(handleConfirmSubmit(trigger));
        break;
      case 'blueprint-submit':
        fire(handleBlueprintSubmit(trigger));
        break;
      case 'blueprint-retry':
        fire(handleBlueprintRetry());
        break;
      default:
        break;
    }
  }

  function bindDialog(dialog, onClose) {
    if (!dialog) return;
    dialog.addEventListener('click', (event) => {
      if (event.target === dialog) closeDialog(dialog);
    });
    dialog.addEventListener('close', () => {
      // 关闭事件是异步派发的：若对话框在事件到达前已被重新打开，
      // 不能把新一轮内容或上下文清掉。
      if (dialog.open) return;
      onClose();
    });
  }

  function isTypingTarget(target) {
    if (!(target instanceof HTMLElement)) return false;
    if (target.isContentEditable) return true;
    const tag = target.tagName;
    return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT';
  }

  function activeDecisionForShortcut() {
    const active = document.activeElement;
    if (active instanceof Element) {
      const card = active.closest('.decision-card');
      if (card instanceof HTMLElement) return findDecisionByKey(decisionKey(card.dataset.decisionId));
    }
    if (state.activeDecisionKey) {
      const found = findDecisionByKey(state.activeDecisionKey);
      const card = findDecisionCardByKey(state.activeDecisionKey);
      if (found && card && card.querySelector('button[data-action="resolve"], button[data-action="resolve-next"]')) return found;
    }
    const first = document.querySelector('#decisions-list .dec-group--human .decision-card');
    if (first instanceof HTMLElement) return findDecisionByKey(decisionKey(first.dataset.decisionId));
    return null;
  }

  function handleGlobalKeydown(event) {
    if (event.defaultPrevented) return;
    if (event.key === 'Escape') {
      if (state.helpOpen) {
        event.preventDefault();
        setHelpOpen(false, true);
        return;
      }
      if (state.moreOpen) {
        event.preventDefault();
        setMoreOpen(false, true);
        return;
      }
      return;
    }
    const openDialog = document.querySelector('dialog[open]');
    if (openDialog) return;
    if (event.key === '?' && !event.ctrlKey && !event.metaKey && !event.altKey && !isTypingTarget(event.target)) {
      event.preventDefault();
      toggleHelp();
      return;
    }
    if (isTypingTarget(event.target)) return;
    if (event.ctrlKey || event.metaKey || event.altKey || event.repeat) return;
    if (state.activeTab !== 'decisions') return;
    const combo = typeof event.key === 'string' && event.key.length === 1 ? event.key.toUpperCase() : '';
    const mapping = {
      A: 'ACCEPT_ADVICE',
      D: 'DIRECTIVE',
      R: 'RESET_RETRIES_AND_CONTINUE',
      C: 'CANCEL_WORK_PACKAGE',
    };
    const action = mapping[combo];
    if (!action) return;
    const decision = activeDecisionForShortcut();
    if (!decision) return;
    const card = findDecisionCardByKey(decisionKey(decision.id));
    if (!card) return;
    let target = card.querySelector(`button[data-action="resolve"][data-resolution="${action}"]`);
    if (!target && action === 'ACCEPT_ADVICE') target = card.querySelector('button[data-action="resolve-next"][data-resolution="ACCEPT_ADVICE"]');
    if (!(target instanceof HTMLButtonElement) || target.disabled) {
      if (state.readOnly) toast('只读模式：已禁用写操作。', 'warn');
      else toast(`当前裁决单不支持快捷键 ${combo} 对应的动作。`, 'info');
      return;
    }
    event.preventDefault();
    handleAction(target);
  }

  // 切回窗口时的兜底刷新：SSE 漏事件或休眠后徽标可能过期，10 秒内不重复。
  function autoRefreshOnReturn() {
    if (!state.loadedOnce) return;
    const now = Date.now();
    if (now - lastAutoRefreshAt < FOCUS_REFRESH_MIN_INTERVAL) return;
    lastAutoRefreshAt = now;
    fire(refreshAll());
  }

  function bindEvents() {
    document.addEventListener('click', (event) => {
      const target = event.target instanceof Element ? event.target : null;
      if (!target) return;
      if (state.helpOpen && !target.closest('#help-popover') && !target.closest('[data-action="toggle-help"]')) {
        setHelpOpen(false, false);
      }
      if (state.moreOpen && !target.closest('#more-menu') && !target.closest('[data-action="toggle-more"]')) {
        setMoreOpen(false, false);
      }
      const trigger = target.closest('[data-action]');
      if (target.closest('#more-menu')) setMoreOpen(false, false);
      if (!trigger || trigger.disabled) return;
      if (trigger instanceof HTMLAnchorElement) event.preventDefault();
      handleAction(trigger);
    });

    document.addEventListener('input', (event) => {
      const target = event.target;
      if (!(target instanceof HTMLElement)) return;
      if (target.matches('[data-role="decision-comment"]')) {
        const key = decisionKey(target.dataset.decisionId);
        state.draftComments.set(key, target.value);
        state.draftMeta.set(key, { updatedAt: Date.now(), restored: false });
        state.draftRestored.delete(key);
        state.invalidDecisionKeys.delete(key);
        writeDraftStore();
        target.classList.remove('is-invalid');
        target.removeAttribute('aria-invalid');
        const card = target.closest('.decision-card');
        const note = card ? card.querySelector('[data-role="draft-note"]') : null;
        if (note) note.remove();
        return;
      }
      if (target.matches('[data-role="blueprint-input"]')) {
        target.classList.remove('is-invalid');
        const dialog = target.closest('dialog');
        const errorEl = dialog ? dialog.querySelector('[data-role="dialog-error"]') : null;
        if (errorEl) clearDialogError(errorEl);
      }
    });

    document.addEventListener('change', (event) => {
      const target = event.target;
      if (!(target instanceof HTMLSelectElement)) return;
      if (target.dataset.role === 'decision-filter-tier') {
        state.decisionFilters.tier = ['all', 'human', 'architect'].includes(target.value) ? target.value : 'all';
        if (state.decisionFilters.tier === 'architect' && state.activeTab === 'decisions') state.architectExpanded = true;
        if (state.activeTab === 'decisions') renderDecisions();
      } else if (target.dataset.role === 'decision-filter-kind') {
        const allowed = ['all', ...Object.keys(DECISION_KIND_LABELS)];
        state.decisionFilters.kind = allowed.includes(target.value) ? target.value : 'all';
        if (state.activeTab === 'decisions') renderDecisions();
      }
    });

    document.addEventListener('focusin', (event) => {
      const target = event.target instanceof Element ? event.target.closest('.decision-card') : null;
      if (!target) return;
      setActiveDecisionByKey(decisionKey(target.dataset.decisionId));
    });

    document.addEventListener('toggle', (event) => {
      const target = event.target;
      if (!(target instanceof HTMLDetailsElement)) return;
      if (!target.classList.contains('dec-raw')) return;
      const card = target.closest('.decision-card');
      if (!card) return;
      const key = decisionKey(card.dataset.decisionId);
      if (target.open) state.rawEvidenceOpen.add(key);
      else state.rawEvidenceOpen.delete(key);
    }, true);

    document.addEventListener('keydown', handleGlobalKeydown);

    const tabs = $('#tabs');
    if (tabs) tabs.addEventListener('keydown', onTabKeydown);

    bindDialog($('#confirm-dialog'), () => {
      confirmCtx = null;
      const dialog = $('#confirm-dialog');
      if (dialog) dialog.innerHTML = '';
    });

    bindDialog($('#blueprint-dialog'), () => {
      blueprintCtx = null;
      blueprintToken += 1;
      const dialog = $('#blueprint-dialog');
      if (dialog) dialog.innerHTML = '';
    });

    bindDialog($('#control-dialog'), () => {
      controlCtx = null;
      const dialog = $('#control-dialog');
      if (dialog) dialog.innerHTML = '';
    });

    window.addEventListener('load', applyHostInfo);
    window.addEventListener('focus', autoRefreshOnReturn);

    window.addEventListener('online', () => {
      if (sse.source || sse.pollTimer !== null) return;
      if (sse.timer) {
        clearTimeout(sse.timer);
        sse.timer = null;
      }
      sse.attempt = 0;
      connectSse();
    });

    window.addEventListener('storage', (event) => {
      if (event.key !== THEME_KEY) return;
      if (event.newValue === 'light' || event.newValue === 'dark') {
        document.documentElement.dataset.theme = event.newValue;
        updateThemeButton();
      }
    });

    const media = window.matchMedia ? window.matchMedia('(prefers-color-scheme: dark)') : null;
    if (media && typeof media.addEventListener === 'function') {
      media.addEventListener('change', () => {
        if (!document.documentElement.dataset.theme) updateThemeButton();
      });
    }
  }

  /* ------------------------------------------------------------------ */
  /* 启动                                                                */
  /* ------------------------------------------------------------------ */

  async function bootSequence() {
    try {
      await refreshAll();
    } catch (error) {
      markReadOnly(error);
      if (!state.loadedOnce) state.initialError = humanErrorMessage(error);
      else state.syncError = humanErrorMessage(error);
      renderAll();
    }
    if (!state.draftsNotified) {
      state.draftsNotified = true;
      const restored = state.draftRestored.size;
      if (restored > 0) toast(`已恢复 ${restored} 条未提交的批注草稿。`, 'info');
    }
    sendSmokeReadyOnce();
    // 首屏快照到手后记为最近一次自动刷新：页面加载期紧跟而来的 focus 不再重复拉一轮。
    lastAutoRefreshAt = Date.now();

    const latest = state.status && isObj(state.status) ? Number(state.status.latest_event_id) : NaN;
    sse.cursor = Number.isFinite(latest) && latest > 0 ? Math.trunc(latest) : 0;
    sse.initialized = true;
    if (state.initialError) sse.hadFailure = true;
    connectSse();
    applyHostInfo();
  }

  function boot() {
    applyHostInfo();
    applyStoredTheme();
    loadDrafts();
    bindEvents();
    setConnection('connecting', '连接中');
    renderAll();
    fire(bootSequence());
  }

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot);
  else boot();
})();
