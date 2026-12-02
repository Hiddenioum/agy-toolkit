import { confirmDialog, promptPasswordModal } from './dialog.js';

export const products = [
  { id: 'cli', name: 'Antigravity CLI', short: 'CLI', rtl: false },
  { id: 'app', name: 'Antigravity', short: 'App', rtl: true },
  { id: 'ide', name: 'Antigravity IDE', short: 'IDE', rtl: true },
  { id: 'extension', name: 'VS Code Extension', short: 'Extension', rtl: true },
];

export const targetIcon = {
  cli: 'terminal',
  app: 'window',
  ide: 'code',
  extension: 'extensions',
};

export function patchGroupKey(target) {
  return (target === 'ide' || target === 'extension') ? 'ide-ext' : target;
}

export function closeAllCustomSelects(container) {
  for (const wrap of container.querySelectorAll('.custom-select.is-open')) {
    wrap.classList.remove('is-open');
    wrap.querySelector('.select-trigger')?.setAttribute('aria-expanded', 'false');
    const menu = wrap.querySelector('.select-menu');
    if (menu) menu.hidden = true;
  }
}

function parseNumericSegments(ver) {
  if (!ver || typeof ver !== 'string') return null;
  const clean = ver.trim().replace(/^v/i, '');
  const [core] = clean.split(/[-+]/);
  if (!/^\d+(\.\d+){1,3}$/.test(core)) return null;
  return core.split('.').map(Number);
}

export function hasUpdate(state, target, version) {
  const latest = state.latestVersions[target];
  if (!latest) return false;
  if (version === undefined) {
    return state.installations.some(item => item.target === target && hasUpdate(state, target, item.version ?? null));
  }
  const current = parseNumericSegments(version);
  const available = parseNumericSegments(latest);
  if (!current || !available) return false;
  for (let i = 0; i < Math.max(current.length, available.length); i++) {
    const diff = (available[i] ?? 0) - (current[i] ?? 0);
    if (diff) return diff > 0;
  }
  return false;
}

