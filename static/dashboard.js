let wsReconnectTimeout;

const CONFIG = {
  MAX_LOGS: 500,
  LOGS_TO_SHOW: 100,
  WS_RECONNECT_DELAY: 2000,
  COPY_FEEDBACK_DURATION: 1000,
  DEFAULT_POLL_INTERVAL: 5000,
  STALE_AFTER_MS: 15000,
  FILTER_DEBOUNCE_MS: 250,
};

function withAuthOptions(options = {}) {
  return { ...options, credentials: options.credentials || 'same-origin' };
}

function escapeHtml(value) {
  return String(value ?? '').replace(/[&<>"']/g, ch => ({
    '&': '&amp;',
    '<': '&lt;',
    '>': '&gt;',
    '"': '&quot;',
    "'": '&#39;',
  })[ch]);
}

function pathSegment() {
  return window.location.pathname.split('/').filter(Boolean).pop() || '';
}

function isU32(value) {
  return /^\d+$/.test(value) && Number(value) <= 0xffffffff;
}

function redirectToLogin() {
  location.href = `/login?next=${encodeURIComponent(location.pathname + location.search)}`;
}

async function logout() {
  try {
    await fetch('/logout', { method: 'POST', credentials: 'same-origin' });
  } catch (_) {}
  location.reload();
}

function initNavbar() {
  for (const item of document.querySelectorAll('.navbar-item')) {
    if (item.getAttribute('href') === location.pathname) {
      item.setAttribute('aria-current', 'page');
    }
  }

  document.getElementById('navbar-logout')?.addEventListener('click', logout);
}

document.addEventListener('DOMContentLoaded', initNavbar);

function initTabs(root) {
  const key = `tab:${location.pathname}`;
  const buttons = [...root.querySelectorAll('[data-tab]')];
  const panels = [...root.querySelectorAll('[data-tab-panel]')];

  function select(name) {
    for (const button of buttons) button.classList.toggle('active', button.dataset.tab === name);
    for (const panel of panels) panel.classList.toggle('hidden', panel.dataset.tabPanel !== name);
    localStorage.setItem(key, name);
  }

  for (const button of buttons) {
    button.addEventListener('click', () => select(button.dataset.tab));
  }

  const saved = localStorage.getItem(key);
  const initial = buttons.some(button => button.dataset.tab === saved)
    ? saved
    : buttons[0]?.dataset.tab;
  if (initial) select(initial);
}

document.addEventListener('DOMContentLoaded', () => {
  document.querySelectorAll('[data-tabs]').forEach(initTabs);
});

const copyTimers = new WeakMap();

document.addEventListener('click', async (e) => {
  const el = e.target.closest('.copyable');
  if (!el) return;
  const full = el.dataset.full;
  if (!full) return;
  if (el.tagName === 'A') {
    if (e.metaKey || e.ctrlKey || e.shiftKey) return;
    e.preventDefault();
  }
  try {
    await navigator.clipboard.writeText(full);
    if (!el.dataset.formatted) el.dataset.formatted = el.textContent;
    clearTimeout(copyTimers.get(el));
    el.textContent = 'Copied!';
    el.classList.add('copied');
    copyTimers.set(el, setTimeout(() => {
      el.textContent = el.dataset.formatted;
      el.classList.remove('copied');
      copyTimers.delete(el);
    }, CONFIG.COPY_FEEDBACK_DURATION));
  } catch (err) {
    console.error('Copy failed:', err);
  }
});

async function copyToClipboard(text, statusEl) {
  try {
    await navigator.clipboard.writeText(text);
    if (statusEl) statusEl.textContent = 'Copied to clipboard';
  } catch (err) {
    console.error('Copy failed:', err);
  }
}

const logState = {
  paused: false,
  allLogs: [],
  pausedLogs: [],
  ws: null,
};

function createLogLine(level, text) {
  const line = document.createElement('div');
  const lvl = document.createElement('span');
  lvl.className = 'log-' + level.trim().toLowerCase();
  lvl.textContent = level;
  line.appendChild(lvl);
  line.appendChild(document.createTextNode(' ' + text));
  return line;
}

let logRenderQueued = false;
let logRenderDirty = false;

function scheduleRenderLogs() {
  logRenderDirty = true;
  if (logRenderQueued) return;
  logRenderQueued = true;
  requestAnimationFrame(() => {
    logRenderQueued = false;
    if (!logRenderDirty) return;
    const logsEl = document.getElementById('logs');
    if (logsEl?.classList.contains('hidden')) return;
    logRenderDirty = false;
    renderLogs();
  });
}

function renderLogs() {
  const logsEl = document.getElementById('logs');
  const filterInput = document.getElementById('log-filter');
  if (!logsEl) return;

  const filter = filterInput?.value?.toLowerCase() || '';
  const source = logState.paused ? logState.pausedLogs : logState.allLogs;

  const fragment = document.createDocumentFragment();
  let count = 0;
  for (let i = source.length - 1; i >= 0 && count < CONFIG.LOGS_TO_SHOW; i--) {
    const log = source[i];
    if (filter && !(log.level + ' ' + log.text).toLowerCase().includes(filter)) continue;
    fragment.prepend(createLogLine(log.level, log.text));
    count++;
  }

  logsEl.innerHTML = '';
  logsEl.appendChild(fragment);

  if (!logState.paused) {
    logsEl.scrollTop = logsEl.scrollHeight;
  }
}

