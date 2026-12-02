import {
  applyDetectedProxy,
  closeAllCustomSelects,
  handlePatchToggle,
  handleProxySubmit,
  hasUpdate,
  patchGroupKey,
  products,
  refreshDetectedProxies,
  refreshInstallations,
  refreshLatestVersions,
  renderProgramPanel,
  runProgramOperation,
  targetIcon,
  updateLiveProgressDom,
} from './programs.js';
import {
  initProfiles,
  loadUsage,
  renderProfilePanel,
  renderProfileTree,
  runProfileAction,
  triggerSmartProfileSync,
  USAGE_AUTO_REFRESH_MS,
} from './profiles.js';
import {
  applyThemePreference,
  checkAppUpdates,
  initSystem,
  openAppUpdateModal,
  quickRestartForUpdate,
  renderAboutPanel,
  renderSettingsPanel,
} from './system.js';

const root = document.getElementById('agy-workbench');
if (/^Win/.test(navigator.platform)) root.dataset.platform = 'windows';

let allowProgrammaticCopy = false;

document.addEventListener('contextmenu', event => event.preventDefault());
document.addEventListener('dragstart', event => event.preventDefault());
document.addEventListener('selectstart', event => {
  if (!allowProgrammaticCopy && !event.target?.closest?.('.field input, .modal-password-input')) event.preventDefault();
});
document.addEventListener('copy', event => {
  if (!allowProgrammaticCopy && !event.target?.closest?.('.field input, .modal-password-input')) event.preventDefault();
});

const busyScopes = new Set();
const busyLabels = new Map();

const state = {
  installations: [],
  latestVersions: {},
  installProgress: new Map(),
  patchState: {
    region: {},
    rtl: {},
    proxies: {},
    proxy_supported: {},
  },
  accountMetadata: { last_active: null, details: {}, keyring_warning: null },
  accountByTab: new Map(),
  usageByEmail: new Map(),
  usageFetchedAt: new Map(),
  usageErrorByEmail: new Map(),
  pendingUsage: new Set(),
  scanning: false,
  scanFailed: false,
  detectedProxies: [],
  detectingProxies: false,
  aboutInfo: null,
  appUpdate: null,
  themePref: document.documentElement.dataset.themePref || 'system',
  sidebar: 'programs',
  sidebarOpen: true,
  expandedGroups: { programs: true, accounts: true },
  tabs: [],
  active: null,
};

const invoke = (command, args) => window.__TAURI__.core.invoke(command, args);
const icon = name => `<svg class="codicon" aria-hidden="true"><use href="#agy-icon-${name}"></use></svg>`;
const get = id => root.querySelector('#ag-' + id);

function isBusy(scope) {
  return busyScopes.has(scope);
}

function hasBusyPrefix(prefix) {
  for (const item of busyScopes) {
    if (item.startsWith(prefix)) return true;
  }
  return false;
}

function busyLabel(scope) {
  return busyLabels.get(scope) || '';
}

function setBusy(scope, activeFlag, label = '') {
  if (activeFlag) {
    busyScopes.add(scope);
    if (label) busyLabels.set(scope, label);
  } else {
    busyScopes.delete(scope);
    busyLabels.delete(scope);
  }
  syncProgressBar();
}

function syncProgressBar() {
  const bar = get('progress');
  if (!bar) return;
  const email = state.accountByTab.get(state.active);
  const isSpecial = state.active === 'about' || state.active === 'settings';
  const group = state.active && !email && !isSpecial ? patchGroupKey(state.active) : null;
  const activeBusy = state.scanning
    || (state.active === 'about' && isBusy('app-update-check'))
    || (state.active && !email && !isSpecial && (
      isBusy('target:' + state.active)
      || isBusy('proxy:' + group)
      || isBusy('patch:rtl:' + group)
      || isBusy('patch:region:' + group)
    ))
    || (email && (state.pendingUsage.has(email) || isBusy('profile:' + email)));
  bar.hidden = !activeBusy;
}

