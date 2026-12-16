import { promptPasswordModal } from './dialog.js';
import { refreshInstallations } from './programs.js';

const THEME_STORAGE_KEY = 'agy.theme';
export const APP_UPDATE_INTERVAL_MS = 6 * 60 * 60 * 1000;

const ELEVATION_REQUIRED_PREFIX = 'ELEVATION_REQUIRED:';
const ELEVATION_INVALID_PREFIX = 'ELEVATION_INVALID_PASSWORD:';

const INSTALL_KIND_LABELS = {
  windows_nsis: 'Windows Setup',
  linux_deb: 'Debian Package',
  linux_rpm: 'RPM Package',
  linux_app_image: 'AppImage',
  linux_user_install: 'Linux User Install',
  dev_build: 'Development Build',
  manual_package: 'Manual Package',
};

let mediaQuery = null;
let updateModalOpen = false;
let updateInstalling = false;
let stagingInFlight = false;
let migrationModalOpen = false;
let migrationRunning = false;

function escapeHtml(value) {
  return String(value ?? '')
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;');
}

function formatBytes(bytes) {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB'];
  let idx = 0;
  let val = bytes;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx += 1;
  }
  return `${val.toFixed(idx === 0 ? 0 : 1)} ${units[idx]}`;
}

export function getThemePreference() {
  try {
    const saved = localStorage.getItem(THEME_STORAGE_KEY);
    if (saved === 'dark' || saved === 'light' || saved === 'system') return saved;
  } catch {}
  return 'system';
}

export function resolveTheme(pref) {
  if (pref === 'dark' || pref === 'light') return pref;
  const prefersLight = typeof matchMedia === 'function' && matchMedia('(prefers-color-scheme: light)').matches;
  return prefersLight ? 'light' : 'dark';
}

export function applyThemePreference(ctx, pref, persist = true) {
  const valid = pref === 'dark' || pref === 'light' || pref === 'system' ? pref : 'system';
  if (persist) {
    try {
      localStorage.setItem(THEME_STORAGE_KEY, valid);
    } catch {}
  }
  const resolved = resolveTheme(valid);
  document.documentElement.dataset.themePref = valid;
  document.documentElement.dataset.resolvedTheme = resolved;
  ctx.root.dataset.themePref = valid;
  ctx.root.dataset.resolvedTheme = resolved;
  ctx.state.themePref = valid;
  if (ctx.state.active === 'settings') {
    renderSettingsPanel(ctx);
  }
}