function connectWs() {
  const logsEl = document.getElementById('logs');
  if (!logsEl) return;

  if (logState.ws) {
    logState.ws.onclose = null;
    logState.ws.onerror = null;
    logState.ws.onmessage = null;
    logState.ws.close();
  }

  const levelToggle = document.getElementById('log-level-toggle');
  const levelOptions = document.getElementById('log-level-options');

  const protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
  const ws = new WebSocket(`${protocol}//${location.host}/ws/logs`);
  let opened = false;
  logState.ws = ws;

  ws.onopen = () => {
    opened = true;
  };

  ws.onmessage = (e) => {
    const [level, ...rest] = e.data.split('\t');
    const text = rest.join('\t');
    if (level === 'level') {
      if (levelToggle) levelToggle.textContent = text.toUpperCase();
      if (levelOptions) levelOptions.classList.add('hidden');
      return;
    }
    logState.allLogs.push({ level, text });
    if (logState.allLogs.length > CONFIG.MAX_LOGS) {
      logState.allLogs.splice(0, logState.allLogs.length - CONFIG.MAX_LOGS);
    }
    if (!logState.paused) scheduleRenderLogs();
  };
  ws.onerror = () => ws.close();
  ws.onclose = () => {
    if (logState.ws !== ws) return;
    if (!opened) {
      logState.ws = null;
      return;
    }
    clearTimeout(wsReconnectTimeout);
    wsReconnectTimeout = setTimeout(connectWs, CONFIG.WS_RECONNECT_DELAY);
  };

  document.querySelectorAll('.log-level').forEach(btn => {
    btn.onclick = () => {
      if (logState.ws?.readyState === WebSocket.OPEN) {
        logState.ws.send('set-level:' + btn.dataset.level);
      }
    };
  });
}

function initLogs() {
  const showBtn = document.getElementById('log-show');
  const hideBtn = document.getElementById('log-hide');
  const controls = document.getElementById('log-controls');
  const logs = document.getElementById('logs');
  const pauseBtn = document.getElementById('log-pause');
  const filterInput = document.getElementById('log-filter');
  const clearBtn = document.getElementById('log-clear');
  const levelToggle = document.getElementById('log-level-toggle');
  const levelOptions = document.getElementById('log-level-options');
  if (!logs) return;

  pauseBtn?.addEventListener('click', () => {
    logState.paused = !logState.paused;
    pauseBtn.textContent = logState.paused ? 'Resume' : 'Pause';
    pauseBtn.className = logState.paused ? 'paused' : '';
    if (logState.paused) {
      logState.pausedLogs = [...logState.allLogs];
    } else {
      renderLogs();
    }
  });

  filterInput?.addEventListener('input', renderLogs);

  clearBtn?.addEventListener('click', () => {
    logState.allLogs = [];
    logState.pausedLogs = [];
    if (filterInput) filterInput.value = '';
    renderLogs();
  });

  levelToggle?.addEventListener('click', () => {
    levelOptions?.classList.toggle('hidden');
  });

  document.addEventListener('click', (e) => {
    if (levelOptions && !levelOptions.classList.contains('hidden')
        && !e.target.closest('#log-level-controls')) {
      levelOptions.classList.add('hidden');
    }
  });

  showBtn?.addEventListener('click', () => {
    showBtn.classList.add('hidden');
    controls?.classList.remove('hidden');
    logs.classList.remove('hidden');
    logRenderDirty = false;
    renderLogs();
  });

  hideBtn?.addEventListener('click', () => {
    showBtn?.classList.remove('hidden');
    controls?.classList.add('hidden');
    logs.classList.add('hidden');
  });

  connectWs();
}

const SI_PREFIXES = ['', 'K', 'M', 'G', 'T', 'P', 'E', 'Z', 'Y'];

function formatDifficulty(d) {
  if (d === null || d === undefined) return null;
  if (d < 1) {
    return d.toFixed(8).replace(/\.?0+$/, '');
  }
  const i = Math.min(Math.floor(Math.log10(d) / 3), SI_PREFIXES.length - 1);
  const scaled = d / Math.pow(10, i * 3);
  const truncated = Math.floor(scaled * 100) / 100;
  return truncated.toFixed(2) + SI_PREFIXES[i];
}

function formatSi(v, unit) {
  if (v === null || v === undefined) return null;
  if (v < 1) return '0 ' + unit;
  const i = Math.max(0, Math.min(Math.floor(Math.log10(v) / 3), SI_PREFIXES.length - 1));
  const scaled = v / Math.pow(1000, i);
  const truncated = Math.floor(scaled * 100) / 100;
  const suffix = SI_PREFIXES[i] + unit;
  return truncated.toFixed(2) + (suffix ? ' ' + suffix : '');
}

function formatHashrate(h) { return formatSi(h, 'H/s'); }
function formatHashDays(v) { return formatSi(v, 'Hd'); }
function formatHashWork(v) {
  if (v === null || v === undefined) return null;
  return v < 1 ? formatDifficulty(v) : formatSi(v, '');
}