function log(message, level = 'info') {
  const output = get('output');
  const line = document.createElement('div');
  line.className = 'log-entry is-' + level;
  const stamp = new Date().toTimeString().slice(0, 8);
  const timeEl = document.createElement('span');
  timeEl.className = 'log-time';
  timeEl.textContent = stamp;
  const tagEl = document.createElement('span');
  tagEl.className = 'log-tag';
  tagEl.textContent = { ok: 'OK', warn: 'WARN', error: 'ERR', info: 'INFO' }[level] || 'INFO';
  const msgEl = document.createElement('span');
  msgEl.className = 'log-msg';
  msgEl.textContent = message;
  line.append(timeEl, tagEl, msgEl);
  output.append(line);
  output.scrollTop = output.scrollHeight;
}

// ============================================================================
// VS Code Workbench Custom Hover Tooltip
// ============================================================================

const tooltipEl = get('tooltip');
let tooltipTarget = null;
let tooltipTimer = null;
let tooltipLastClosedAt = 0;

function hideTooltip() {
  if (tooltipTimer) {
    clearTimeout(tooltipTimer);
    tooltipTimer = null;
  }
  if (tooltipEl && !tooltipEl.hidden) {
    tooltipEl.hidden = true;
    tooltipLastClosedAt = Date.now();
  }
  tooltipTarget = null;
}

function positionTooltip(anchor, text) {
  if (!tooltipEl || !anchor?.isConnected || !text) {
    hideTooltip();
    return;
  }
  tooltipEl.textContent = text;
  tooltipEl.style.left = '0px';
  tooltipEl.style.top = '0px';
  tooltipEl.hidden = false;

  const rect = anchor.getBoundingClientRect();
  const tipRect = tooltipEl.getBoundingClientRect();
  const winW = window.innerWidth;
  const winH = window.innerHeight;

  let left = Math.round(rect.left + (rect.width - tipRect.width) / 2);
  left = Math.max(6, Math.min(winW - tipRect.width - 6, left));

  let top = Math.round(rect.bottom + 6);
  if (top + tipRect.height > winH - 6 && rect.top - tipRect.height - 6 >= 4) {
    top = Math.round(rect.top - tipRect.height - 6);
  }

  tooltipEl.style.left = `${left}px`;
  tooltipEl.style.top = `${top}px`;
}

root.addEventListener('pointerover', event => {
  const candidate = event.target?.closest?.('[data-tooltip]');
  if (candidate === tooltipTarget) return;
  hideTooltip();
  const text = candidate?.dataset?.tooltip?.trim();
  if (!candidate || !text || !get('modal').hidden || !get('update-modal').hidden) return;
  tooltipTarget = candidate;
  const warm = Date.now() - tooltipLastClosedAt < 350;
  tooltipTimer = setTimeout(() => {
    tooltipTimer = null;
    positionTooltip(candidate, candidate.dataset.tooltip?.trim());
  }, warm ? 120 : 380);
});

root.addEventListener('pointerout', event => {
  if (!tooltipTarget) return;
  const related = event.relatedTarget;
  if (related && tooltipTarget.contains(related)) return;
  hideTooltip();
});

root.addEventListener('pointerdown', hideTooltip, true);
root.addEventListener('wheel', hideTooltip, { passive: true, capture: true });
document.addEventListener('keydown', event => {
  hideTooltip();
  if (event.key === 'Escape') {
    closeAllCustomSelects(root);
  }
});
window.addEventListener('blur', () => {
  hideTooltip();
  closeAllCustomSelects(root);
});
window.addEventListener('resize', hideTooltip);