export function renderAboutPanel(ctx) {
  const panel = ctx.get('about-panel');
  if (!panel) return;
  const about = ctx.state.aboutInfo ?? {
    version: '0.1.0',
    author: 'Hiddenioum',
    license: 'GPL-3.0 License',
    environment: /^Win/.test(navigator.platform) ? 'Windows x64 · Tauri v2' : 'Linux x64 · Tauri v2',
    githubProfileUrl: 'https://github.com/Hiddenioum',
    githubRepoUrl: 'https://github.com/Hiddenioum/agy-toolkit',
    githubReleasesUrl: 'https://github.com/Hiddenioum/agy-toolkit/releases',
    githubIssuesUrl: 'https://github.com/Hiddenioum/agy-toolkit/issues/new',
  };
  const upd = ctx.state.appUpdate;
  const checking = ctx.isBusy('app-update-check');
  const hasNew = Boolean(upd?.updateAvailable);

  let statusBadge = '';
  if (checking) {
    statusBadge = '<span class="version-badge">Checking…</span>';
  } else if (hasNew && upd.readyToInstall) {
    const toneClass = upd.mandatory ? 'is-mandatory' : '';
    statusBadge = `<span class="update-badge ${toneClass}">${ctx.icon('arrow-up')}v${escapeHtml(upd.latestVersion)} ready</span>`;
  } else if (hasNew && stagingInFlight) {
    statusBadge = `<span class="version-badge">Downloading v${escapeHtml(upd.latestVersion)}…</span>`;
  } else if (hasNew) {
    const toneClass = upd.mandatory ? 'is-mandatory' : '';
    statusBadge = `<span class="update-badge ${toneClass}">${ctx.icon('arrow-up')}v${escapeHtml(upd.latestVersion)} ${upd.mandatory ? 'required' : 'available'}</span>`;
  } else {
    statusBadge = `<span class="about-uptodate-badge">${ctx.icon('check')}Up to date</span>`;
  }

  let primaryUpdateBtn = '';
  if (hasNew) {
    if (stagingInFlight && !upd.readyToInstall) {
      primaryUpdateBtn = `<button type="button" class="action primary" disabled>Downloading…</button>`;
    } else {
      const label = upd.canSelfInstall ? 'Restart to Update' : 'Download Release';
      primaryUpdateBtn = `<button type="button" class="action primary" data-action="quick-restart-update" ${updateInstalling ? 'disabled' : ''}>${updateInstalling ? 'Restarting…' : label}</button>`;
    }
  } else {
    primaryUpdateBtn = `<button type="button" class="action" data-action="check-app-update" ${checking ? 'disabled' : ''}>${checking ? 'Checking…' : 'Check for Updates'}</button>`;
  }

  panel.innerHTML = `
    <div class="about-hero-card">
      <div class="about-hero-identity">
        <div class="about-logo-tile" aria-hidden="true">
          <svg aria-hidden="true"><use href="#agy-icon-brand"></use></svg>
        </div>
        <div class="about-hero-copy">
          <div class="about-title-row">
            <h2>AGY Toolkit</h2>
            <span class="version-badge">v${escapeHtml(about.version)}</span>
            ${statusBadge}
          </div>
          <p class="sub">Manage local Antigravity installations, patches, and saved accounts.</p>
        </div>
      </div>
      <div class="actions">
        ${primaryUpdateBtn}
      </div>
    </div>

    <div class="about-meta-grid">
      <div class="about-meta-card">
        <span class="about-meta-label">Author</span>
        <button type="button" class="about-author-link" data-action="open-url" data-url="${escapeHtml(about.githubProfileUrl)}" data-tooltip="${escapeHtml(about.githubProfileUrl)}">
          ${ctx.icon('github')}<span>${escapeHtml(about.author)}</span>
        </button>
      </div>
      <div class="about-meta-card">
        <span class="about-meta-label">License</span>
        <span class="about-meta-value">${escapeHtml(about.license)}</span>
      </div>
      <div class="about-meta-card">
        <span class="about-meta-label">Environment</span>
        <span class="about-meta-value" data-tooltip="${escapeHtml(INSTALL_KIND_LABELS[about.installKind] || about.environment)}">${escapeHtml(about.environment)}</span>
      </div>
    </div>

    <div class="program-settings about-links-card">
      <div class="setting">
        <div>
          <p class="setting-title">Open Source on GitHub</p>
          <p class="description">If AGY Toolkit is useful to you, consider starring the repository on GitHub.</p>
        </div>
        <div class="actions">
          <button type="button" class="action star-btn" data-action="open-url" data-url="${escapeHtml(about.githubRepoUrl)}" data-tooltip="${escapeHtml(about.githubRepoUrl)}">
            ${ctx.icon('star')}<span>Star on GitHub</span>
          </button>
        </div>
      </div>
      <div class="setting">
        <div>
          <p class="setting-title">Feedback &amp; Release Notes</p>
          <p class="description">Report bugs, request features, or browse version changelogs on GitHub.</p>
        </div>
        <div class="actions">
          <button type="button" class="action" data-action="open-url" data-url="${escapeHtml(about.githubReleasesUrl)}" data-tooltip="${escapeHtml(about.githubReleasesUrl)}">Changelog</button>
          <button type="button" class="action" data-action="open-url" data-url="${escapeHtml(about.githubIssuesUrl)}" data-tooltip="${escapeHtml(about.githubIssuesUrl)}">Report Issue</button>
        </div>
      </div>
    </div>
  `;
}

export function renderSettingsPanel(ctx) {
  const panel = ctx.get('settings-panel');
  if (!panel) return;
  const currentPref = ctx.state.themePref || getThemePreference();
  const options = [
    { id: 'system', label: 'System' },
    { id: 'dark', label: 'Dark' },
    { id: 'light', label: 'Light' },
  ];

  panel.innerHTML = `
    <div class="heading-actions settings-header">
      <div class="program-heading">
        <div class="program-title-row">
          <h2>Settings</h2>
        </div>
        <p class="sub">Workbench preferences.</p>
      </div>
    </div>
    <div class="program-settings">
      <div class="setting">
        <div>
          <p class="setting-title">Color Theme</p>
          <p class="description">Follow your system theme automatically or pick a fixed appearance.</p>
        </div>
        <div class="theme-segmented" role="radiogroup" aria-label="Color Theme">
          ${options.map(opt => `
            <button
              type="button"
              class="theme-segment"
              role="radio"
              data-action="set-theme"
              data-theme="${opt.id}"
              aria-checked="${currentPref === opt.id}"
            >${opt.label}</button>
          `).join('')}
        </div>
      </div>
    </div>
  `;
}