function formatTimestamp(ts) {
  if (ts === null || ts === undefined) return '-';
  return new Date(ts * 1000).toLocaleString();
}

function formatAmount(value) {
  if (value === null || value === undefined) return '-';
  return typeof value === 'number' ? `${value} sats` : String(value);
}

function parseSi(s, units) {
  s = s.trim();
  for (const u of units) {
    if (s.endsWith(u)) s = s.slice(0, -u.length).trim();
  }
  for (let i = SI_PREFIXES.length - 1; i > 0; i--) {
    const p = SI_PREFIXES[i];
    if (s.endsWith(p) || s.endsWith(p.toLowerCase())) {
      const num = parseFloat(s.slice(0, -p.length));
      if (isNaN(num) || num < 0) return null;
      return num * Math.pow(1000, i);
    }
  }
  const num = parseFloat(s);
  if (isNaN(num) || num < 0) return null;
  return num;
}

function parseHashDays(s) { return parseSi(s, ['Hd']); }
function parseHashRate(s) { return parseSi(s, ['H/s', 'H']); }

function formatTruncated(n) {
  if (n === null || n === undefined) return '-';
  if (Math.abs(n) < 0.005) return '0.00';
  const truncated = Math.floor(n * 100) / 100;
  return truncated.toLocaleString(undefined, { minimumFractionDigits: 2, maximumFractionDigits: 2 });
}

function rejectionPct(accepted, rejected) {
  const total = (accepted || 0) + (rejected || 0);
  return total > 0 ? formatTruncated((rejected / total) * 100) + '%' : '0.00%';
}

function rejectionDetail(accepted, rejected) {
  return `${rejected || 0} / ${(accepted || 0) + (rejected || 0)}`;
}

function rejectionWorkDetail(accepted, rejected) {
  return `${formatHashWork(rejected || 0)} / ${formatHashWork((accepted || 0) + (rejected || 0))}`;
}

function truncateMiddle(s, maxLen = 15, edgeLen = 6) {
  return s && s.length > maxLen ? s.slice(0, edgeLen) + '...' + s.slice(-edgeLen) : s;
}

function formatPing(ms) {
  if (ms === null || ms === undefined) return null;
  return String(ms);
}

function formatDuration(secs) {
  if (!Number.isFinite(secs) || secs < 0) return null;
  const units = [
    ['y', 31536000],
    ['d', 86400],
    ['h', 3600],
    ['m', 60],
  ];
  for (const [suffix, size] of units) {
    if (secs >= size) {
      return (secs / size).toFixed(1) + suffix;
    }
  }
  return secs.toFixed(1) + 's';
}

function formatStatus(status) {
  if (status === null || status === undefined) return '-';
  return status
    .split('_')
    .map(part => part.charAt(0).toUpperCase() + part.slice(1))
    .join(' ');
}

function statusClass(status) {
  if (status === null || status === undefined) return '';
  return status === 'active' ? 'connected' : status;
}

const ORDER_STATUS_PRIORITY = Object.fromEntries(
  ['active', 'in_mempool', 'pending', 'expired', 'disconnected', 'fulfilled', 'cancelled']
    .map((status, i) => [status, i])
);

function compareOrderStatus(a, b) {
  const aValue = ORDER_STATUS_PRIORITY[a.status] ?? Number.MAX_SAFE_INTEGER;
  const bValue = ORDER_STATUS_PRIORITY[b.status] ?? Number.MAX_SAFE_INTEGER;
  return aValue === bValue ? compareString(a.status, b.status) : aValue - bValue;
}

function compareOrderProgress(a, b) {
  const aProgress = orderProgressValue(a);
  const bProgress = orderProgressValue(b);
  if (aProgress === null && bProgress === null) return 0;
  if (aProgress === null) return 1;
  if (bProgress === null) return -1;
  return aProgress - bProgress;
}

function orderProgressValue(order) {
  const requested = Number(order.requested_hash_days);
  const delivered = Number(order.delivered_hash_days);
  if (!Number.isFinite(requested) || requested <= 0 || !Number.isFinite(delivered)) return null;
  return Math.min(100, Math.max(0, (delivered / requested) * 100));
}

function formatOrderProgress(order) {
  const progress = orderProgressValue(order);
  if (progress === null) return '-';
  const label = formatTruncated(progress) + '%';
  return `<div class=order-progress title="${escapeHtml(label)}">
    <span class=order-progress-fill style="width:${progress}%"></span>
    <span class=order-progress-label>${escapeHtml(label)}</span>
  </div>`;
}