async function copyAllLogs() {
  const entries = [...get('output').querySelectorAll('.log-entry')];
  if (!entries.length) return;
  const text = entries
    .map(row => {
      const time = row.querySelector('.log-time')?.textContent ?? '';
      const tag = (row.querySelector('.log-tag')?.textContent ?? '').padEnd(4, ' ');
      const msg = row.querySelector('.log-msg')?.textContent ?? '';
      return `${time} [${tag}] ${msg}`;
    })
    .join('\n');

  let copied = false;
  if (navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text);
      copied = true;
    } catch {
      copied = false;
    }
  }
  if (!copied) {
    const area = document.createElement('textarea');
    area.value = text;
    area.setAttribute('readonly', '');
    area.style.cssText = 'position:fixed;opacity:0;pointer-events:none;left:-9999px';
    document.body.append(area);
    allowProgrammaticCopy = true;
    try {
      area.select();
      copied = document.execCommand('copy');
    } finally {
      allowProgrammaticCopy = false;
      area.remove();
    }
  }
  if (copied) {
    const btn = get('copy-logs');
    const useEl = get('copy-icon');
    btn.classList.add('is-copied');
    useEl.setAttribute('href', '#agy-icon-check');
    clearTimeout(copyAllLogs.timer);
    copyAllLogs.timer = setTimeout(() => {
      btn.classList.remove('is-copied');
      useEl.setAttribute('href', '#agy-icon-copy');
    }, 1200);
  }
}

function setDisclosure(panel, expanded) {
  panel.classList.toggle('is-closed', !expanded);
  panel.inert = !expanded;
}

function syncGroup() {
  const expanded = state.expandedGroups[state.sidebar];
  get('tree-heading').setAttribute('aria-expanded', String(expanded));
  setDisclosure(get('tree-panel'), expanded);
}

function renderSidebar() {
  const programs = state.sidebar === 'programs';
  root.querySelector('.workbench').classList.toggle('is-collapsed', !state.sidebarOpen);
  get('sidebar').inert = !state.sidebarOpen;
  get('toggle-sidebar').setAttribute('aria-pressed', String(state.sidebarOpen));
  const sidebarIcon = get('sidebar-icon');
  if (sidebarIcon) {
    sidebarIcon.setAttribute(
      'href',
      state.sidebarOpen ? '#agy-icon-layout-sidebar-left' : '#agy-icon-layout-sidebar-left-off'
    );
  }
  get('tree-heading').innerHTML = icon('chevron-right') + (programs ? 'Antigravity' : 'Profiles');
  syncGroup();
  const tree = get('tree');
  if (programs) {
    tree.innerHTML = products.map(({ id, name }) => `
      <button type="button" class="tree-item" data-target="${id}" aria-current="${id === state.active}">
        ${icon(targetIcon[id])}<span class="tree-label">${name}</span>
        ${hasUpdate(state, id) ? '<span class="status-dot is-update" data-tooltip="Update available" role="img" aria-label="Update available"></span>' : ''}
      </button>`).join('');
  } else {
    renderProfileTree(ctx, tree);
  }
  root.querySelectorAll('.activity [data-view]').forEach(button =>
    button.setAttribute('aria-pressed', String(state.sidebarOpen && button.dataset.view === state.sidebar)));
  syncSpecialActivityButtons();
}

function syncSpecialActivityButtons() {
  root.querySelectorAll('.activity [data-special-tab]').forEach(button => {
    button.setAttribute('aria-pressed', String(button.dataset.specialTab === state.active));
  });
}

const specialTabMeta = {
  about: { label: 'About', tooltip: 'About AGY Toolkit', iconName: 'info' },
  settings: { label: 'Settings', tooltip: 'Settings', iconName: 'settings-gear' },
};

function tabLabelInfo(id) {
  if (specialTabMeta[id]) {
    return { label: specialTabMeta[id].label, tooltip: specialTabMeta[id].tooltip };
  }
  const product = products.find(item => item.id === id);
  if (product) {
    return { label: product.short, tooltip: product.name };
  }
  const email = state.accountByTab.get(id) ?? id;
  const profileName = state.accountMetadata.details[email]?.name?.trim();
  const shortEmail = email.includes('@') ? email.split('@')[0] : email;
  return { label: profileName || shortEmail, tooltip: email };
}

function scrollActiveTabIntoView() {
  const strip = get('tabs');
  const activeWrap = strip?.querySelector('.tab-wrap.is-active');
  if (activeWrap) {
    activeWrap.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  }
}