export function formatBytes(bytes) {
  if (typeof bytes !== 'number' || !Number.isFinite(bytes) || bytes < 0) return '';
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function formatSpeed(bps) {
  if (typeof bps !== 'number' || !Number.isFinite(bps) || bps <= 0) return '';
  if (bps < 1024 * 1024) return `${(bps / 1024).toFixed(0)} KB/s`;
  return `${(bps / (1024 * 1024)).toFixed(1)} MB/s`;
}

export function formatProgressStats(prog) {
  if (!prog) return '';
  const hasPct = typeof prog.percent === 'number';
  const hasTotals = typeof prog.downloadedBytes === 'number' && typeof prog.totalBytes === 'number' && prog.totalBytes > 0;
  const speed = formatSpeed(prog.speedBps);
  if (hasPct && hasTotals) {
    const base = `${prog.percent}% · ${formatBytes(prog.downloadedBytes)} / ${formatBytes(prog.totalBytes)}`;
    return speed ? `${base} · ${speed}` : base;
  }
  if (hasPct) return speed ? `${prog.percent}% · ${speed}` : `${prog.percent}%`;
  return 'In progress…';
}

function escapeHtml(text) {
  return String(text ?? '')
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&#39;');
}

function formatDisplayPath(rawPath) {
  if (!rawPath) return '';
  const linuxHomeMatch = /^\/home\/[^/]+(\/.*)?$/.exec(rawPath);
  if (linuxHomeMatch) {
    return '~' + (linuxHomeMatch[1] || '');
  }
  return rawPath;
}

export function proxyFor(state, target) {
  const detected = state.patchState.proxies?.[target];
  if (detected) {
    return {
      protocol: detected.protocol === 'http' ? 'http' : 'socks5',
      host: detected.host || '127.0.0.1',
      port: detected.port || 10808,
      enabled: detected.enabled === true,
    };
  }
  return { protocol: 'socks5', host: '127.0.0.1', port: 10808, enabled: false };
}

export function updateLiveProgressDom(ctx, target) {
  if (ctx.state.active !== target) return;
  const panel = ctx.get('program-panel');
  if (!panel || panel.hidden) return;
  const prog = ctx.state.installProgress.get(target);
  const card = panel.querySelector('.install-progress-card');
  if (!prog) {
    if (card) card.hidden = true;
    return;
  }
  if (!card) {
    const product = products.find(item => item.id === target);
    if (product) renderProgramPanel(ctx, product);
    return;
  }
  card.hidden = false;
  const phaseEl = card.querySelector('.install-progress-phase');
  const statsEl = card.querySelector('.install-progress-stats');
  const fillEl = card.querySelector('.install-progress-fill');
  if (phaseEl) phaseEl.textContent = prog.phase || 'Working…';
  if (statsEl) statsEl.textContent = formatProgressStats(prog);
  if (fillEl) {
    if (typeof prog.percent === 'number') {
      fillEl.classList.remove('is-indeterminate');
      fillEl.style.width = `${Math.max(2, Math.min(100, prog.percent))}%`;
    } else {
      fillEl.classList.add('is-indeterminate');
      fillEl.style.width = '';
    }
  }
}

export function renderProgramPanel(ctx, product) {
  const { state } = ctx;
  const active = state.active;
  const group = patchGroupKey(active);
  const matches = state.installations.filter(item => item.target === active);
  const primaryInstall = active === 'extension'
    ? (matches.find(item => !item.path.split(/[\\/]/).includes('.vscode-insiders')) ?? matches[0] ?? null)
    : (matches[0] ?? null);
  const isInstalled = Boolean(primaryInstall);
  const latestVersion = state.latestVersions[active] ?? null;
  const updateAvailable = isInstalled && hasUpdate(state, active, primaryInstall.version);

  const panel = ctx.get('program-panel');
  const emptyStatus = state.scanning
    ? 'Checking local paths…'
    : state.scanFailed
      ? 'Local scan unavailable'
      : 'No installation detected on this system';

  const supportsProxy = state.patchState.proxy_supported?.[active] !== false;
  const targetBusy = ctx.isBusy('target:' + active);
  const proxyBusy = ctx.isBusy('proxy:' + group);
  const regionBusy = ctx.isBusy('patch:region:' + group);
  const rtlBusy = ctx.isBusy('patch:rtl:' + group);
  const disabled = targetBusy ? 'disabled' : '';
  const proxyDisabled = (!isInstalled || !supportsProxy || targetBusy || proxyBusy) ? 'disabled' : '';
  const scanDisabled = state.scanning || targetBusy ? 'disabled' : '';
  const busyLabel = ctx.busyLabel('target:' + active);
  const prog = state.installProgress.get(active);

  const regionChecked = isInstalled && state.patchState.region?.[active] === 'on';
  const regionLabel = regionChecked ? 'On' : 'Off';
  const regionDesc = active === 'ide'
    ? 'Bypass local account and region eligibility checks (synced with VS Code Extension)'
    : active === 'extension'
      ? 'Bypass local account and region eligibility checks (synced with Antigravity IDE)'
      : 'Bypass local account and region eligibility checks';

  const rtlState = state.patchState.rtl?.[active] ?? 'unavailable';
  const rtlAvailable = isInstalled && rtlState !== 'unavailable';
  const rtlChecked = isInstalled && rtlState === 'on';
  const rtlLabel = rtlChecked ? 'On' : 'Off';
  const rtlDesc = active === 'ide'
    ? 'Detect Persian and RTL text direction in conversations (synced with VS Code Extension)'
    : active === 'extension'
      ? 'Detect Persian and RTL text direction in conversations (synced with Antigravity IDE)'
      : 'Detect Persian and RTL text direction in conversations';

  const proxy = proxyFor(state, active);
  const proxyChecked = isInstalled && supportsProxy && proxy.enabled === true;
  const proxyLabel = proxyChecked ? 'On' : 'Off';
  const proxyDesc = active === 'ide'
    ? 'Route traffic through a local HTTP or SOCKS5 proxy (synced with VS Code Extension)'
    : active === 'extension'
      ? 'Route traffic through a local HTTP or SOCKS5 proxy (synced with Antigravity IDE)'
      : 'Route traffic through a local HTTP or SOCKS5 proxy';

  let badgesHtml = '';
  if (isInstalled) {
    const verText = primaryInstall.version ? `v${primaryInstall.version}` : 'Installed';
    badgesHtml += `<span class="version-badge">${verText}</span>`;
    if (updateAvailable && latestVersion) {
      badgesHtml += `<span class="update-badge" data-tooltip="New version v${latestVersion} is ready to install">${ctx.icon('arrow-up')}v${latestVersion} available</span>`;
    }
  } else {
    badgesHtml = `<span class="version-badge is-missing">${state.scanning ? 'Scanning…' : 'Not installed'}</span>`;
  }

  let actionsHtml = '';
  if (!isInstalled) {
    actionsHtml = `
      <button type="button" class="action primary" data-action="install" ${disabled || scanDisabled}>${busyLabel === 'Installing…' ? busyLabel : 'Install'}</button>
      <button type="button" class="action" data-action="scan" ${scanDisabled}>${state.scanning ? 'Scanning…' : 'Rescan'}</button>`;
  } else {
    const primaryIndex = Math.max(0, matches.indexOf(primaryInstall));
    actionsHtml = `
      ${updateAvailable || busyLabel === 'Updating…'
        ? `<button type="button" class="action primary" data-action="update" data-installation="${primaryIndex}" ${disabled || scanDisabled}>${busyLabel === 'Updating…' ? busyLabel : 'Update'}</button>
           <button type="button" class="action" data-action="open" data-installation="${primaryIndex}" ${disabled}>Open</button>`
        : `<button type="button" class="action primary" data-action="open" data-installation="${primaryIndex}" ${disabled}>Open</button>`}
      <button type="button" class="action" data-action="uninstall" data-installation="${primaryIndex}" ${disabled || scanDisabled}>${busyLabel === 'Removing…' ? busyLabel : 'Uninstall'}</button>
      <button type="button" class="action" data-action="scan" ${scanDisabled}>${state.scanning ? 'Scanning…' : 'Rescan'}</button>`;
  }

  const showProgress = Boolean(prog) || (targetBusy && (busyLabel === 'Installing…' || busyLabel === 'Updating…'));
  const pctNum = typeof prog?.percent === 'number' ? Math.max(2, Math.min(100, prog.percent)) : null;
  const protoLabel = proxy.protocol === 'http' ? 'HTTP' : 'SOCKS5';
  const detectedProxies = Array.isArray(state.detectedProxies) ? state.detectedProxies : [];
  let detectedProxiesHtml = '';
  if (detectedProxies.length > 0) {
    detectedProxiesHtml = detectedProxies.map(item => {
      const itemProto = item.protocol === 'http' ? 'http' : 'socks5';
      const itemHost = item.host || '127.0.0.1';
      const itemPort = Number(item.port) || 0;
      const isSelected = proxyChecked
        && proxy.protocol === itemProto
        && proxy.host === itemHost
        && Number(proxy.port) === itemPort;
      const chipLabel = escapeHtml(item.label || 'Local');
      const chipAddr = `${itemProto.toUpperCase()} ${escapeHtml(itemHost)}:${itemPort}`;
      const tooltip = isSelected
        ? `Active proxy (${chipAddr})`
        : `Click to apply ${chipAddr}`;
      return `<button type="button" class="proxy-chip${isSelected ? ' is-selected' : ''}" data-action="apply-detected-proxy" data-protocol="${itemProto}" data-host="${escapeHtml(itemHost)}" data-port="${itemPort}" data-tooltip="${escapeHtml(tooltip)}" ${proxyDisabled}><span class="proxy-chip-dot" aria-hidden="true"></span><span class="proxy-chip-name">${chipLabel}</span><span class="proxy-chip-sep" aria-hidden="true">·</span><span class="proxy-chip-addr">${chipAddr}</span></button>`;
    }).join('');
  } else if (state.detectingProxies) {
    detectedProxiesHtml = '<span class="detected-proxies-empty">Scanning active local proxies…</span>';
  } else {
    detectedProxiesHtml = '<span class="detected-proxies-empty">No active local proxy detected</span>';
  }

  panel.innerHTML = `
    <div class="heading-actions program-header">
      <div class="program-heading">
        <div class="program-title-row">
          <h2>${product.name}</h2>
          ${badgesHtml}
        </div>
        <div class="installation-list"></div>
      </div>
      <div class="actions">${actionsHtml}</div>
    </div>
    <div class="install-progress-card" ${showProgress ? '' : 'hidden'}>
      <div class="install-progress-head">
        <span class="install-progress-phase">${prog?.phase || busyLabel || 'Working…'}</span>
        <span class="install-progress-stats">${prog ? formatProgressStats(prog) : 'Starting…'}</span>
      </div>
      <div class="install-progress-track">
        <div class="install-progress-fill ${pctNum === null ? 'is-indeterminate' : ''}" ${pctNum !== null ? `style="width:${pctNum}%"` : ''}></div>
      </div>
    </div>
    <section class="program-settings ${!isInstalled ? 'is-disabled' : ''}" aria-label="App settings" ${!isInstalled ? 'inert aria-disabled="true"' : ''}>
      <div class="setting">
        <div>
          <div class="setting-title">Region patch</div>
          <div class="description">${regionDesc}</div>
        </div>
        <label class="toggle"><input aria-label="Region patch" type="checkbox" data-toggle="region" ${regionChecked ? 'checked' : ''} ${(!isInstalled || targetBusy || regionBusy) ? 'disabled' : ''}><span>${regionLabel}</span></label>
      </div>
      ${product.rtl ? `<div class="setting">
        <div>
          <div class="setting-title">Right-to-left text</div>
          <div class="description">${rtlDesc}</div>
        </div>
        <label class="toggle"><input aria-label="Right-to-left text" type="checkbox" data-toggle="rtl" ${rtlChecked ? 'checked' : ''} ${(!rtlAvailable || targetBusy || rtlBusy) ? 'disabled' : ''}><span>${rtlLabel}</span></label>
      </div>` : ''}
      <div class="proxy-setting">
        <form novalidate>
          <div class="setting">
            <div>
              <div class="setting-title">Proxy</div>
              <div class="description">${proxyDesc}</div>
            </div>
            <label class="toggle"><input type="checkbox" name="enabled" aria-label="Proxy" ${proxyChecked ? 'checked' : ''} ${proxyDisabled}><span>${proxyLabel}</span></label>
          </div>
          <div class="proxy-fields">
            <div class="field">
              <span class="field-label">Protocol</span>
              <div class="custom-select" data-select="protocol">
                <input type="hidden" name="protocol" value="${proxy.protocol}">
                <button type="button" class="select-trigger" aria-haspopup="listbox" aria-expanded="false" ${proxyDisabled}>
                  <span class="select-value">${protoLabel}</span>
                  ${ctx.icon('chevron-down')}
                </button>
                <div class="select-menu" role="listbox" hidden>
                  <button type="button" class="select-option" role="option" data-value="socks5" aria-selected="${proxy.protocol !== 'http'}">SOCKS5</button>
                  <button type="button" class="select-option" role="option" data-value="http" aria-selected="${proxy.protocol === 'http'}">HTTP</button>
                </div>
              </div>
            </div>
            <label class="field"><span class="field-label">Host</span><input name="host" class="host-input" type="text" maxlength="253" placeholder="127.0.0.1" autocomplete="off" spellcheck="false" required ${proxyDisabled}></label>
            <label class="field"><span class="field-label">Port</span><input name="port" class="port" type="text" inputmode="numeric" pattern="[0-9]*" maxlength="5" placeholder="10808" autocomplete="off" spellcheck="false" required ${proxyDisabled}></label>
            <button type="submit" class="action" ${proxyDisabled}>Save</button>
          </div>
          <div class="detected-proxies">
            <div class="detected-proxies-head">
              <span class="detected-proxies-label">Active proxies</span>
              <button type="button" class="detected-proxies-refresh${state.detectingProxies ? ' is-spinning' : ''}" data-action="refresh-proxies" data-tooltip="Scan active local proxies" aria-label="Scan active local proxies" ${state.detectingProxies || !isInstalled || !supportsProxy ? 'disabled' : ''}>${ctx.icon('refresh')}</button>
            </div>
            <div class="detected-proxies-list">${detectedProxiesHtml}</div>
          </div>
        </form>
      </div>
    </section>`;

  const form = panel.querySelector('form');
  if (form) {
    const fields = form.elements;
    fields.namedItem('host').value = proxy.host;
    fields.namedItem('port').value = String(proxy.port);
    const portInput = fields.namedItem('port');
    portInput.addEventListener('input', () => {
      const digits = portInput.value.replace(/\D+/g, '').slice(0, 5);
      if (portInput.value !== digits) portInput.value = digits;
    });
    const enabled = fields.namedItem('enabled');
    if (isInstalled && supportsProxy) {
      enabled.addEventListener('change', () => {
        enabled.nextElementSibling.textContent = enabled.checked ? 'On' : 'Off';
        form.requestSubmit();
      });
    }
  }

  const list = panel.querySelector('.installation-list');
  for (const [index, installation] of matches.entries()) {
    const row = document.createElement('div');
    row.className = 'installation-row';

    const chip = document.createElement('div');
    chip.className = 'install-location';
    chip.dataset.tooltip = installation.path;
    chip.innerHTML = ctx.icon('folder');

    const pathText = document.createElement('span');
    pathText.className = 'install-path-text';
    pathText.textContent = formatDisplayPath(installation.path);
    chip.append(pathText);

    const openDirBtn = document.createElement('button');
    openDirBtn.type = 'button';
    openDirBtn.className = 'path-open-btn';
    openDirBtn.dataset.action = 'open-folder';
    openDirBtn.dataset.path = installation.path;
    openDirBtn.dataset.tooltip = 'Open installation folder';
    openDirBtn.setAttribute('aria-label', 'Open installation folder');
    openDirBtn.innerHTML = ctx.icon('folder-open');
    chip.append(openDirBtn);

    row.append(chip);

    if (matches.length > 1) {
      const launch = document.createElement('button');
      launch.type = 'button';
      launch.className = 'action';
      launch.dataset.action = 'open';
      launch.dataset.installation = String(index);
      launch.textContent = 'Open';
      launch.disabled = Boolean(disabled);
      row.append(launch);
    }
    list.append(row);
  }
  if (!matches.length) {
    const empty = document.createElement('p');
    empty.className = 'sub install-empty';
    empty.textContent = emptyStatus;
    list.append(empty);
  }
}

export async function refreshLatestVersions(ctx) {
  try {
    ctx.state.latestVersions = await ctx.invoke('latest_versions');
  } catch (error) {
    ctx.state.latestVersions = {};
    ctx.log('Could not check latest product versions: ' + error, 'warn');
  }
  if (ctx.state.sidebar === 'programs') ctx.renderSidebar();
  if (products.some(product => product.id === ctx.state.active)) {
    ctx.renderEditor();
  }
}

export async function refreshDetectedProxies(ctx) {
  const { state } = ctx;
  if (state.detectingProxies) return;
  state.detectingProxies = true;
  if (products.some(product => product.id === state.active)) {
    ctx.renderEditor();
  }
  try {
    const found = await ctx.invoke('detect_active_proxies');
    state.detectedProxies = Array.isArray(found) ? found : [];
  } catch {
    state.detectedProxies = [];
  } finally {
    state.detectingProxies = false;
    if (products.some(product => product.id === state.active)) {
      ctx.renderEditor();
    }
  }
}

export function applyDetectedProxy(ctx, button) {
  const panel = ctx.get('program-panel');
  const form = panel?.querySelector('.proxy-setting form');
  if (!form || !button || button.disabled) return;

  const protocol = button.dataset.protocol === 'http' ? 'http' : 'socks5';
  const host = (button.dataset.host || '').trim();
  const port = (button.dataset.port || '').trim();
  if (!host || !port) return;

  const fields = form.elements;
  const protoInput = fields.namedItem('protocol');
  const hostInput = fields.namedItem('host');
  const portInput = fields.namedItem('port');
  const enabledInput = fields.namedItem('enabled');

  if (protoInput) protoInput.value = protocol;
  const selectWrap = form.querySelector('.custom-select[data-select="protocol"]');
  if (selectWrap) {
    const valueEl = selectWrap.querySelector('.select-value');
    if (valueEl) valueEl.textContent = protocol === 'http' ? 'HTTP' : 'SOCKS5';
    selectWrap.querySelectorAll('.select-option').forEach(opt => {
      opt.setAttribute('aria-selected', String(opt.dataset.value === protocol));
    });
  }
  if (hostInput) hostInput.value = host;
  if (portInput) portInput.value = port;
  if (enabledInput) {
    enabledInput.checked = true;
    if (enabledInput.nextElementSibling) {
      enabledInput.nextElementSibling.textContent = 'On';
    }
  }
  form.requestSubmit();
}

export async function refreshInstallations(ctx) {
  const { state } = ctx;
  if (state.scanning) return;
  state.scanning = true;
  state.scanFailed = false;
  ctx.syncProgressBar();
  ctx.renderEditor();
  ctx.log('Scanning local installations…', 'info');
  void refreshDetectedProxies(ctx);
  try {
    const [installations, patchState] = await Promise.all([
      ctx.invoke('scan_installations'),
      ctx.invoke('patch_status').catch(() => state.patchState),
    ]);
    state.installations = installations;
    state.patchState = patchState;
    const targetCount = new Set(installations.map(item => item.target)).size;
    ctx.log(`Found ${installations.length} installation${installations.length === 1 ? '' : 's'} across ${targetCount} of 4 products.`, 'ok');
  } catch (error) {
    state.scanFailed = true;
    ctx.log('Scan failed: ' + error, 'error');
  } finally {
    state.scanning = false;
    ctx.syncProgressBar();
    if (state.sidebar === 'programs') ctx.renderSidebar();
    ctx.renderEditor();
  }
}

async function runWithInteractivePrompts(ctx, scope, busyLabel, product, opKind, runner) {
  let closeRunning = false;
  let nextSudoPassword = null;
  let authReason = `Administrator privileges are required to modify ${product.name} on disk.`;

  while (true) {
    const sudoPassword = nextSudoPassword;
    nextSudoPassword = null;
    try {
      ctx.setBusy(scope, true, busyLabel);
      ctx.renderEditor();
      return await runner({ closeRunning, sudoPassword });
    } catch (rawError) {
      const errText = String(rawError);
      if (errText.startsWith('TARGET_RUNNING:')) {
        const runningName = errText.slice('TARGET_RUNNING:'.length).trim() || product.name;
        ctx.setBusy(scope, false);
        ctx.renderEditor();
        const actionWord = opKind === 'update'
          ? 'Close & Update'
          : opKind === 'uninstall'
            ? 'Close & Uninstall'
            : 'Close & Apply';
        const confirmed = await confirmDialog(ctx, {
          title: `Close ${runningName}?`,
          message: `${runningName} is currently running and must be closed before continuing.`,
          confirmLabel: actionWord,
          tone: 'warn',
        });
        if (!confirmed) return null;
        closeRunning = true;
        nextSudoPassword = sudoPassword;
        continue;
      }

      const isElevationReq = errText.startsWith('ELEVATION_REQUIRED:');
      const isInvalidPw = errText.startsWith('ELEVATION_INVALID_PASSWORD:');
      if (isElevationReq || isInvalidPw) {
        if (isElevationReq) {
          authReason = errText.slice('ELEVATION_REQUIRED:'.length).trim() || authReason;
        }
        const pwError = isInvalidPw
          ? (errText.slice('ELEVATION_INVALID_PASSWORD:'.length).trim() || 'Incorrect password. Please try again.')
          : '';
        ctx.setBusy(scope, false);
        ctx.renderEditor();
        const entered = await promptPasswordModal(ctx, {
          title: 'Authentication Required',
          message: authReason,
          confirmLabel: 'Authenticate',
          errorText: pwError,
        });
        if (entered === null) return null;
        nextSudoPassword = entered;
        continue;
      }

      throw rawError;
    }
  }
}

export async function runProgramOperation(ctx, button) {
  const action = button.dataset.action;
  if (action === 'open-folder') {
    const folderPath = button.dataset.path;
    if (folderPath) {
      try {
        await ctx.invoke('open_install_folder', { path: folderPath });
      } catch (error) {
        ctx.showTerminal(true);
        ctx.log(String(error), 'error');
      }
    }
    return;
  }

  const target = ctx.state.active;
  const product = products.find(p => p.id === target);
  if (!product) return;

  const scope = 'target:' + target;
  if (ctx.isBusy(scope)) return;
  const matches = ctx.state.installations.filter(item => item.target === target);
  const installation = matches[Number(button.dataset.installation ?? 0)] ?? matches[0] ?? null;

  if (action === 'open') {
    if (!installation) return;
    ctx.setBusy(scope, true);
    ctx.renderEditor();
    try {
      await ctx.invoke('open_installation', {
        target,
        path: installation.path,
        proxy: null,
      });
      ctx.log('Opened ' + product.name, 'ok');
    } catch (error) {
      ctx.showTerminal(true);
      ctx.log(String(error), 'error');
    } finally {
      ctx.setBusy(scope, false);
      ctx.renderEditor();
    }
    return;
  }

  if (action === 'uninstall') {
    const ok = await confirmDialog(ctx, {
      title: `Uninstall ${product.name}`,
      message: `Remove ${product.name} and its shortcuts from your system?`,
      detail: installation
        ? `Location: ${installation.path}\nYour accounts, settings, and conversation data will be kept.`
        : 'Your accounts, settings, and conversation data will be kept.',
      confirmLabel: 'Uninstall',
      tone: 'warn',
    });
    if (!ok) return;
  }

  const labelMap = {
    install: 'Installing…',
    update: 'Updating…',
    uninstall: 'Removing…',
  };
  const busyLabel = labelMap[action] || '';

  try {
    const resultMsg = await runWithInteractivePrompts(ctx, scope, busyLabel, product, action, async ({ closeRunning, sudoPassword }) => {
      if (target === 'cli') {
        if (action === 'install') {
          return await ctx.invoke('install_cli', { sudoPassword });
        }
        if (action === 'update') {
          return await ctx.invoke('update_cli', { path: installation?.path ?? null, sudoPassword });
        }
        if (action === 'uninstall') {
          return await ctx.invoke('uninstall_cli', { path: installation?.path ?? null, sudoPassword });
        }
      } else if (target === 'extension') {
        const extOp = action === 'uninstall' ? 'remove' : action;
        return await ctx.invoke('manage_extension', { action: extOp });
      } else {
        const deskOp = action === 'uninstall' ? 'remove' : action;
        return await ctx.invoke('manage_desktop', {
          target,
          action: deskOp,
          path: installation?.path ?? null,
          closeRunning,
          sudoPassword,
        });
      }
      return null;
    });

    if (resultMsg !== null) {
      ctx.log(resultMsg, 'ok');
      await refreshInstallations(ctx);
      if (action === 'install' || action === 'update') {
        void refreshLatestVersions(ctx);
      }
    }
  } catch (error) {
    ctx.showTerminal(true);
    ctx.log(String(error), 'error');
  } finally {
    ctx.state.installProgress.delete(target);
    ctx.setBusy(scope, false);
    ctx.renderEditor();
  }
}

export async function handleProxySubmit(ctx, event) {
  event.preventDefault();
  const target = ctx.state.active;
  const product = products.find(p => p.id === target);
  if (!product) return;

  const group = patchGroupKey(target);
  const scope = 'proxy:' + group;
  if (ctx.isBusy(scope) || ctx.isBusy('target:' + target)) return;

  const fields = event.target.elements;
  const proxy = {
    protocol: fields.namedItem('protocol').value,
    host: fields.namedItem('host').value.trim(),
    port: Number(fields.namedItem('port').value),
    enabled: fields.namedItem('enabled').checked,
  };

  try {
    await ctx.invoke('validate_proxy', { proxy });
    const msg = await runWithInteractivePrompts(ctx, scope, '', product, 'patch', async ({ closeRunning, sudoPassword }) => {
      return await ctx.invoke('set_target_proxy', {
        target,
        enabled: proxy.enabled,
        proxy: proxy.enabled ? proxy : null,
        closeRunning,
        sudoPassword,
      });
    });
    if (msg !== null) {
      ctx.log(msg, proxy.enabled ? 'ok' : 'warn');
      ctx.state.patchState = await ctx.invoke('patch_status').catch(() => ctx.state.patchState);
    }
  } catch (error) {
    ctx.showTerminal(true);
    ctx.log(String(error), 'error');
  } finally {
    ctx.setBusy(scope, false);
    ctx.renderEditor();
  }
}

export async function handlePatchToggle(ctx, event) {
  const toggle = event.target.closest('[data-toggle]');
  if (!toggle) return;
  const kind = toggle.dataset.toggle;
  const enabled = toggle.checked;
  const target = ctx.state.active;
  const product = products.find(p => p.id === target);
  if (!product) return;

  toggle.nextElementSibling.textContent = enabled ? 'On' : 'Off';

  const group = patchGroupKey(target);
  const scope = kind === 'region' ? ('patch:region:' + group) : ('patch:rtl:' + group);
  if (ctx.isBusy(scope)) return;

  try {
    const msg = await runWithInteractivePrompts(ctx, scope, '', product, 'patch', async ({ closeRunning, sudoPassword }) => {
      if (kind === 'region') {
        return await ctx.invoke('set_region_patch', {
          target,
          enabled,
          closeRunning,
          sudoPassword,
        });
      }
      if (kind === 'rtl') {
        return await ctx.invoke('set_rtl_patch', {
          target,
          enabled,
          sudoPassword,
        });
      }
      return null;
    });
    if (msg !== null) {
      ctx.log(msg, enabled ? 'ok' : 'warn');
      ctx.state.patchState = await ctx.invoke('patch_status').catch(() => ctx.state.patchState);
    }
  } catch (error) {
    ctx.showTerminal(true);
    ctx.log(String(error), 'error');
  } finally {
    ctx.setBusy(scope, false);
    ctx.renderEditor();
  }
}