function renderOrderRow(order, {
  showEndpoint = true,
  showHashrate = true,
  showReview = true,
  showTap = false,
  markUnlimited = false,
} = {}) {
  const safeId = escapeHtml(order.id);
  const tags = [];
  if (order.kind === 'funded_sink') tags.push('sink');
  if (showTap && order.tap_id != null) tags.push(`tap #${escapeHtml(order.tap_id)}`);
  const tapTag = tags.length > 0 ? ` <span class=tap-tag>${tags.join(' · ')}</span>` : '';
  const target = order.requested_hash_days == null ? 'Unlimited' : formatHashDays(order.requested_hash_days);
  const reviewMarker = !showReview ? ''
    : order.review === 'flagged' ? ' <span class=flagged>⚑</span>'
    : order.review === 'cleared' ? ' <span class=cleared>✓</span>' : '';
  const rowClass = markUnlimited && order.requested_hash_days == null ? ' class=unlimited-order' : '';
  const href = `/order/${safeId}`;
  const a = (content) => `<a class=row-link href="${href}">${content}</a>`;

  let html = `<tr${rowClass}>
    <td>${a(safeId + tapTag)}</td>
    <td class="${escapeHtml(statusClass(order.status))}">${a(escapeHtml(formatStatus(order.status)) + reviewMarker)}</td>`;
  if (showEndpoint) {
    html += `<td class=col-flex>${a(escapeHtml(order.endpoint))}</td>
    <td>${a(escapeHtml(truncateMiddle(order.username)))}</td>`;
  }
  html += `<td>${a(escapeHtml(target))}</td>`;
  if (showHashrate) {
    html += `<td>${a(escapeHtml(formatHashrate(order.hashrate)))}</td>`;
  }
  html += `<td>${a(formatOrderProgress(order))}</td></tr>`;
  return html;
}

function set(id, value, formatter = v => v) {
  const el = document.getElementById(id);
  if (el && !el.matches(':hover')) {
    el.textContent = (value !== null && value !== undefined) ? formatter(value) : '-';
  }
  return el;
}

function setClass(id, className) {
  const el = document.getElementById(id);
  if (el) el.className = className;
}

function write(el, text, full) {
  if (full === null || full === undefined) {
    delete el.dataset.full;
  } else {
    el.dataset.full = String(full);
  }
  el.dataset.formatted = text;
  if (!el.matches(':hover') && !el.classList.contains('copied')) {
    el.textContent = text;
  }
}

function copyable(id, formatted, raw) {
  const el = document.getElementById(id);
  if (el) {
    write(el, (formatted !== null && formatted !== undefined) ? String(formatted) : '-', raw);
  }
  return el;
}

function renderBitcoinData(data) {
  if (!data) {
    set('btc_height', null);
    const link = document.getElementById('btc_height_link');
    if (link) link.removeAttribute('href');
    copyable('network_difficulty', '-', null);
    set('network_hashrate', null);
    set('mempool_txs', null);
    return;
  }

  set('btc_height', data.height);
  const link = document.getElementById('btc_height_link');
  if (link && data.height != null) link.href = `https://mempool.space/block/${data.height}`;
  copyable('network_difficulty', formatDifficulty(data.network_difficulty), data.network_difficulty);
  set('network_hashrate', data.network_hashrate, formatHashrate);
  set('mempool_txs', data.mempool_txs);
}

function renderSystemData(data) {
  if (!data) {
    set('cpu_usage_percent', null);
    set('memory_usage_percent', null);
    set('disk_usage_percent', null);
    set('uptime', null);
    return;
  }

  set('cpu_usage_percent', data.cpu_usage_percent, formatTruncated);
  set('memory_usage_percent', data.memory_usage_percent, formatTruncated);
  set('disk_usage_percent', data.disk_usage_percent, formatTruncated);
  set('uptime', data.uptime, formatDuration);
}

function resolvePath(obj, path) {
  return path.split('.').reduce((value, key) => value == null ? undefined : value[key], obj);
}

const FORMATTERS = {
  hashrate: formatHashrate,
  sps: formatTruncated,
  difficulty: formatDifficulty,
  hash_days: formatHashDays,
  duration: formatDuration,
  timestamp: formatTimestamp,
  timestamp_ago: formatTimestampAgo,
  ping: formatPing,
  amount: formatAmount,
  sats_phd: price => price + ' sats/PHd',
  multiplier: value => formatTruncated(value) + '×',
  address: address => ({ text: truncateMiddle(address, 20, 8), full: address }),
  delivered_work: total => formatHashWork(total.accepted_work + total.rejected_work),
  username: username => ({ text: truncateMiddle(username), full: username }),
  rejection_shares: side => ({
    text: rejectionPct(side.accepted_shares, side.rejected_shares),
    full: rejectionDetail(side.accepted_shares, side.rejected_shares),
  }),
  rejection_work: side => ({
    text: rejectionPct(side.accepted_work, side.rejected_work),
    full: rejectionWorkDetail(side.accepted_work, side.rejected_work),
  }),
};

let dataBindings;

function applyData(data) {
  dataBindings ??= [...document.querySelectorAll('[data-value]')];

  for (const el of dataBindings) {
    const raw = resolvePath(data, el.dataset.value);
    const formatter = FORMATTERS[el.dataset.format] ?? (value => value);
    const result = raw === null || raw === undefined ? null : formatter(raw);
    const { text, full } = result === null || result === undefined
      ? { text: '-', full: null }
      : typeof result === 'object' ? result : { text: String(result), full: raw };
    write(el, text, typeof full === 'object' ? null : full);
  }
}