function renderTabs() {
  const strip = get('tabs');
  const prevScroll = strip.scrollLeft;
  const motion = !matchMedia('(prefers-reduced-motion: reduce)').matches;
  const positions = new Map();
  if (motion) {
    for (const button of strip.querySelectorAll('[data-tab]')) {
      positions.set(button.dataset.tab, button.parentElement.getBoundingClientRect().left);
    }
  }
  strip.innerHTML = state.tabs.map(({ id, pinned }) => `
    <div class="tab-wrap ${id === state.active ? 'is-active' : ''}">
      <button type="button" class="tab ${pinned ? '' : 'is-preview'}" data-tab="${id}" aria-current="${id === state.active}">${icon(specialTabMeta[id]?.iconName ?? targetIcon[id] ?? 'account')}<span class="tab-label"></span></button>
      <button type="button" class="tab-close" data-close="${id}">${icon('close')}</button>
    </div>`).join('');
  for (const tab of strip.querySelectorAll('[data-tab]')) {
    const id = tab.dataset.tab;
    const { label, tooltip } = tabLabelInfo(id);
    tab.querySelector('.tab-label').textContent = label;
    tab.dataset.tooltip = tooltip;
    const closeBtn = tab.nextElementSibling;
    closeBtn.setAttribute('aria-label', 'Close ' + label);
    closeBtn.dataset.tooltip = 'Close';
  }
  strip.scrollLeft = prevScroll;
  if (!motion) return;
  for (const button of strip.querySelectorAll('[data-tab]')) {
    const tab = button.parentElement;
    const previous = positions.get(button.dataset.tab);
    if (previous === undefined) {
      tab.animate([{ opacity: .5 }, { opacity: 1 }], { duration: 110, easing: 'ease-out' });
    } else {
      const offset = previous - tab.getBoundingClientRect().left;
      if (Math.abs(offset) > 1) {
        tab.animate([{ transform: `translateX(${offset}px)` }, { transform: 'none' }], { duration: 150, easing: 'ease-out' });
      }
    }
  }
}

function openTab(id, pinned) {
  let tab = state.tabs.find(item => item.id === id);
  if (!tab) {
    tab = { id, pinned };
    const preview = state.tabs.findIndex(item => !item.pinned);
    if (preview < 0) state.tabs.push(tab);
    else state.tabs.splice(preview, 1, tab);
    state.active = id;
    renderTabs();
  } else {
    state.active = id;
    if (pinned) tab.pinned = true;
    root.querySelectorAll('[data-tab]').forEach(button => {
      const current = button.dataset.tab === id;
      button.setAttribute('aria-current', String(current));
      button.closest('.tab-wrap').classList.toggle('is-active', current);
      if (current && tab.pinned) button.classList.remove('is-preview');
    });
  }
  scrollActiveTabIntoView();
  renderEditor();
}

function closeTab(id) {
  const index = state.tabs.findIndex(tab => tab.id === id);
  if (index < 0) return;
  state.tabs.splice(index, 1);
  if (id === state.active) state.active = (state.tabs[index] ?? state.tabs[index - 1])?.id ?? null;
  renderTabs();
  scrollActiveTabIntoView();
  renderEditor();
}