function syncUpdateDot(ctx) {
  const dot = ctx.get('about-update-dot');
  const quickBtn = ctx.get('activity-update-btn');
  const upd = ctx.state.appUpdate;
  const hasNew = Boolean(upd?.updateAvailable);
  const showQuick = hasNew && (Boolean(upd?.readyToInstall) || !upd?.canSelfInstall);

  if (quickBtn) {
    quickBtn.hidden = !showQuick;
    quickBtn.disabled = updateInstalling;
    if (showQuick) {
      const tip = !upd.canSelfInstall
        ? `Download AGY Toolkit v${upd.latestVersion}`
        : upd.requiresPassword
          ? `Install update v${upd.latestVersion} & restart`
          : `Restart to update (v${upd.latestVersion})`;
      quickBtn.dataset.tooltip = tip;
      quickBtn.setAttribute('aria-label', tip);
    }
  }

  if (dot) {
    dot.hidden = !(hasNew && !showQuick && upd?.mandatory);
    dot.classList.toggle('is-mandatory', Boolean(upd?.mandatory));
  }
}

async function stageUpdateInBackground(ctx) {
  const upd = ctx.state.appUpdate;
  if (!upd?.updateAvailable || !upd?.canSelfInstall || upd?.readyToInstall || stagingInFlight) {
    return;
  }
  stagingInFlight = true;
  if (ctx.state.active === 'about') renderAboutPanel(ctx);
  try {
    const readyInfo = await ctx.invoke('prepare_app_update');
    ctx.state.appUpdate = readyInfo;
  } catch {
    // Silent retry on next scheduled check or manual click
  } finally {
    stagingInFlight = false;
    syncUpdateDot(ctx);
    if (ctx.state.active === 'about') renderAboutPanel(ctx);
  }
}

export async function quickRestartForUpdate(ctx) {
  const info = ctx.state.appUpdate;
  if (!info?.updateAvailable || updateInstalling) return;
  if (info.mandatory && !updateModalOpen) {
    openAppUpdateModal(ctx, info);
    return;
  }
  if (!info.canSelfInstall) {
    await ctx.invoke('open_verification_url', { url: info.releaseUrl }).catch(() => {});
    return;
  }

  let promptMsg = '';
  let errorText = '';
  let sudoPassword = null;

  while (true) {
    updateInstalling = true;
    syncUpdateDot(ctx);
    if (ctx.state.active === 'about') renderAboutPanel(ctx);

    try {
      await ctx.invoke('install_app_update', { sudoPassword });
      return;
    } catch (rawErr) {
      updateInstalling = false;
      syncUpdateDot(ctx);
      if (ctx.state.active === 'about') renderAboutPanel(ctx);

      const msg = String(rawErr ?? '');
      if (msg.startsWith(ELEVATION_REQUIRED_PREFIX)) {
        promptMsg = msg.slice(ELEVATION_REQUIRED_PREFIX.length).trim()
          || 'Administrator privileges are required to install the AGY Toolkit update.';
        errorText = '';
      } else if (msg.startsWith(ELEVATION_INVALID_PREFIX)) {
        promptMsg = promptMsg
          || 'Administrator privileges are required to install the AGY Toolkit update.';
        errorText = msg.slice(ELEVATION_INVALID_PREFIX.length).trim()
          || 'Incorrect password. Please try again.';
      } else {
        ctx.showTerminal(true);
        ctx.log('App update failed: ' + msg, 'error');
        return;
      }

      const entered = await promptPasswordModal(ctx, {
        title: `Update AGY Toolkit to v${info.latestVersion}`,
        message: promptMsg,
        confirmLabel: 'Update & Restart',
        errorText,
      });
      if (entered === null) return;
      sudoPassword = entered;
    }
  }
}