function renderSessionRow(session) {
  const stats = session.stats;
  const sessionUser = session.username || '';
  const shortSessionUser = truncateMiddle(sessionUser);
  const lastShare = stats.last_share != null ? formatTimestampAgo(stats.last_share) : '-';
  const bestShare = formatDifficulty(stats.best_share);
  const safeSessionUser = escapeHtml(sessionUser);
  const safeShortSessionUser = escapeHtml(shortSessionUser);
  return `<tr>
    <td><span class=copyable data-full="${safeSessionUser}" data-formatted="${safeShortSessionUser}">${safeShortSessionUser}</span></td>
    <td>${escapeHtml(session.remote_address || '-')}</td>
    <td>${escapeHtml(formatHashrate(stats.hashrate_1m))}</td>
    <td>${escapeHtml(formatTruncated(stats.sps_1m))}</td>
    <td>${escapeHtml(bestShare || '-')}</td>
    <td>${escapeHtml(stats.delivered_hash_days != null ? formatHashDays(stats.delivered_hash_days) : '-')}</td>
    <td>${escapeHtml(lastShare)}</td>
  </tr>`;
}

function compareStat(key) {
  return (a, b) => compareNumber(a.stats[key], b.stats[key]);
}

function compareNullableStat(key) {
  return (a, b) => compareNullableNumber(a.stats[key], b.stats[key]);
}

function initSessionsTable(root) {
  return initFilterTable({
    root,
    prefix: 'sessions',
    defaultSort: { column: 'hashrate_1m', direction: 'desc' },
    sorts: {
      username: 'string',
      remote_address: 'string',
      hashrate_1m: compareStat('hashrate_1m'),
      sps_1m: compareStat('sps_1m'),
      best_share: compareNullableStat('best_share'),
      delivered_hash_days: compareStat('delivered_hash_days'),
      last_share: compareNullableStat('last_share'),
    },
    tiebreak: (a, b) => compareString(a.username, b.username),
    renderRow: renderSessionRow,
  });
}

function compareNumber(a, b) {
  return (Number(a) || 0) - (Number(b) || 0);
}

function compareString(a, b) {
  return String(a ?? '').toLowerCase().localeCompare(String(b ?? '').toLowerCase());
}

function compareNullableNumber(a, b) {
  const aNull = a == null;
  const bNull = b == null;
  if (aNull && bNull) return 0;
  if (aNull) return 1;
  if (bNull) return -1;
  return compareNumber(a, b);
}