function renderEditor() {
  const special = specialTabMeta[state.active];
  const product = !special ? products.find(item => item.id === state.active) : null;
  const email = !special ? state.accountByTab.get(state.active) : null;
  root.querySelectorAll('[data-target]').forEach(button =>
    button.setAttribute('aria-current', String(button.dataset.target === state.active)));
  syncSpecialActivityButtons();
  get('empty-panel').hidden = Boolean(state.active);
  get('program-panel').hidden = !product;
  get('account-panel').hidden = !email;
  get('about-panel').hidden = state.active !== 'about';
  get('settings-panel').hidden = state.active !== 'settings';
  get('breadcrumb').hidden = !state.active;
  syncProgressBar();
  if (!product && !email && !special) return;

  const group = document.createElement('span');
  group.textContent = special ? 'AGY Toolkit' : (product ? 'Antigravity' : 'Profiles');
  const separator = document.createElement('span');
  separator.innerHTML = icon('chevron-right');
  const current = document.createElement('span');
  current.className = 'breadcrumb-current';
  current.setAttribute('aria-current', 'location');
  current.innerHTML = icon(special?.iconName ?? targetIcon[state.active] ?? 'account');
  if (special) {
    current.append(special.label);
    current.dataset.tooltip = special.tooltip;
  } else if (product) {
    current.append(product.short);
    current.dataset.tooltip = product.name;
  } else {
    const info = tabLabelInfo(state.active);
    current.append(info.label);
    current.dataset.tooltip = info.tooltip;
  }
  get('breadcrumb').replaceChildren(group, separator, current);

  if (state.active === 'about') {
    renderAboutPanel(ctx);
    return;
  }
  if (state.active === 'settings') {
    renderSettingsPanel(ctx);
    return;
  }

  if (email) {
    renderProfilePanel(ctx, email);
    const lastFetched = state.usageFetchedAt.get(email) ?? 0;
    const stale = Date.now() - lastFetched >= USAGE_AUTO_REFRESH_MS;
    if (!state.pendingUsage.has(email) && (!state.usageByEmail.has(email) || stale)) {
      void loadUsage(ctx, email);
    }
    return;
  }

  renderProgramPanel(ctx, product);
}

const terminal = get('terminal');
const terminalPanel = get('terminal-panel');
const terminalToggle = get('toggle-terminal');
const divider = get('terminal-divider');
const terminalButton = get('terminal-button');
const editor = terminal.closest('.editor');
const editorPane = editor.querySelector('.editor-pane');
const tabsBar = get('tabs');
const breadcrumb = get('breadcrumb');
const minTerminalHeight = 96;
const minContentHeight = 180;

function showTerminal(visible) {
  setDisclosure(terminalPanel, visible);
  terminalButton.setAttribute('aria-expanded', String(visible));
  terminalToggle.setAttribute('aria-pressed', String(visible));
  const panelIcon = get('panel-icon');
  if (panelIcon) {
    panelIcon.setAttribute('href', visible ? '#agy-icon-layout-panel' : '#agy-icon-layout-panel-off');
  }
  if (visible) get('output').scrollTop = get('output').scrollHeight;
}

function resizeTerminal(height = terminal.offsetHeight) {
  if (!editor.clientHeight) return;
  const editorBorders = editorPane.offsetHeight - editorPane.clientHeight;
  const available = editor.clientHeight - (tabsBar.offsetHeight + breadcrumb.offsetHeight
    + editorBorders + divider.offsetHeight + minContentHeight);
  const maxTerminalHeight = Math.max(minTerminalHeight, available);
  const bounded = Math.min(maxTerminalHeight, Math.max(minTerminalHeight, Math.round(height)));
  terminal.style.setProperty('--terminal-height', bounded + 'px');
  divider.setAttribute('aria-valuemax', maxTerminalHeight);
  divider.setAttribute('aria-valuenow', bounded);
}

function applyMaximizedState(maximized) {
  const isMax = Boolean(maximized);
  root.classList.toggle('is-maximized', isMax);
  const maxBtn = get('window-maximize');
  const maxIcon = get('max-icon');
  if (maxBtn && maxIcon) {
    const label = isMax ? 'Restore' : 'Maximize';
    maxBtn.setAttribute('aria-label', label);
    maxBtn.dataset.tooltip = label;
    maxIcon.setAttribute('href', isMax ? '#agy-icon-chrome-restore' : '#agy-icon-chrome-maximize');
  }
}

const ctx = {
  root,
  state,
  invoke,
  icon,
  get,
  isBusy,
  hasBusyPrefix,
  busyLabel,
  setBusy,
  syncProgressBar,
  log,
  showTerminal,
  renderSidebar,
  renderTabs,
  renderEditor,
  closeTab,
};