function updateModalProgressDom(ctx, payload) {
  const wrap = ctx.get('update-progress-wrap');
  const phaseEl = ctx.get('update-phase');
  const statsEl = ctx.get('update-stats');
  const fillEl = ctx.get('update-fill');
  if (!wrap || !phaseEl || !statsEl || !fillEl) return;

  if (!payload || payload.done) {
    if (!updateInstalling) wrap.hidden = true;
    return;
  }

  wrap.hidden = false;
  phaseEl.textContent = payload.phase || 'Downloading update…';
  const parts = [];
  if (Number.isFinite(payload.downloadedBytes) && Number.isFinite(payload.totalBytes) && payload.totalBytes > 0) {
    parts.push(`${formatBytes(payload.downloadedBytes)} / ${formatBytes(payload.totalBytes)}`);
  }
  if (Number.isFinite(payload.speedBps) && payload.speedBps > 0) {
    parts.push(`${formatBytes(payload.speedBps)}/s`);
  }
  if (Number.isFinite(payload.percent)) {
    parts.push(`${payload.percent}%`);
  }
  statsEl.textContent = parts.join(' · ');

  if (Number.isFinite(payload.percent)) {
    fillEl.classList.remove('is-indeterminate');
    fillEl.style.width = `${Math.max(0, Math.min(100, payload.percent))}%`;
  } else {
    fillEl.classList.add('is-indeterminate');
    fillEl.style.width = '';
  }
}

function updateMigrationProgressDom(ctx, payload) {
  const wrap = ctx.get('migration-progress-wrap');
  const phaseEl = ctx.get('migration-phase');
  const statsEl = ctx.get('migration-stats');
  const fillEl = ctx.get('migration-fill');
  if (!wrap || !phaseEl || !statsEl || !fillEl) return;

  if (!payload || payload.done) {
    if (!migrationRunning) wrap.hidden = true;
    return;
  }

  wrap.hidden = false;
  phaseEl.textContent = payload.phase || 'Migrating…';
  statsEl.textContent = Number.isFinite(payload.percent) ? `${payload.percent}%` : '';

  if (Number.isFinite(payload.percent)) {
    fillEl.classList.remove('is-indeterminate');
    fillEl.style.width = `${Math.max(0, Math.min(100, payload.percent))}%`;
  } else {
    fillEl.classList.add('is-indeterminate');
    fillEl.style.width = '';
  }
}