function initFilterTable({
  root,
  prefix = '',
  defaultSort,
  sorts = {},
  ascByDefault = [],
  tiebreak,
  renderRow,
  onFilterChange,
  cursorPaging,
  pageSize = 25,
}) {
  const tbody = root.querySelector('tbody');
  const headers = Array.from(root.querySelectorAll('th[data-sort]'));
  const colCount = root.querySelectorAll('thead th').length || 1;
  const validSorts = new Set(headers.map(th => th.dataset.sort));
  const searchInput = root.querySelector('input[type=search][data-filter]');
  const multiSelects = Array.from(root.querySelectorAll('.multi-select[data-filter]'));
  const selects = Array.from(root.querySelectorAll('select[data-filter]'));
  const resetButton = root.querySelector('.table-reset');
  const pagination = root.querySelector('.table-pagination');
  const prevButton = root.querySelector('.page-prev');
  const nextButton = root.querySelector('.page-next');
  const pageStatus = root.querySelector('.page-status');

  let sortColumn = defaultSort.column;
  let sortDirection = defaultSort.direction;
  let currentPage = 0;
  let rows = [];
  let totalCount = 0;
  let filterTimer = null;

  let cursor = null;
  let cursorStack = [];
  let nextCursor = null;
  let forceNextRender = false;

  function resetCursor() {
    cursor = null;
    cursorStack = [];
    nextCursor = null;
    forceNextRender = true;
  }

  function checkboxes(multi) {
    return Array.from(multi.querySelectorAll('input[type=checkbox]'));
  }

  function updateMultiLabel(multi) {
    const label = multi.querySelector('.multi-select-label');
    if (!label) return;

    const checked = checkboxes(multi).filter(input => input.checked);
    if (checked.length === 0) {
      label.textContent = 'Any';
    } else if (checked.length === 1) {
      label.textContent = checked[0].parentElement.textContent.trim();
    } else {
      label.textContent = `${checked.length} selected`;
    }
  }

  function toggleMultiSelect(multi) {
    const options = multi.querySelector('.multi-select-options');
    const toggle = multi.querySelector('.multi-select-toggle');
    if (!options || !toggle) return;

    const hidden = options.classList.toggle('hidden');
    toggle.setAttribute('aria-expanded', String(!hidden));
  }

  function closeMultiSelects() {
    for (const multi of multiSelects) {
      multi.querySelector('.multi-select-options')?.classList.add('hidden');
      multi.querySelector('.multi-select-toggle')?.setAttribute('aria-expanded', 'false');
    }
  }

  function compareRows(a, b) {
    const sort = sorts[sortColumn];
    let value;
    if (typeof sort === 'function') {
      value = sort(a, b);
    } else if (sort === 'string') {
      value = compareString(a[sortColumn], b[sortColumn]);
    } else {
      value = compareNumber(a[sortColumn], b[sortColumn]);
    }

    value = sortDirection === 'asc' ? value : -value;
    return value || tiebreak(a, b);
  }

  function addFilterParams(params) {
    if (searchInput) {
      const search = searchInput.value?.trim() || '';
      if (search) params.set(searchInput.dataset.filter, search);
    }
    for (const multi of multiSelects) {
      for (const input of checkboxes(multi)) {
        if (input.checked) params.append(multi.dataset.filter, input.value);
      }
    }
    for (const select of selects) {
      if (select.value) params.set(select.dataset.filter, select.value);
    }
  }

  function stateParam(name) {
    return prefix ? `${prefix}-${name}` : name;
  }

  function addStateParams(params, includePage) {
    addFilterParams(params);
    if (sortColumn !== defaultSort.column || sortDirection !== defaultSort.direction) {
      params.set(stateParam('sort'), sortColumn);
      params.set(stateParam('direction'), sortDirection);
    }
    if (includePage && currentPage > 0) {
      params.set(stateParam('page'), String(currentPage + 1));
    }
  }

  function buildQuery() {
    const params = new URLSearchParams();
    addFilterParams(params);
    return params.toString();
  }

  function syncUrl() {
    const params = new URLSearchParams(location.search);
    if (searchInput) params.delete(searchInput.dataset.filter);
    for (const multi of multiSelects) params.delete(multi.dataset.filter);
    for (const select of selects) params.delete(select.dataset.filter);
    for (const name of ['sort', 'direction', 'page']) params.delete(stateParam(name));
    addStateParams(params, !cursorPaging);
    const query = params.toString();
    history.replaceState(null, '', query ? `${location.pathname}?${query}` : location.pathname);
  }

  function loadStateFromUrl() {
    const params = new URLSearchParams(location.search);

    if (searchInput) searchInput.value = params.get(searchInput.dataset.filter) || '';
    for (const multi of multiSelects) {
      const values = new Set(params.getAll(multi.dataset.filter).flatMap(value => value.split(',')));
      for (const input of checkboxes(multi)) input.checked = values.has(input.value);
      updateMultiLabel(multi);
    }
    for (const select of selects) select.value = params.get(select.dataset.filter) || '';

    const requestedSort = params.get(stateParam('sort'));
    sortColumn = validSorts.has(requestedSort) ? requestedSort : defaultSort.column;
    const requestedDirection = params.get(stateParam('direction'));
    sortDirection = requestedDirection === 'asc' || requestedDirection === 'desc'
      ? requestedDirection
      : defaultSort.direction;

    const requestedPage = Number(params.get(stateParam('page')));
    currentPage = !cursorPaging && Number.isInteger(requestedPage) && requestedPage > 1
      ? requestedPage - 1
      : 0;
  }

  function applyFilterChange() {
    clearTimeout(filterTimer);
    filterTimer = null;
    if (cursorPaging) resetCursor();
    syncUrl();
    onFilterChange?.();
  }

  function scheduleFilterChange() {
    currentPage = 0;
    clearTimeout(filterTimer);
    filterTimer = setTimeout(applyFilterChange, CONFIG.FILTER_DEBOUNCE_MS);
  }

  function resetFilters() {
    if (searchInput) searchInput.value = '';
    for (const multi of multiSelects) {
      for (const input of checkboxes(multi)) input.checked = false;
      updateMultiLabel(multi);
    }
    for (const select of selects) select.value = '';
    closeMultiSelects();

    sortColumn = defaultSort.column;
    sortDirection = defaultSort.direction;
    currentPage = 0;
    applyFilterChange();
  }

  function updateSortHeaders() {
    for (const th of headers) {
      const active = th.dataset.sort === sortColumn;
      th.classList.toggle('sort-asc', active && sortDirection === 'asc');
      th.classList.toggle('sort-desc', active && sortDirection === 'desc');
      th.setAttribute('aria-sort', active ? (sortDirection === 'asc' ? 'ascending' : 'descending') : 'none');
    }
  }

  function renderBody(items) {
    tbody.innerHTML = items.length === 0
      ? `<tr><td colspan=${colCount} class=table-empty>None</td></tr>`
      : items.map(renderRow).join('');
  }

  function render(force = false) {
    if (!tbody) return;
    if (!force && tbody.querySelector('.copyable:hover, .copyable.copied')) return;

    const sorted = rows.slice().sort(compareRows);

    if (cursorPaging) {
      renderBody(sorted);
      updateSortHeaders();
      return;
    }

    totalCount = sorted.length;
    const pageCount = Math.max(1, Math.ceil(totalCount / pageSize));
    const previousPage = currentPage;
    currentPage = Math.max(0, Math.min(currentPage, pageCount - 1));
    if (currentPage !== previousPage) syncUrl();
    const pageStart = currentPage * pageSize;

    renderBody(sorted.slice(pageStart, pageStart + pageSize));

    const hasPrev = currentPage > 0;
    const hasNext = currentPage < pageCount - 1;
    if (pageStatus) {
      pageStatus.textContent = totalCount === 0
        ? '0/0'
        : `${currentPage + 1}/${pageCount} (${totalCount})`;
    }
    if (prevButton) prevButton.disabled = !hasPrev;
    if (nextButton) nextButton.disabled = !hasNext;
    if (pagination) pagination.classList.toggle('hidden', !hasPrev && !hasNext);
    updateSortHeaders();
  }

  function setRows(newRows, force = false) {
    rows = newRows;
    render(force);
  }

  function fetchCursorPage(signal) {
    const params = new URLSearchParams(buildQuery());
    if (cursorPaging.extraParams) {
      for (const [key, value] of Object.entries(cursorPaging.extraParams)) {
        params.set(key, String(value));
      }
    }
    params.set('limit', String(cursorPaging.pageSize || 50));
    if (cursor != null) params.set('cursor', cursor);
    return fetchPage(`${cursorPaging.url}?${params}`, signal);
  }

  function applyPage(page) {
    const force = forceNextRender;
    forceNextRender = false;
    nextCursor = page.nextCursor;
    setRows(page.rows, force);
    const hasPrev = cursorStack.length > 0;
    const hasNext = nextCursor != null;
    if (pageStatus) pageStatus.textContent = `Page ${cursorStack.length + 1}`;
    if (prevButton) prevButton.disabled = !hasPrev;
    if (nextButton) nextButton.disabled = !hasNext;
    if (pagination) pagination.classList.toggle('hidden', !hasPrev && !hasNext);
  }

  searchInput?.addEventListener('input', scheduleFilterChange);

  for (const multi of multiSelects) {
    multi.querySelector('.multi-select-toggle')?.addEventListener('click', () => toggleMultiSelect(multi));
    for (const input of checkboxes(multi)) {
      input.addEventListener('change', () => {
        updateMultiLabel(multi);
        currentPage = 0;
        applyFilterChange();
      });
    }
  }

  for (const select of selects) {
    select.addEventListener('change', () => {
      currentPage = 0;
      applyFilterChange();
    });
  }

  resetButton?.addEventListener('click', resetFilters);

  if (multiSelects.length > 0) {
    document.addEventListener('click', e => {
      const control = e.target.closest('.multi-select');
      if (control && root.contains(control)) return;
      closeMultiSelects();
    });
  }

  for (const th of headers) {
    th.addEventListener('click', () => {
      const column = th.dataset.sort;
      if (sortColumn === column) {
        sortDirection = sortDirection === 'asc' ? 'desc' : 'asc';
      } else {
        sortColumn = column;
        sortDirection = ascByDefault.includes(column) ? 'asc' : 'desc';
      }
      currentPage = 0;
      syncUrl();
      render(true);
    });
  }

  prevButton?.addEventListener('click', () => {
    if (cursorPaging) {
      if (cursorStack.length === 0) return;
      cursor = cursorStack.pop();
      forceNextRender = true;
      cursorPaging.onPageChange();
    } else if (currentPage > 0) {
      currentPage -= 1;
      syncUrl();
      render(true);
    }
  });

  nextButton?.addEventListener('click', () => {
    if (cursorPaging) {
      if (nextCursor == null) return;
      cursorStack.push(cursor);
      cursor = nextCursor;
      nextCursor = null;
      forceNextRender = true;
      cursorPaging.onPageChange();
    } else if ((currentPage + 1) * pageSize < totalCount) {
      currentPage += 1;
      syncUrl();
      render(true);
    }
  });

  loadStateFromUrl();
  syncUrl();
  updateSortHeaders();

  if (cursorPaging?.summaryEl) {
    cursorPaging.summaryEl.textContent =
      'Newest first, sorting applies to the current page';
  }

  const api = { buildQuery, setRows, render };
  if (cursorPaging) {
    api.fetchPage = fetchCursorPage;
    api.applyPage = applyPage;
    api.resetCursor = resetCursor;
  }
  return api;
}