tabsBar.addEventListener('wheel', event => {
  if (tabsBar.scrollWidth <= tabsBar.clientWidth) return;
  const delta = Math.abs(event.deltaX) > Math.abs(event.deltaY) ? event.deltaX : event.deltaY;
  if (delta !== 0) {
    event.preventDefault();
    tabsBar.scrollLeft += delta;
  }
}, { passive: false });

get('tree-heading').addEventListener('click', () => {
  state.expandedGroups[state.sidebar] = !state.expandedGroups[state.sidebar];
  syncGroup();
});

get('program-panel').addEventListener('submit', event => handleProxySubmit(ctx, event));
get('program-panel').addEventListener('change', event => handlePatchToggle(ctx, event));

root.addEventListener('click', event => {
  if (!event.target.closest('.custom-select')) {
    closeAllCustomSelects(root);
  }
  const selectTrigger = event.target.closest('.select-trigger');
  if (selectTrigger) {
    const wrap = selectTrigger.closest('.custom-select');
    const menu = wrap?.querySelector('.select-menu');
    if (menu && !selectTrigger.disabled) {
      const willOpen = menu.hidden;
      closeAllCustomSelects(root);
      menu.hidden = !willOpen;
      selectTrigger.setAttribute('aria-expanded', String(willOpen));
      wrap.classList.toggle('is-open', willOpen);
    }
    return;
  }
  const selectOption = event.target.closest('.select-option');
  if (selectOption) {
    const wrap = selectOption.closest('.custom-select');
    if (wrap) {
      const val = selectOption.dataset.value;
      const hiddenInput = wrap.querySelector('input[type="hidden"]');
      const valueEl = wrap.querySelector('.select-value');
      if (hiddenInput) hiddenInput.value = val;
      if (valueEl) valueEl.textContent = selectOption.textContent;
      wrap.querySelectorAll('.select-option').forEach(opt => {
        opt.setAttribute('aria-selected', String(opt === selectOption));
      });
      closeAllCustomSelects(root);
      wrap.querySelector('.select-trigger')?.focus();
    }
    return;
  }

  const view = event.target.closest('[data-view]');
  const specialTab = event.target.closest('[data-special-tab]');
  const entry = event.target.closest('[data-target], [data-tab]');
  const close = event.target.closest('[data-close]');
  const action = event.target.closest('[data-action]');
  if (specialTab) {
    openTab(specialTab.dataset.specialTab, true);
  } else if (view) {
    const nextView = view.dataset.view;
    state.sidebarOpen = !state.sidebarOpen || state.sidebar !== nextView;
    state.sidebar = nextView;
    renderSidebar();
    if (nextView === 'accounts' && state.sidebarOpen) {
      triggerSmartProfileSync(ctx);
    }
  } else if (entry) {
    openTab(entry.dataset.target ?? entry.dataset.tab, event.detail >= 2);
  } else if (close) {
    closeTab(close.dataset.close);
  } else if (action?.dataset.action === 'scan') {
    void refreshInstallations(ctx);
  } else if (action?.dataset.action === 'refresh-proxies') {
    void refreshDetectedProxies(ctx);
  } else if (action?.dataset.action === 'apply-detected-proxy') {
    applyDetectedProxy(ctx, action);
  } else if (action?.dataset.action === 'check-app-update') {
    void checkAppUpdates(ctx, { manual: true });
  } else if (action?.dataset.action === 'quick-restart-update') {
    void quickRestartForUpdate(ctx);
  } else if (action?.dataset.action === 'trigger-app-update') {
    if (state.appUpdate?.updateAvailable) {
      openAppUpdateModal(ctx, state.appUpdate);
    } else {
      void checkAppUpdates(ctx, { manual: true });
    }
  } else if (action?.dataset.action === 'set-theme') {
    applyThemePreference(ctx, action.dataset.theme, true);
  } else if (action?.dataset.action === 'refresh-usage') {
    const email = state.accountByTab.get(state.active);
    if (email) void loadUsage(ctx, email, true);
  } else if (action?.dataset.action === 'open-url') {
    const url = action.dataset.url;
    if (url) {
      invoke('open_verification_url', { url }).catch(error => {
        showTerminal(true);
        log(String(error), 'error');
      });
    }
  } else if (['save-profile', 'delete-profile', 'switch-profile'].includes(action?.dataset.action)) {
    const email = state.accountByTab.get(state.active);
    if (email) void runProfileAction(ctx, action.dataset.action, email);
  } else if (action) {
    void runProgramOperation(ctx, action);
  }
});