export function openMigrationModal(ctx, plan) {
  if (!plan?.needed || migrationModalOpen) return;
  const modal = ctx.get('migration-modal');
  const iconEl = ctx.get('migration-icon');
  const descEl = ctx.get('migration-desc');
  const listEl = ctx.get('migration-list');
  const progressWrap = ctx.get('migration-progress-wrap');
  const authWrap = ctx.get('migration-auth-wrap');
  const pwInput = ctx.get('migration-password');
  const errorEl = ctx.get('migration-error');
  const quitBtn = ctx.get('migration-quit');
  const continueBtn = ctx.get('migration-continue');
  if (!modal || !listEl) return;

  migrationModalOpen = true;
  migrationRunning = false;

  iconEl.dataset.tone = 'info';
  iconEl.innerHTML = ctx.icon('info');
  descEl.textContent = plan.summary
    || 'AGY Toolkit will move installations into your user directory (~/.local) so future updates run without a password.';

  listEl.replaceChildren();
  for (const item of plan.items || []) {
    const li = document.createElement('li');
    li.className = 'migration-task-item';

    const head = document.createElement('div');
    head.className = 'migration-task-head';

    const title = document.createElement('span');
    title.className = 'migration-task-title';
    title.textContent = item.title || 'Move installation';
    head.append(title);

    if (item.willCloseRunning) {
      const badge = document.createElement('span');
      badge.className = 'migration-task-badge';
      badge.textContent = 'Will close app';
      head.append(badge);
    }

    const detail = document.createElement('span');
    detail.className = 'migration-task-detail';
    detail.textContent = item.detail || '';

    li.append(head, detail);
    listEl.append(li);
  }

  progressWrap.hidden = true;
  authWrap.hidden = !plan.requiresPassword;
  pwInput.value = '';
  pwInput.classList.remove('has-error');
  errorEl.textContent = '';
  errorEl.hidden = true;
  quitBtn.disabled = false;
  continueBtn.disabled = false;
  continueBtn.textContent = 'Continue';

  modal.hidden = false;
  if (plan.requiresPassword) {
    pwInput.focus();
  } else {
    continueBtn.focus();
  }

  const cleanup = () => {
    document.removeEventListener('keydown', onKeyDown, true);
    quitBtn.removeEventListener('click', onQuit);
    continueBtn.removeEventListener('click', onContinue);
    pwInput.removeEventListener('input', onPwInput);
  };

  const startMigration = async () => {
    if (migrationRunning) return;
    let sudoPassword = null;
    if (!authWrap.hidden) {
      sudoPassword = pwInput.value;
      if (!sudoPassword) {
        errorEl.textContent = 'Please enter your system password to continue.';
        errorEl.hidden = false;
        pwInput.classList.add('has-error');
        pwInput.focus();
        return;
      }
    }

    errorEl.hidden = true;
    pwInput.classList.remove('has-error');
    migrationRunning = true;
    quitBtn.disabled = true;
    continueBtn.disabled = true;
    continueBtn.textContent = 'Migrating…';
    updateMigrationProgressDom(ctx, { phase: 'Preparing migration…', percent: null, done: false });

    try {
      const outcome = await ctx.invoke('run_migration', { sudoPassword });
      migrationRunning = false;
      cleanup();
      migrationModalOpen = false;
      modal.hidden = true;
      if (outcome && !outcome.restarted) {
        if (outcome.summary) ctx.log(outcome.summary, 'ok');
        await refreshInstallations(ctx);
        setTimeout(() => {
          void checkAppUpdates(ctx, { manual: false });
        }, 400);
      }
    } catch (rawErr) {
      migrationRunning = false;
      progressWrap.hidden = true;
      quitBtn.disabled = false;
      continueBtn.disabled = false;
      continueBtn.textContent = 'Continue';

      const msg = String(rawErr ?? '');
      if (msg.startsWith(ELEVATION_REQUIRED_PREFIX)) {
        authWrap.hidden = false;
        errorEl.textContent = msg.slice(ELEVATION_REQUIRED_PREFIX.length).trim()
          || 'Administrator privileges are required once to remove old system installations.';
        errorEl.hidden = false;
        pwInput.value = '';
        pwInput.focus();
        return;
      }
      if (msg.startsWith(ELEVATION_INVALID_PREFIX)) {
        authWrap.hidden = false;
        errorEl.textContent = msg.slice(ELEVATION_INVALID_PREFIX.length).trim()
          || 'Incorrect password. Please try again.';
        errorEl.hidden = false;
        pwInput.classList.add('has-error');
        pwInput.select();
        pwInput.focus();
        return;
      }

      errorEl.textContent = msg || 'Migration failed.';
      errorEl.hidden = false;
      ctx.log('Migration failed: ' + msg, 'error');
    }
  };

  const onQuit = () => {
    if (!migrationRunning) {
      void ctx.invoke('quit_application');
    }
  };

  const onContinue = () => {
    void startMigration();
  };

  const onPwInput = () => {
    if (!errorEl.hidden) {
      errorEl.hidden = true;
      pwInput.classList.remove('has-error');
    }
  };

  const onKeyDown = event => {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
    } else if (event.key === 'Enter' && document.activeElement === pwInput) {
      event.preventDefault();
      event.stopPropagation();
      void startMigration();
    } else if (event.key === 'Tab') {
      const focusable = [!authWrap.hidden ? pwInput : null, quitBtn, continueBtn]
        .filter(el => el && !el.disabled);
      if (!focusable.length) return;
      const idx = focusable.indexOf(document.activeElement);
      event.preventDefault();
      const next = event.shiftKey
        ? (idx <= 0 ? focusable.length - 1 : idx - 1)
        : (idx < 0 || idx >= focusable.length - 1 ? 0 : idx + 1);
      focusable[next].focus();
    }
  };

  cleanup();
  document.addEventListener('keydown', onKeyDown, true);
  quitBtn.addEventListener('click', onQuit);
  continueBtn.addEventListener('click', onContinue);
  pwInput.addEventListener('input', onPwInput);
}