function bindModal(overlay, closeIds = []) {
  const open = () => overlay.classList.remove('hidden');
  const close = () => overlay.classList.add('hidden');
  overlay.addEventListener('click', (e) => {
    if (e.target === overlay) close();
  });
  for (const id of closeIds) {
    document.getElementById(id)?.addEventListener('click', close);
  }
  return { open, close };
}

async function sendJson(method, url, body) {
  const options = { method };
  if (body !== undefined) {
    options.headers = { 'Content-Type': 'application/json' };
    options.body = typeof body === 'string' ? body : JSON.stringify(body);
  }
  const res = await fetch(url, withAuthOptions(options));
  if (!res.ok) {
    const text = await res.text().catch(() => '');
    throw new Error(text || `Error: ${res.status}`);
  }
  if (res.status === 204) return null;
  return res.json().catch(() => null);
}

function initConfirmAction({ triggerId, overlayId, dismissId, confirmId, url, onSuccess }) {
  const overlay = document.getElementById(overlayId);
  const modal = bindModal(overlay, [dismissId]);

  document.getElementById(triggerId).addEventListener('click', modal.open);

  document.getElementById(confirmId).addEventListener('click', async () => {
    modal.close();
    try {
      await sendJson('POST', url);
      onSuccess();
    } catch (e) {
      alert(e.message);
    }
  });
}