const titlebar = root.querySelector('.titlebar');
const windowAction = action => invoke('window_action', { action })
  .then(maximized => {
    if (typeof maximized === 'boolean') applyMaximizedState(maximized);
  })
  .catch(error => log('Window control: ' + error, 'error'));

titlebar.addEventListener('click', event => {
  const action = event.target.closest('[data-window-action]')?.dataset.windowAction;
  if (action) windowAction(action);
});
titlebar.addEventListener('mousedown', event => {
  if (event.button === 0 && !event.target.closest('button')) windowAction('drag');
});
titlebar.addEventListener('dblclick', event => {
  if (!event.target.closest('button')) windowAction('toggle_maximize');
});

const resizeDirectionMap = {
  north: 'North',
  south: 'South',
  east: 'East',
  west: 'West',
  north_east: 'NorthEast',
  north_west: 'NorthWest',
  south_east: 'SouthEast',
  south_west: 'SouthWest',
};

root.querySelector('.resize-handles').addEventListener('mousedown', event => {
  if (event.button !== 0) return;
  const raw = event.target.closest('[data-resize]')?.dataset.resize;
  const direction = resizeDirectionMap[raw];
  if (direction && window.__TAURI__?.window?.getCurrentWindow) {
    event.preventDefault();
    window.__TAURI__.window.getCurrentWindow().startResizeDragging(direction).catch(() => {});
  }
});

if (window.__TAURI__?.event?.listen) {
  window.__TAURI__.event.listen('window-maximized', event => {
    applyMaximizedState(event?.payload);
  });
  window.__TAURI__.event.listen('install-progress', event => {
    const payload = event?.payload;
    if (!payload?.target) return;
    if (payload.done) {
      state.installProgress.delete(payload.target);
    } else {
      state.installProgress.set(payload.target, payload);
    }
    updateLiveProgressDom(ctx, payload.target);
  });
}
invoke('is_window_maximized').then(applyMaximizedState).catch(() => {});

get('toggle-sidebar').addEventListener('click', () => {
  state.sidebarOpen = !state.sidebarOpen;
  renderSidebar();
});

const resizeObserver = new ResizeObserver(() => resizeTerminal());
[editor, tabsBar, breadcrumb].forEach(element => resizeObserver.observe(element));

terminalButton.addEventListener('click', () => showTerminal(terminalPanel.inert));
terminalToggle.addEventListener('click', () => showTerminal(terminalPanel.inert));
get('copy-logs').addEventListener('click', () => { void copyAllLogs(); });
get('clear-logs').addEventListener('click', () => { get('output').replaceChildren(); });
get('close-terminal').addEventListener('click', () => {
  showTerminal(false);
  terminalButton.focus();
});

let drag;
divider.addEventListener('pointerdown', event => {
  if (event.button !== 0) return;
  event.preventDefault();
  divider.setPointerCapture(event.pointerId);
  drag = { y: event.clientY, height: terminal.getBoundingClientRect().height };
});
divider.addEventListener('pointermove', event => {
  if (drag) resizeTerminal(drag.height + drag.y - event.clientY);
});
divider.addEventListener('lostpointercapture', () => { drag = undefined; });
divider.addEventListener('keydown', event => {
  const delta = { ArrowUp: 16, ArrowDown: -16 }[event.key];
  if (!delta) return;
  event.preventDefault();
  resizeTerminal(terminal.getBoundingClientRect().height + delta);
});

renderSidebar();
void initSystem(ctx);
void refreshInstallations(ctx);
void refreshLatestVersions(ctx);
void initProfiles(ctx);