export function openAppUpdateModal(ctx, info) {
  if (!info?.updateAvailable) return;
  const modal = ctx.get('update-modal');
  const iconEl = ctx.get('update-icon');
  const titleEl = ctx.get('update-title');
  const pillEl = ctx.get('update-pill');
  const descEl = ctx.get('update-desc');
  const notesEl = ctx.get('update-notes');
  const progressWrap = ctx.get('update-progress-wrap');
  const authWrap = ctx.get('update-auth-wrap');
  const pwInput = ctx.get('update-password');
  const errorEl = ctx.get('update-error');
  const dismissBtn = ctx.get('update-dismiss');
  const installBtn = ctx.get('update-install');

  const mandatory = Boolean(info.mandatory);
  updateModalOpen = true;
  updateInstalling = false;

  iconEl.dataset.tone = mandatory ? 'warn' : 'info';
  iconEl.innerHTML = ctx.icon(mandatory ? 'warning' : 'info');
  titleEl.textContent = mandatory
    ? `Update Required — v${info.latestVersion}`
    : `Update Available — v${info.latestVersion}`;

  pillEl.textContent = mandatory ? 'Mandatory' : 'New Release';
  pillEl.className = 'update-kind-pill ' + (mandatory ? 'is-mandatory' : 'is-optional');
  pillEl.hidden = false;

  descEl.textContent = mandatory
    ? `Version ${info.latestVersion} is required to continue using AGY Toolkit (installed: v${info.currentVersion}).`
    : `AGY Toolkit v${info.latestVersion} is ready to install (installed: v${info.currentVersion}).`;

  if (info.notes) {
    notesEl.textContent = info.notes;
    notesEl.hidden = false;
  } else {
    notesEl.textContent = '';
    notesEl.hidden = true;
  }

  progressWrap.hidden = true;
  authWrap.hidden = true;
  pwInput.value = '';
  pwInput.classList.remove('has-error');
  errorEl.textContent = '';
  errorEl.hidden = true;

  dismissBtn.textContent = mandatory ? 'Quit' : 'Later';
  dismissBtn.disabled = false;
  installBtn.textContent = info.canSelfInstall ? 'Update & Restart' : 'Download Release';
  installBtn.disabled = false;

  modal.hidden = false;
  installBtn.focus();

  const cleanup = () => {
    document.removeEventListener('keydown', onKeyDown, true);
    modal.removeEventListener('click', onBackdrop);
    dismissBtn.removeEventListener('click', onDismiss);
    installBtn.removeEventListener('click', onInstall);
    pwInput.removeEventListener('input', onPwInput);
  };

  const closeOptional = () => {
    if (mandatory || updateInstalling) return;
    cleanup();
    updateModalOpen = false;
    modal.hidden = true;
  };

  const startInstall = async () => {
    if (updateInstalling) return;
    let sudoPassword = null;
    if (!authWrap.hidden) {
      sudoPassword = pwInput.value;
      if (!sudoPassword) {
        errorEl.textContent = 'Please enter your system password to install the update.';
        errorEl.hidden = false;
        pwInput.classList.add('has-error');
        pwInput.focus();
        return;
      }
    }

    errorEl.hidden = true;
    pwInput.classList.remove('has-error');
    updateInstalling = true;
    installBtn.disabled = true;
    dismissBtn.disabled = true;
    installBtn.textContent = 'Updating…';
    updateModalProgressDom(ctx, { phase: 'Starting update…', percent: null, done: false });

    try {
      await ctx.invoke('install_app_update', { sudoPassword });
      if (!info.canSelfInstall && !mandatory) {
        updateInstalling = false;
        cleanup();
        updateModalOpen = false;
        modal.hidden = true;
      }
    } catch (rawErr) {
      updateInstalling = false;
      progressWrap.hidden = true;
      installBtn.disabled = false;
      dismissBtn.disabled = false;
      installBtn.textContent = info.canSelfInstall ? 'Update & Restart' : 'Download Release';

      const msg = String(rawErr ?? '');
      if (msg.startsWith(ELEVATION_REQUIRED_PREFIX)) {
        authWrap.hidden = false;
        errorEl.textContent = msg.slice(ELEVATION_REQUIRED_PREFIX.length).trim()
          || 'Administrator privileges are required to install this update.';
        errorEl.hidden = false;
        pwInput.value = '';
        pwInput.focus();
        return;
      }
      if (msg.startsWith(ELEVATION_INVALID_PREFIX)) {
        authWrap.hidden = false;
        errorEl.textContent = msg.slice(ELEVATION_INVALID_PREFIX.length).trim()
          || 'Incorrect password. Please try again.';
        errorEl.hidden = false;
        pwInput.classList.add('has-error');
        pwInput.select();
        pwInput.focus();
        return;
      }

      errorEl.textContent = msg || 'Update failed.';
      errorEl.hidden = false;
      ctx.log('App update failed: ' + msg, 'error');
    }
  };

  const onDismiss = () => {
    if (updateInstalling) return;
    if (mandatory) {
      void ctx.invoke('quit_application');
    } else {
      closeOptional();
    }
  };

  const onInstall = () => {
    void startInstall();
  };

  const onBackdrop = event => {
    if (event.target === modal && !mandatory && !updateInstalling) {
      closeOptional();
    }
  };

  const onPwInput = () => {
    if (!errorEl.hidden) {
      errorEl.hidden = true;
      pwInput.classList.remove('has-error');
    }
  };

  const onKeyDown = event => {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      if (!mandatory && !updateInstalling) closeOptional();
    } else if (event.key === 'Enter' && document.activeElement === pwInput) {
      event.preventDefault();
      event.stopPropagation();
      void startInstall();
    } else if (event.key === 'Tab') {
      const focusable = [!authWrap.hidden ? pwInput : null, dismissBtn, installBtn]
        .filter(el => el && !el.disabled);
      if (!focusable.length) return;
      const idx = focusable.indexOf(document.activeElement);
      event.preventDefault();
      const next = event.shiftKey
        ? (idx <= 0 ? focusable.length - 1 : idx - 1)
        : (idx < 0 || idx >= focusable.length - 1 ? 0 : idx + 1);
      focusable[next].focus();
    }
  };

  cleanup();
  document.addEventListener('keydown', onKeyDown, true);
  modal.addEventListener('click', onBackdrop);
  dismissBtn.addEventListener('click', onDismiss);
  installBtn.addEventListener('click', onInstall);
  pwInput.addEventListener('input', onPwInput);
}

