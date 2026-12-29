/* Agent Hub 悬浮小窗面板 — 原生 ES2020，无外部依赖；所有服务端文本先转义再拼 HTML。 */
(() => {
  'use strict';

  /* ------------------------------------------------------------------ */
  /* 常量                                                                */
  /* ------------------------------------------------------------------ */

  const TOKEN_THRESHOLD = 400000;
  const ACTIVE_DELIVERY = new Set(['IN_DEV', 'GATE_CHECKING', 'IN_REVIEW', 'MERGING']);
  const THEME_KEY = 'agent-hub-theme';
  const DEEPLINK_STORAGE_KEY = 'agent-hub-deeplink';
  const DEEPLINK_CHANNEL_NAME = 'agent-hub-deeplink';
  // 切回窗口时的兜底刷新最小间隔：SSE 漏事件或休眠后徽标可能过期，但不连刷。
  const FOCUS_REFRESH_MIN_INTERVAL = 10000;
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
    REWORK_BREAKER: '反复返工熔断',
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

  const SEAT_LABELS = {
    architect: '审阅席',
    lead: '交付席',
  };

  const TABS = ['overview', 'decisions', 'running'];

  const ICONS = {
    check: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m5 12 4.5 4.5L19 6.5"/></svg>',
    warning: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 3 2.8 20h18.4L12 3Z"/><path d="M12 9v5"/><circle cx="12" cy="17" r=".8" fill="currentColor" stroke="none"/></svg>',
    play: '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M8 5v14l11-7L8 5Z"/></svg>',
    pause: '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M7 5h3.5v14H7zM13.5 5H17v14h-3.5z"/></svg>',
    inbox: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M4 13h4l1.5 3h5L16 13h4"/><path d="M6 5h12l2 8v6H4v-6l2-8Z"/></svg>',
    sun: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="4"/><path d="M12 2.5v2M12 19.5v2M4.6 4.6 6 6M18 18l1.4 1.4M2.5 12h2M19.5 12h2M4.6 19.4 6 18M18 6l1.4-1.4"/></svg>',
    moon: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M20.5 14.2A8.5 8.5 0 0 1 9.8 3.5a8.5 8.5 0 1 0 10.7 10.7Z"/></svg>',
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
    loadedOnce: false,
    initialError: null,
    syncError: null,
    activeTab: 'overview',
    architectExpanded: false,
    ownerTakeover: new Set(),
    expandedDecisions: new Set(),
    draftComments: new Map(),
    busyDecisions: new Set(),
    busyPackages: new Set(),
    globalBusy: false,
    refreshing: false,
    sessionsLoaded: false,
    sessionsBusy: false,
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

  function formatNumber(value) {
    const n = Number(value);
    return Number.isFinite(n) ? numberFormat.format(n) : '0';
  }

  function errorMessage(error) {
    if (!error) return '未知错误';
    if (typeof error === 'string') return error;
    return error.message || String(error);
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

  function openDecisionCount() {
    const summary = isObj(state.status) ? state.status : null;
    const decisions = summary && isObj(summary.decisions) ? summary.decisions : null;
    const human = decisions ? toCount(decisions.open_human) : null;
    if (human !== null) return human;
    const open = decisions ? toCount(decisions.open) : null;
    if (open !== null) return open;
    return state.loadedOnce ? splitDecisions().human.length : 0;
  }

  function architectDecisionCount() {
    const summary = isObj(state.status) ? state.status : null;
    const decisions = summary && isObj(summary.decisions) ? summary.decisions : null;
    const architect = decisions ? toCount(decisions.open_architect) : null;
    if (architect !== null) return architect;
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
      hostEl.textContent = host;
      hostEl.title = `当前服务地址：${host}`;
    }
    const modeEl = $('#service-mode');
    if (modeEl) modeEl.textContent = isAttachedMode() ? '附着模式' : '本机服务';
    const quitBtn = $('#quit-btn');
    if (quitBtn) {
      const hasIpc = Boolean(getIpc());
      quitBtn.disabled = !hasIpc;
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
      const detail = isObj(data) && isObj(data.error) && hasText(data.error.message)
        ? data.error.message
        : `请求失败（HTTP ${response.status}）`;
      const failure = new Error(detail);
      failure.status = response.status;
      failure.code = isObj(data) && isObj(data.error) ? data.error.code : '';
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
    const responses = await Promise.all(requests);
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
    rebuildMaps();
    pruneWorkingState();
    // 只有 Running Tab 可见时才拉活跃会话，而且只拉本批受影响的工作包。
    if (state.activeTab === 'running') {
      await refreshSessions(packageIds);
      if (epoch !== stateEpoch) return;
    }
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

  function pruneWorkingState() {
    const openKeys = new Set(state.decisions.map((item) => decisionKey(item.id)));
    for (const key of Array.from(state.draftComments.keys())) {
      if (!openKeys.has(key) && !state.busyDecisions.has(key)) state.draftComments.delete(key);
    }
    for (const key of Array.from(state.expandedDecisions)) {
      if (!openKeys.has(key)) state.expandedDecisions.delete(key);
    }
    for (const key of Array.from(state.ownerTakeover)) {
      const decision = state.decisions.find((item) => decisionKey(item.id) === key);
      if (!decision || decisionTier(decision) !== 'ARCHITECT') state.ownerTakeover.delete(key);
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
      return { latest: null, shouldRotate: false, error: errorMessage(error) };
    }
  }

  async function refreshSessions(onlyIds = null) {
    const restrict = Array.isArray(onlyIds) ? new Set(onlyIds.map(String)) : null;
    const targets = getRunningPackages().filter((pkg) => !restrict || restrict.has(String(pkg.id)));
    const previous = state.sessions instanceof Map ? state.sessions : new Map();
    const next = restrict ? new Map(previous) : new Map();
    await Promise.all(
      targets.map(async (pkg) => {
        const id = requireId(pkg.id);
        if (id === null) return;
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
    state.sessions = next;
    state.sessionsLoaded = true;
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
    if (state.syncError) {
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

  async function runRefresh(options = {}) {
    setRefreshBusy(true);
    const epoch = ++stateEpoch;
    try {
      try {
        const responses = await Promise.all([
          api('/api/status'),
          api('/api/initiatives'),
          api('/api/work-packages'),
          api('/api/decisions?status=OPEN'),
        ]);
        if (epoch !== stateEpoch) return false;
        const status = expectObject(responses[0], '状态接口');
        const initiatives = asObjectList(responses[1]);
        const packages = asObjectList(responses[2]);
        const decisions = asObjectList(responses[3]);

        state.status = status;
        state.initiatives = initiatives;
        state.packages = packages;
        state.decisions = decisions;
        state.loadedOnce = true;
        state.initialError = null;
        state.syncError = null;
        rebuildMaps();
        pruneWorkingState();
      } catch (error) {
        const message = errorMessage(error);
        if (!state.loadedOnce) state.initialError = message;
        else state.syncError = message;
        renderAll();
        if (options.manual) toast(`刷新失败：${message}`, 'error');
        return false;
      }

      // 只有 Running Tab 可见时才拉活跃会话；隐藏 Tab 不重绘。
      if (state.activeTab === 'running') {
        try {
          await refreshSessions();
        } catch (error) {
          /* 会话链是逐包容错请求，这里仅兜底，不影响主数据 */
        }
        if (epoch !== stateEpoch) return false;
      }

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

  function toast(message, tone = 'info') {
    const region = $('#toast-region');
    if (!region) return;
    while (region.children.length >= 3) region.firstElementChild.remove();
    const node = document.createElement('div');
    node.className = `toast toast--${tone}`;
    const text = document.createElement('span');
    text.className = 'toast-text';
    text.textContent = String(message ?? '');
    const close = document.createElement('button');
    close.type = 'button';
    close.className = 'toast-close';
    close.setAttribute('aria-label', '关闭提示');
    close.textContent = '×';
    close.addEventListener('click', () => node.remove());
    node.append(text, close);
    region.append(node);
    setTimeout(() => {
      if (!node.isConnected) return;
      node.classList.add('is-leaving');
      setTimeout(() => {
        if (node.isConnected) node.remove();
      }, 200);
    }, tone === 'error' ? 6000 : 3800);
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
    element.textContent = String(message ?? '');
    element.hidden = false;
  }

  function clearDialogError(element) {
    if (!element) return;
    element.textContent = '';
    element.hidden = true;
  }

  function setDialogBusy(dialog, busy, primary) {
    if (!dialog) return;
    for (const button of dialog.querySelectorAll('.dlg-foot button')) {
      button.disabled = Boolean(busy);
    }
    if (primary && primary.isConnected) {
      if (busy) primary.setAttribute('aria-busy', 'true');
      else primary.removeAttribute('aria-busy');
    }
  }

  /* ------------------------------------------------------------------ */
  /* 渲染：通用                                                          */
  /* ------------------------------------------------------------------ */

  function emptyHtml(kind, title, sub, icon) {
    const cls = kind === 'error' ? 'empty-state empty-state--error' : 'empty-state';
    const glyph = icon || (kind === 'error' ? ICONS.warning : ICONS.inbox);
    return `<div class="${cls}">${glyph}<span class="empty-title">${esc(title)}</span><span class="empty-sub">${esc(sub)}</span></div>`;
  }

  function statusBadge(status) {
    const raw = String(status ?? '');
    const label = STATUS_LABELS[raw] || raw || '未知状态';
    const cls = ['badge', wpStatusClass(raw)].filter(Boolean).join(' ');
    return `<span class="${cls}">${esc(label)} <span class="badge-code">${esc(raw || 'UNKNOWN')}</span></span>`;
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
    return `<span class="${cls}">${esc(label)} <span class="badge-code">${esc(raw || 'UNKNOWN')}</span></span>`;
  }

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
      title = '全局急停已开启';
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
    if (dsh === 'online' || pi === 'online') return 'online';
    if (dsh === 'offline' || pi === 'offline') return 'offline';
    return 'unknown';
  }

  function bridgeBadgeDetail(summary) {
    const dsh = bridgeClientKind(summary, 'dsh_bridge');
    const pi = bridgeClientKind(summary, 'pi_bridge');
    const label = (kind) => (kind === 'online' ? '在线' : kind === 'offline' ? '离线' : '未知');
    return { dsh, pi, text: `DSH ${label(dsh)} · Pi ${label(pi)}` };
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
    if (label) label.textContent = detail.text;
    const note = $('#bridge-strip-note');
    const byClient = state.status && state.status.sse_subscribers_by_client && typeof state.status.sse_subscribers_by_client === 'object'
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

  function renderGlobalControl() {
    const button = $('#global-control');
    if (!button) return;
    const paused = Boolean(state.status && state.status.globally_paused === true);
    button.classList.toggle('btn--danger', !paused);
    button.classList.toggle('btn--primary', paused);
    button.textContent = paused ? '恢复运行' : '全局急停';
    button.title = paused ? '恢复全局自动流转' : '冻结全部自动流转';
    button.disabled = state.globalBusy;
    if (state.globalBusy) button.setAttribute('aria-busy', 'true');
    else button.removeAttribute('aria-busy');
  }

  function renderStats() {
    const summary = isObj(state.status) ? state.status : null;
    const initCounts = summary && isObj(summary.initiatives) ? summary.initiatives : null;

    const activeEl = $('#stat-active');
    const activeNote = $('#stat-active-note');
    const activeCount = initCounts ? toCount(initCounts.active) : null;
    if (activeEl) activeEl.textContent = activeCount === null ? '—' : formatNumber(activeCount);
    if (activeNote) {
      let note = '状态为 ACTIVE 的需求单';
      if (initCounts) {
        const paused = toCount(initCounts.paused) || 0;
        const total = toCount(initCounts.total);
        if (paused > 0) {
          note = `已急停 ${formatNumber(paused)} 个${total !== null ? ` · 共 ${formatNumber(total)} 个` : ''}`;
        } else if (total !== null) {
          note = `共 ${formatNumber(total)} 个需求单`;
        }
      }
      activeNote.textContent = note;
    }

    const openInitiatives = state.loadedOnce ? getOpenInitiatives() : [];
    const openIds = new Set();
    let capacity = 0;
    for (const initiative of openInitiatives) {
      const id = requireId(initiative.id);
      if (id !== null) openIds.add(id);
      const max = Number(initiative.max_concurrency);
      if (Number.isFinite(max) && max > 0) capacity += Math.trunc(max);
    }
    let occupied = 0;
    for (const pkg of state.packages) {
      const initiativeId = requireId(pkg.initiative_id);
      if (initiativeId !== null && openIds.has(initiativeId) && occupiesDeliverySlot(pkg)) occupied += 1;
    }

    const slotsEl = $('#stat-slots');
    if (slotsEl) slotsEl.textContent = state.loadedOnce ? `${formatNumber(occupied)}/${formatNumber(capacity)}` : '—';
    const slotsNote = $('#stat-slots-note');
    if (slotsNote) slotsNote.textContent = state.loadedOnce ? `未结需求单并发上限合计 ${formatNumber(capacity)}` : '占用槽位 / 并发上限';
    const slotsMeter = $('#stat-slots-meter');
    if (slotsMeter) {
      slotsMeter.setAttribute('aria-valuemax', String(capacity));
      slotsMeter.setAttribute('aria-valuenow', String(Math.min(occupied, capacity)));
      slotsMeter.classList.toggle('is-saturated', capacity > 0 && occupied >= capacity);
    }
    const slotsFill = $('#stat-slots-fill');
    if (slotsFill) {
      slotsFill.style.width = state.loadedOnce && capacity > 0
        ? `${Math.min(100, (occupied / capacity) * 100).toFixed(1)}%`
        : '0%';
    }

    const decisionsEl = $('#stat-decisions');
    if (decisionsEl) {
      const humanCount = openDecisionCount();
      decisionsEl.textContent = state.loadedOnce || summary ? formatNumber(humanCount) : '—';
    }
    const decisionsNote = $('#stat-decisions-note');
    if (decisionsNote) {
      const humanCount = openDecisionCount();
      const architectCount = architectDecisionCount();
      decisionsNote.textContent = `待主人拍板 ${formatNumber(humanCount)} · 审阅席处置中 ${formatNumber(architectCount)}`;
      decisionsNote.title = '待主人拍板 = owner_tier HUMAN 的 OPEN 裁决单；审阅席处置中 = owner_tier ARCHITECT 的 OPEN 裁决单，由审阅席先按权限处理';
    }

    const attention = attentionSnapshot();
    const attentionEl = $('#stat-attention');
    const attentionNote = $('#stat-attention-note');
    const openDecisions = attention.openDecisions === null ? 0 : attention.openDecisions;
    const attentionTotal = attention.known ? openDecisions + attention.near : openDecisions;
    if (attentionEl) attentionEl.textContent = state.loadedOnce || summary ? formatNumber(attentionTotal) : '—';
    if (attentionNote) {
      const nearText = attention.known
        ? `Token ≥75% 临近轮转 ${formatNumber(attention.near)}`
        : '切到「运行中」看 Token 水位';
      attentionNote.textContent = `待主人拍板 ${formatNumber(openDecisions)} · 审阅席处置中 ${formatNumber(attention.architect)} · ${nearText}`;
      attentionNote.title = '需要关注 = 待主人拍板 OPEN 数量 + Token 用量 ≥75% 的临近轮转工作包；审阅席处置中的技术事项不要求主人介入';
    }
    renderSseTooltip();
  }

  function attentionSnapshot() {
    const summary = isObj(state.status) ? state.status : null;
    const decisions = summary && isObj(summary.decisions) ? summary.decisions : null;
    let openDecisions = decisions ? toCount(decisions.open_human) : null;
    if (openDecisions === null && decisions) openDecisions = toCount(decisions.open);
    if (openDecisions === null && state.loadedOnce) openDecisions = splitDecisions().human.length;
    const architect = decisions ? (toCount(decisions.open_architect) || 0) : (state.loadedOnce ? splitDecisions().architect.length : 0);
    let near = 0;
    for (const entry of state.sessions instanceof Map ? state.sessions.values() : []) {
      if (!entry) continue;
      const latest = entry.latest || null;
      const used = latest ? Math.max(0, Number(latest.token_used) || 0) : 0;
      const level = tokenLevel(used);
      if (level === 'warn' || level === 'critical' || level === 'rotate' || entry.shouldRotate === true) near += 1;
    }
    return { openDecisions, architect, near, known: state.sessionsLoaded === true };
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

  function renderTabCounts() {
    const countEl = $('#tab-decisions-count');
    if (countEl) countEl.textContent = formatNumber(openDecisionCount());
    const button = $('#tab-btn-decisions');
    if (button) button.title = `待主人拍板 ${formatNumber(openDecisionCount())} · 审阅席处置中 ${formatNumber(architectDecisionCount())}`;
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
    if (state.activeTab === 'running') renderAll();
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
        container.innerHTML = emptyHtml('error', '无法加载需求单', state.initialError);
        if (meta) meta.textContent = '—';
      } else {
        container.innerHTML = emptyHtml('loading', '正在加载需求单…', '读取活跃需求单与工作包进度。');
        if (meta) meta.textContent = '—';
      }
      return;
    }

    const open = getOpenInitiatives();
    if (meta) meta.textContent = `${formatNumber(open.length)} 个未结需求单`;
    if (!open.length) {
      container.innerHTML = emptyHtml('empty', '暂无活跃需求单', '所有需求单都已收口或取消；新建需求单后会显示在这里。');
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
      return `<article class="init-card" data-initiative-id="${esc(rawId)}">
        <div class="init-top">
          <span class="init-code">${esc(code)}</span>
          ${initiativeStatusBadge(initiative.status, globallyPaused)}
        </div>
        <h3 class="init-title">${esc(title)}</h3>
        <div class="init-progress">
          <div class="meter" role="progressbar" aria-label="需求单 ${esc(code)} 完成度" aria-valuemin="0" aria-valuemax="${total}" aria-valuenow="${done}"><span style="width:${pct.toFixed(2)}%"></span></div>
          <span class="init-progress-text" title="已收口统计 DONE 与 CANCELLED 终态；完成度 ${esc(pctText)}">已收口 ${formatNumber(done)} / 共 ${formatNumber(total)} 个工作包 · ${esc(pctText)}</span>
        </div>
      </article>`;
    }).join('');
  }

  /* ------------------------------------------------------------------ */
  /* 渲染：待裁决单                                                      */
  /* ------------------------------------------------------------------ */

  function decisionActionClass(action) {
    if (action === 'CANCEL_WORK_PACKAGE') return 'btn btn--sm btn--danger-ghost';
    if (action === 'APPROVE_HIGH_RISK') return 'btn btn--sm btn--warn-ghost';
    if (action === 'UPDATE_BLUEPRINT' || action === 'RESET_RETRIES_AND_CONTINUE') return 'btn btn--sm btn--primary';
    return 'btn btn--sm';
  }

  function packageLabelOf(decision) {
    const pkgId = requireId(decision.work_package_id);
    const pkg = pkgId !== null ? state.packageMap.get(pkgId) : null;
    if (!pkg) return pkgId !== null ? `工作包 #${pkgId}` : `工作包 #${String(decision.work_package_id ?? '?')}`;
    const code = hasText(pkg.code) ? pkg.code : `#${pkgId}`;
    return hasText(pkg.title) ? `${code} · ${pkg.title}` : code;
  }

  function normalizeOptionEffects(value) {
    const effects = [];
    if (!value) return effects;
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
    const label = effects.length ? '选项后果说明' : '备选方案';
    if (!options.length && !effects.length) {
      return `<div class="dec-extra-body"><span class="field-label">${esc(label)}</span><p>未提供备选方案与后果说明。</p></div>`;
    }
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

  function renderDecisionCard(decision) {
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

    const fallbackCode = hasText(decision.code) ? decision.code : `裁决单 #${String(rawId)}`;
    const title = pkgTitle || fallbackCode;
    const code = hasText(decision.code) ? decision.code : (pkgCode || `#${String(rawId)}`);

    const pkgLine = pkg
      ? `<span class="dec-pkg-label">关联工作包</span><span class="dec-pkg-code mono">${esc(pkgCode || `#${pkgId}`)}</span>${pkgTitle ? `<span class="dec-pkg-title">${esc(pkgTitle)}</span>` : ''}`
      : `<span class="dec-pkg-label">关联工作包</span><span class="dec-pkg-code mono">${esc(pkgId !== null ? `#${pkgId}` : `#${String(decision.work_package_id ?? '?')}`)}</span><span class="dec-pkg-title">未找到对应工作包</span>`;

    const backgroundRaw = typeof decision.background === 'string' ? decision.background : '';
    const backgroundText = hasText(backgroundRaw) ? backgroundRaw : '未提供阻塞背景。';
    const expanded = state.expandedDecisions.has(key);
    const collapsible = hasText(backgroundRaw) && (backgroundRaw.length > 80 || backgroundRaw.includes('\n'));
    const safeBgId = `dec-bg-${String(rawId).replace(/[^a-zA-Z0-9_-]/g, '_') || 'x'}`;

    const adviceLabel = adviceLabelFor(decision);
    const advice = hasText(decision.architect_advice)
      ? decision.architect_advice
      : (adviceLabel === '审阅席建议' ? '审阅席尚未给出建议。' : '系统尚未给出提示。');

    const briefHtml = brief
      ? `<div class="dec-brief">
          <p><strong>发生了什么：</strong>${esc(hasText(brief.summary) ? brief.summary : backgroundText)}</p>
          <p><strong>影响范围：</strong>${esc(hasText(brief.impact) ? brief.impact : '未说明影响范围。')}</p>
          <p><strong>为什么需要你拍板：</strong>${esc(hasText(brief.why_human) ? brief.why_human : '需要主人确认后才能继续。')}</p>
        </div>`
      : `<div class="dec-bg-block">
          <span class="field-label">阻塞背景</span>
          <p class="dec-bg${expanded ? ' is-expanded' : ''}" id="${safeBgId}" title="${esc(backgroundRaw)}">${esc(backgroundText)}</p>
          ${collapsible ? `<button type="button" class="link-btn" data-action="toggle-bg" data-decision-id="${idAttr}" aria-expanded="${expanded ? 'true' : 'false'}" aria-controls="${safeBgId}">${expanded ? '收起' : '展开全文'}</button>` : ''}
        </div>`;

    const rawEvidence = hasText(decision.raw_evidence)
      ? `<details class="dec-extra dec-raw"><summary>原始证据 raw_evidence</summary><pre class="dec-pre">${esc(decision.raw_evidence)}</pre></details>`
      : '';

    const actions = Array.isArray(DECISION_ACTIONS[kindRaw]) ? DECISION_ACTIONS[kindRaw] : [];
    const busy = state.busyDecisions.has(key);
    const recommendedAction = typeof decision.recommended_action === 'string' && actions.includes(decision.recommended_action)
      ? decision.recommended_action
      : null;
    const actionHtml = actions.length
      ? actions.map((action) => {
        const label = ACTION_LABELS[action] || action;
        const recommended = recommendedAction === action;
        const tag = recommended ? ' <span class="recommended-tag">推荐</span>' : '';
        return `<button type="button" class="${decisionActionClass(action)}${recommended ? ' is-recommended' : ''}" data-action="resolve" data-decision-id="${idAttr}" data-resolution="${esc(action)}"${recommended ? ' data-recommended="true"' : ''}${busy ? ' disabled' : ''}>${esc(label)}${tag}</button>`;
      }).join('')
      : '<p class="dec-note">未知裁决类型，暂无法在面板批复。</p>';

    const draft = state.draftComments.has(key) ? state.draftComments.get(key) : '';

    const tierBadge = tier === 'HUMAN'
      ? '<span class="tier-badge tier-badge--human" title="owner_tier=HUMAN：需要主人拍板">待主人拍板 <span class="kind-code">HUMAN</span></span>'
      : '<span class="tier-badge tier-badge--architect" title="owner_tier=ARCHITECT：审阅席先在权限内处置">审阅席处置中 <span class="kind-code">ARCHITECT</span></span>';

    let footerHtml = '';
    if (tier === 'ARCHITECT' && !takeover) {
      footerHtml = `<p class="dec-note">该事项由审阅席优先处置（ARCHITECT），通常无需主人介入；如审阅席未及时处理，可由主人直接接管裁决。</p>
        <div class="dec-actions"><button type="button" class="btn btn--sm btn--warn-ghost" data-action="takeover" data-decision-id="${idAttr}" aria-expanded="false">由主人接管裁决</button></div>`;
    } else {
      const takeoverNote = takeover
        ? `<p class="dec-note dec-note--takeover">已切换为主人接管：批复会以主人身份提交并写入裁决记录。</p><div class="dec-actions"><button type="button" class="btn btn--xs" data-action="takeover" data-decision-id="${idAttr}" aria-expanded="true">交还审阅席</button></div>`
        : '';
      footerHtml = `${takeoverNote}
        <textarea class="dec-comment" data-role="decision-comment" data-decision-id="${idAttr}" rows="2" placeholder="批注（可选；指令批示必填）" aria-label="批注（裁决单 ${esc(code)}）"${busy ? ' disabled' : ''}>${esc(draft)}</textarea>
        <div class="dec-actions">${actionHtml}</div>`;
    }

    return `<article class="decision-card${knownKind ? ` kind-${kindRaw.toLowerCase()}` : ''}${tier === 'ARCHITECT' ? ' decision-card--architect' : ' decision-card--human'}" data-decision-id="${idAttr}" data-owner-tier="${tier}">
      <div class="dec-head">
        ${tierBadge}
        <span class="kind-badge">${esc(kindLabel)} <span class="kind-code">${esc(kindRaw || 'UNKNOWN')}</span></span>
        <span class="dec-code">${esc(code)}</span>
        <span class="dec-id">#${esc(rawId)}</span>
      </div>
      <h3 class="dec-title">${esc(title)}</h3>
      <div class="dec-pkg">${pkgLine}</div>
      <button type="button" class="link-btn dec-main-link" data-action="open-decision-main" data-decision-id="${idAttr}" title="在主窗口定位并展开该裁决单">在主窗口查看裁决 →</button>
      ${briefHtml}
      <div class="dec-extra dec-static">
        ${renderPanelOptions(decision, brief)}
        <div class="dec-extra-body">
          <p><strong>${esc(adviceLabel)}：</strong>${esc(advice)}</p>
        </div>
      </div>
      ${rawEvidence}
      ${footerHtml}
    </article>`;
  }

  function renderDecisions() {
    const list = $('#decisions-list');
    const meta = $('#decisions-meta');
    if (!list) return;

    if (!state.loadedOnce) {
      if (state.initialError) {
        list.innerHTML = emptyHtml('error', '无法加载待裁决单', state.initialError);
        if (meta) meta.textContent = '—';
      } else {
        list.innerHTML = emptyHtml('loading', '正在加载待裁决单…', '读取 OPEN 裁决单与关联工作包。');
        if (meta) meta.textContent = '—';
      }
      return;
    }

    const { human, architect } = splitDecisions();
    if (meta) meta.textContent = `待主人拍板 ${formatNumber(human.length)} 张 · 审阅席处置中 ${formatNumber(architect.length)} 张`;
    const humanCards = human.length
      ? human.map(renderDecisionCard).join('')
      : `<div class="dec-group-empty">${architect.length ? '当前没有需要主人拍板的事项；审阅席正在自行处置技术事项。' : '五类红线当前均无待批事项，无需主人介入。'}</div>`;
    const architectExpanded = Boolean(state.architectExpanded) && architect.length > 0;
    const architectCards = architect.length
      ? (architectExpanded ? architect.map(renderDecisionCard).join('') : '')
      : '<div class="dec-group-empty">审阅席当前没有待处置的技术事项。</div>';
    list.innerHTML = `<section class="dec-group dec-group--human" aria-label="待主人拍板">
      <header class="dec-group-head">
        <span class="tier-badge tier-badge--human">待主人拍板 <span class="kind-code">HUMAN</span></span>
        <span class="dec-group-count">${formatNumber(human.length)}</span>
        <span class="dec-group-hint">置顶：需要主人拍板或放行的事项</span>
      </header>
      <div class="dec-group-cards">${humanCards}</div>
    </section>
    <section class="dec-group dec-group--architect${architectExpanded ? ' is-expanded' : ''}" aria-label="审阅席处置中">
      <button type="button" class="dec-group-toggle" data-action="toggle-architect-group" aria-expanded="${architectExpanded ? 'true' : 'false'}" aria-controls="architect-decisions"${architect.length ? '' : ' disabled'}>
        <span class="dec-group-caret" aria-hidden="true">${ICONS.chevronDown}</span>
        <span class="tier-badge tier-badge--architect">审阅席处置中 <span class="kind-code">ARCHITECT</span></span>
        <span class="dec-group-count">${formatNumber(architect.length)}</span>
        <span class="dec-group-hint">审阅席先在权限内处置，通常无需主人介入</span>
        <span class="dec-group-toggle-label">${architect.length ? (architectExpanded ? '收起' : '展开') : '无'}</span>
      </button>
      <div id="architect-decisions" class="dec-group-cards"${architectExpanded ? '' : ' hidden'}>${architectCards}</div>
    </section>`;
  }

  /* ------------------------------------------------------------------ */
  /* 渲染：运行中工作包                                                  */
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
    const badgeCls = ['badge', wpStatusClass(rawStatus)].filter(Boolean).join(' ');
    const pausedFromRaw = String(pkg.paused_from ?? '');
    const pauseSource = isPaused && hasText(STATUS_LABELS[pausedFromRaw])
      ? `<span class="wp-substate">暂停自「${esc(STATUS_LABELS[pausedFromRaw])}」</span>`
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

    const controlLabel = isPaused ? '恢复' : '急停';
    const controlIcon = isPaused ? ICONS.play : ICONS.pause;
    const controlClass = isPaused ? 'btn btn--xs btn--primary' : 'btn btn--xs btn--danger-ghost';
    const controlTitle = isPaused ? '恢复该工作包' : '单包急停';
    const control = `<button type="button" class="${controlClass}" data-action="pkg-control" data-package-id="${idAttr}" title="${controlTitle}"${busy || id === null ? ' disabled' : ''}>${controlIcon}<span>${controlLabel}</span></button>`;

    return `<article class="wp-card${rotateWarning ? ' has-rotate' : ''}" data-package-id="${idAttr}">
      <div class="wp-head">
        <span class="wp-code">${esc(code)}</span>
        <span class="${badgeCls}">${esc(STATUS_LABELS[rawStatus] || rawStatus || '未知状态')} <span class="badge-code">${esc(rawStatus || 'UNKNOWN')}</span></span>
      </div>
      <h3 class="wp-title">${esc(title)}</h3>
      <div class="wp-meta">
        <span class="wp-init" title="所属需求单">${esc(initiativeLabel)}</span>
        ${pauseSource}
        <button type="button" class="link-btn wp-main-link" data-action="open-package-main" data-package-id="${idAttr}" title="在主窗口打开该工作包的会话链">主窗口查看 →</button>
      </div>
      ${sessionHtml}
      <div class="wp-foot">
        <span class="wp-foot-note">${busy ? '正在提交操作…' : '可单独急停或恢复'}</span>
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
        list.innerHTML = emptyHtml('error', '无法加载运行中工作包', state.initialError);
        if (meta) meta.textContent = '—';
      } else {
        list.innerHTML = emptyHtml('loading', '正在加载运行中工作包…', '读取工作包状态与会话链。');
        if (meta) meta.textContent = '—';
      }
      return;
    }

    const running = getRunningPackages();
    if (meta) meta.textContent = `${formatNumber(running.length)} 个在途工作包`;
    if (!running.length) {
      list.innerHTML = emptyHtml('empty', '暂无运行中的工作包', '所有工作包都已收口或取消；调度启动后会出现在这里。', ICONS.check);
      return;
    }
    list.innerHTML = running.map(renderRunningCard).join('');
  }

  function renderAll() {
    renderStatusPill();
    renderBridgeBadge();
    renderGlobalControl();
    renderStats();
    renderTabCounts();
    applyTabs();
    // 只重绘当前可见 Tab；隐藏 Tab 的 innerHTML 留在原处，切回来时再渲染最新 state。
    if (state.activeTab === 'overview') {
      renderInitiativesList();
    } else if (state.activeTab === 'decisions') {
      renderDecisions();
    } else if (state.activeTab === 'running') {
      renderRunningTab();
    }
    updateBanner();
    renderSseTooltip();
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
      const nodes = card.querySelectorAll('button[data-action="resolve"], textarea[data-role="decision-comment"]');
      for (const node of nodes) {
        if (!(node instanceof HTMLButtonElement || node instanceof HTMLTextAreaElement)) continue;
        node.disabled = Boolean(disabled);
        if (node instanceof HTMLButtonElement) {
          if (disabled) node.setAttribute('aria-busy', 'true');
          else node.removeAttribute('aria-busy');
        }
      }
    }
  }

  async function submitResolution(decision, action, comment, options = {}) {
    const errorTarget = options.errorTarget || null;
    const fail = (message) => {
      const ownerDialog = errorTarget && errorTarget.closest ? errorTarget.closest('dialog') : null;
      if (errorTarget && ownerDialog && ownerDialog.open) showDialogError(errorTarget, message);
      else toast(message, 'error');
      return false;
    };

    const id = requireId(decision && decision.id);
    if (id === null) return fail('裁决单标识无效，无法提交批复。');
    const key = decisionKey(decision.id);
    if (state.busyDecisions.has(key)) return false;

    const payload = { action };
    const trimmedComment = typeof comment === 'string' ? comment.trim() : '';
    if (trimmedComment) payload.comment = trimmedComment;

    if (action === 'DIRECTIVE' && !trimmedComment) return fail('指令批示必须填写批注内容。');
    if (action === 'UPDATE_BLUEPRINT') {
      const markdown = typeof options.blueprintMarkdown === 'string' ? options.blueprintMarkdown : '';
      if (!markdown.trim()) return fail('新蓝图正文不能为空。');
      payload.blueprint_markdown = markdown;
    }

    state.busyDecisions.add(key);
    setDecisionBusyDom(decision.id, true);
    try {
      await api(`/api/decisions/${encodeURIComponent(String(id))}/resolve`, { method: 'POST', body: payload });
      state.draftComments.delete(key);
      state.expandedDecisions.delete(key);
      toast(`已提交批复：${ACTION_LABELS[action] || action}。`, 'success');
      await refreshAll();
      return true;
    } catch (error) {
      return fail(`提交失败：${errorMessage(error)}`);
    } finally {
      state.busyDecisions.delete(key);
      setDecisionBusyDom(decision.id, false);
    }
  }

  async function handleResolveClick(trigger) {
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

    const card = trigger.closest('.decision-card');
    const textarea = card ? card.querySelector('[data-role="decision-comment"]') : null;
    const comment = textarea instanceof HTMLTextAreaElement ? String(textarea.value ?? '') : '';

    if (action === 'DIRECTIVE' && !comment.trim()) {
      if (textarea instanceof HTMLTextAreaElement) {
        textarea.classList.add('is-invalid');
        textarea.setAttribute('aria-invalid', 'true');
        textarea.focus();
      }
      toast('指令批示必须填写批注内容。', 'error');
      return;
    }

    if (action === 'UPDATE_BLUEPRINT') {
      await openBlueprintDialog(decision, comment);
      return;
    }
    if (action === 'CANCEL_WORK_PACKAGE' || action === 'APPROVE_HIGH_RISK') {
      openConfirmDialog(decision, action, comment);
      return;
    }
    await submitResolution(decision, action, comment, {});
  }

  function openConfirmDialog(decision, action, comment) {
    const dialog = $('#confirm-dialog');
    if (!dialog) return;
    const trimmedComment = comment.trim();
    confirmCtx = { decision, action, comment: trimmedComment, busy: false };

    const kindRaw = String(decision.kind ?? '');
    const kindLabel = DECISION_KIND_LABELS[kindRaw] || kindRaw || '未知红线';
    const code = hasText(decision.code) ? decision.code : `#${String(decision.id ?? '')}`;
    const isCancel = action === 'CANCEL_WORK_PACKAGE';
    const heading = isCancel ? '确认取消工作包' : '确认放行高风险';
    const copyText = isCancel
      ? '取消后工作包将转为 CANCELLED，不能通过正常流转恢复；该裁决单随之关闭。'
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
        <div class="dlg-error" data-role="dialog-error" hidden></div>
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
        closeDialog(dialog);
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
        <div class="dlg-error" data-role="dialog-error" hidden></div>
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
      renderBlueprintError(dialog, ctx, errorMessage(error));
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
      } else if (dialog.open) {
        setDialogBusy(dialog, false, trigger);
      }
    }
  }

  /* ------------------------------------------------------------------ */
  /* 操作：全局 / 单包 / 宿主                                            */
  /* ------------------------------------------------------------------ */

  async function performGlobalControl() {
    if (state.globalBusy) return;
    const paused = Boolean(state.status && state.status.globally_paused === true);
    state.globalBusy = true;
    renderGlobalControl();
    try {
      await api(paused ? '/api/control/resume' : '/api/control/pause', { method: 'POST' });
      toast(paused ? '已恢复全局运行。' : '已全局急停：自动流转已冻结。', paused ? 'success' : 'info');
      await refreshAll();
    } catch (error) {
      toast(`操作失败：${errorMessage(error)}`, 'error');
    } finally {
      state.globalBusy = false;
      renderGlobalControl();
    }
  }

  async function performPackageControl(packageId, paused, trigger) {
    const id = requireId(packageId);
    if (id === null) {
      toast('工作包标识无效，无法操作。', 'error');
      return;
    }
    if (state.busyPackages.has(id)) return;
    const pkg = state.packageMap.get(id);
    const code = pkg && hasText(pkg.code) ? pkg.code : `#${id}`;
    state.busyPackages.add(id);
    if (trigger instanceof HTMLButtonElement) {
      trigger.disabled = true;
      trigger.setAttribute('aria-busy', 'true');
    }
    renderRunningTab();
    try {
      await api(`/api/work-packages/${encodeURIComponent(String(id))}/${paused ? 'pause' : 'resume'}`, { method: 'POST' });
      toast(paused ? `工作包 ${code} 已急停。` : `工作包 ${code} 已恢复。`, paused ? 'info' : 'success');
      await refreshAll();
    } catch (error) {
      toast(`操作失败：${errorMessage(error)}`, 'error');
    } finally {
      state.busyPackages.delete(id);
      renderRunningTab();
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
  /* 事件委托                                                            */
  /* ------------------------------------------------------------------ */

  function handleAction(trigger) {
    const action = trigger.dataset.action;
    switch (action) {
      case 'switch-tab':
        switchTab(trigger.dataset.tab);
        break;
      case 'global-control':
        fire(performGlobalControl());
        break;
      case 'refresh':
        if (state.refreshing) return;
        fire(refreshAll({ manual: true }));
        break;
      case 'toggle-bg': {
        const key = decisionKey(trigger.dataset.decisionId);
        if (state.expandedDecisions.has(key)) state.expandedDecisions.delete(key);
        else state.expandedDecisions.add(key);
        renderDecisions();
        break;
      }
      case 'toggle-architect-group':
        state.architectExpanded = !state.architectExpanded;
        renderDecisions();
        break;
      case 'takeover': {
        const id = requireId(trigger.dataset.decisionId);
        const key = decisionKey(trigger.dataset.decisionId);
        const decision = id !== null ? findDecisionById(id) : null;
        if (!decision || decisionTier(decision) !== 'ARCHITECT') break;
        if (state.ownerTakeover.has(key)) state.ownerTakeover.delete(key);
        else state.ownerTakeover.add(key);
        renderDecisions();
        break;
      }
      case 'resolve':
        fire(handleResolveClick(trigger));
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
      case 'toggle-theme':
        toggleTheme();
        break;
      case 'quit':
        handleQuit();
        break;
      case 'dialog-cancel': {
        const which = trigger.dataset.dialog;
        closeDialog(which === 'blueprint' ? $('#blueprint-dialog') : $('#confirm-dialog'));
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
      const trigger = target.closest('[data-action]');
      if (!trigger || trigger.disabled) return;
      handleAction(trigger);
    });

    document.addEventListener('input', (event) => {
      const target = event.target;
      if (!(target instanceof HTMLElement)) return;
      if (target.matches('[data-role="decision-comment"]')) {
        const key = decisionKey(target.dataset.decisionId);
        state.draftComments.set(key, target.value);
        target.classList.remove('is-invalid');
        target.removeAttribute('aria-invalid');
        return;
      }
      if (target.matches('[data-role="blueprint-input"]')) {
        target.classList.remove('is-invalid');
        const dialog = target.closest('dialog');
        const errorEl = dialog ? dialog.querySelector('[data-role="dialog-error"]') : null;
        if (errorEl) clearDialogError(errorEl);
      }
    });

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

    window.addEventListener('load', applyHostInfo);
    window.addEventListener('focus', autoRefreshOnReturn);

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
      if (!state.loadedOnce) state.initialError = errorMessage(error);
      else state.syncError = errorMessage(error);
      renderAll();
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
    bindEvents();
    setConnection('connecting', '连接中');
    renderAll();
    fire(bootSequence());
  }

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot);
  else boot();
})();