function showModalPayment(els, { title, descHtml, address, linkHref, linkText }) {
  els.title.textContent = title;
  for (const el of els.hide || []) el.classList.add('hidden');
  els.error.textContent = '';
  if (els.desc && descHtml !== undefined) els.desc.innerHTML = descHtml;
  els.address.textContent = address;
  els.link.href = linkHref;
  els.link.textContent = linkText;
  els.payment.classList.remove('hidden');
}

async function fetchJson(url, options) {
  const r = await fetch(url, withAuthOptions(options));
  if (r.status === 401) {
    redirectToLogin();
    throw new Error(`${url}: ${r.status}`);
  }
  if (!r.ok) throw new Error(`${url}: ${r.status}`);
  return r.json();
}

async function fetchCount(url, signal) {
  const data = await fetchJson(url, { signal });
  return Number(data?.count) || 0;
}

async function fetchPage(url, signal) {
  const r = await fetch(url, withAuthOptions({ signal }));
  if (r.status === 401) {
    redirectToLogin();
    throw new Error(`${url}: ${r.status}`);
  }
  if (!r.ok) throw new Error(`${url}: ${r.status}`);
  return {
    rows: (await r.json()) || [],
    nextCursor: r.headers.get('X-Next-Cursor'),
  };
}

async function fetchJsonAllow404(url, options) {
  const r = await fetch(url, withAuthOptions(options));
  if (r.status === 404) return null;
  if (r.status === 401) {
    redirectToLogin();
    throw new Error(`${url}: ${r.status}`);
  }
  if (!r.ok) throw new Error(`${url}: ${r.status}`);
  return r.json();
}

async function fetchJsonIfAllowed(url, options) {
  const r = await fetch(url, withAuthOptions(options));
  if (r.status === 401) return null;
  if (!r.ok) throw new Error(`${url}: ${r.status}`);
  return r.json();
}

let lastUpdate = null;
let tickerInterval;
let lastTickerText = null;
let lastTickerStale = null;

function formatAgo(seconds) {
  if (seconds < 1) return 'just now';
  if (seconds < 60) return `${seconds}s ago`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m ago`;
  return `${Math.floor(seconds / 3600)}h ago`;
}

function formatTimestampAgo(ts) {
  return formatAgo(Math.floor(Date.now() / 1000) - ts);
}

function renderTicker() {
  const el = document.getElementById('last-updated');
  if (!el) return;
  const elapsed = lastUpdate === null ? null : Date.now() - lastUpdate;
  const text = elapsed === null ? 'Updating...' : `Updated ${formatAgo(Math.floor(elapsed / 1000))}`;
  const stale = elapsed !== null && elapsed > CONFIG.STALE_AFTER_MS;
  if (text === lastTickerText && stale === lastTickerStale) return;
  lastTickerText = text;
  lastTickerStale = stale;
  el.textContent = text;
  el.classList.toggle('stale', stale);
}

function markUpdated() {
  lastUpdate = Date.now();
  renderTicker();
}

function ensureTicker() {
  const el = document.getElementById('last-updated');
  if (el) el.classList.remove('invisible');
  if (tickerInterval) return;
  renderTicker();
  tickerInterval = setInterval(renderTicker, 1000);
}

let pollTimer;
let pollController;
let activePollFn;
let activePollInterval;
let pollGen = 0;

function schedulePoll(gen) {
  clearTimeout(pollTimer);
  if (gen !== pollGen || document.hidden) return;
  pollTimer = setTimeout(() => runPoll(gen), activePollInterval);
}

async function runPoll(gen) {
  if (gen !== pollGen) return;
  clearTimeout(pollTimer);
  if (pollController) pollController.abort();
  const controller = new AbortController();
  pollController = controller;
  try {
    await activePollFn(controller.signal);
    if (gen === pollGen && !controller.signal.aborted) markUpdated();
  } catch (e) {
    if (e.name !== 'AbortError') console.error('refresh error:', e);
  } finally {
    if (pollController === controller) pollController = null;
    schedulePoll(gen);
  }
}

function startPolling(refreshFn, intervalMs) {
  activePollFn = refreshFn;
  activePollInterval = intervalMs || CONFIG.DEFAULT_POLL_INTERVAL;
  const gen = ++pollGen;
  ensureTicker();
  runPoll(gen);
}

function stopPolling() {
  pollGen++;
  activePollFn = null;
  clearTimeout(pollTimer);
  clearInterval(tickerInterval);
  pollTimer = null;
  tickerInterval = null;
  if (pollController) pollController.abort();
  pollController = null;
  dataBindings = null;
  const el = document.getElementById('last-updated');
  if (el) el.classList.add('invisible');
}

document.addEventListener('visibilitychange', () => {
  if (!activePollFn) return;
  if (document.hidden) {
    clearTimeout(pollTimer);
    pollTimer = null;
  } else {
    runPoll(pollGen);
  }
});

window.addEventListener('beforeunload', () => {
  stopPolling();
  clearTimeout(wsReconnectTimeout);
  if (logState.ws) {
    logState.ws.onclose = null;
    logState.ws.close();
    logState.ws = null;
  }
});