export async function checkAppUpdates(ctx, { manual = false } = {}) {
  if (ctx.isBusy('app-update-check')) return;
  ctx.setBusy('app-update-check', true);
  if (ctx.state.active === 'about') renderAboutPanel(ctx);

  try {
    const info = await ctx.invoke('check_app_update', { force: manual });
    ctx.state.appUpdate = info;
    syncUpdateDot(ctx);
    if (ctx.state.active === 'about') renderAboutPanel(ctx);

    if (info.updateAvailable) {
      if (info.mandatory && !updateModalOpen) {
        openAppUpdateModal(ctx, info);
      }
      void stageUpdateInBackground(ctx);
      if (manual) {
        ctx.log(
          info.readyToInstall
            ? `AGY Toolkit v${info.latestVersion} is ready — click Restart to Update.`
            : `Downloading AGY Toolkit v${info.latestVersion} in the background…`,
          info.mandatory ? 'warn' : 'ok',
        );
      }
    } else if (manual) {
      ctx.log(`AGY Toolkit v${info.currentVersion} is up to date.`, 'ok');
    }
  } catch (error) {
    if (manual) {
      ctx.showTerminal(true);
      ctx.log('Could not check for AGY Toolkit updates: ' + error, 'error');
    }
  } finally {
    ctx.setBusy('app-update-check', false);
    if (ctx.state.active === 'about') renderAboutPanel(ctx);
  }
}

export async function initSystem(ctx) {
  applyThemePreference(ctx, getThemePreference(), false);

  if (typeof matchMedia === 'function') {
    mediaQuery = matchMedia('(prefers-color-scheme: light)');
    mediaQuery.addEventListener('change', () => {
      if (getThemePreference() === 'system') {
        applyThemePreference(ctx, 'system', false);
      }
    });
  }

  if (window.__TAURI__?.event?.listen) {
    window.__TAURI__.event.listen('app-update-progress', event => {
      updateModalProgressDom(ctx, event?.payload);
    });
    window.__TAURI__.event.listen('migration-progress', event => {
      updateMigrationProgressDom(ctx, event?.payload);
    });
    window.__TAURI__.event.listen('app-update-ready', event => {
      if (event?.payload) {
        ctx.state.appUpdate = event.payload;
        syncUpdateDot(ctx);
        if (ctx.state.active === 'about') renderAboutPanel(ctx);
      }
    });
  }

  try {
    ctx.state.aboutInfo = await ctx.invoke('app_about_info');
    if (ctx.state.active === 'about') renderAboutPanel(ctx);
  } catch {}

  const migPlan = await ctx.invoke('check_migration_plan').catch(() => null);
  if (migPlan?.needed) {
    openMigrationModal(ctx, migPlan);
  } else {
    setTimeout(() => {
      void checkAppUpdates(ctx, { manual: false });
    }, 1100);
  }

  setInterval(() => {
    if (!migrationModalOpen) {
      void checkAppUpdates(ctx, { manual: false });
    }
  }, APP_UPDATE_INTERVAL_MS);
}
