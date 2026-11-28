import { confirmDialog, formatAppList, showModal } from './dialog.js';

export const USAGE_AUTO_REFRESH_MS = 90_000;
const MIN_SYNC_PROBE_INTERVAL_MS = 1_000;

export function profilePortrait(state, email) {
  const profile = state.accountMetadata.details[email];
  const portrait = document.createElement('span');
  portrait.className = 'profile-portrait';
  const tier = /\b(ultra|pro|plus)\b/i.exec(profile?.plan ?? '');
  if (tier) portrait.dataset.ring = tier[1].toLowerCase();
  const initials = profile?.name?.trim().split(/\s+/u).slice(0, 2).map(word => [...word][0]).join('') || [...email][0];
  const fallback = () => { portrait.textContent = initials.toUpperCase(); };
  if (/^data:image\/(jpeg|png|webp);base64,[a-z\d+/=]+$/i.test(profile?.avatar ?? '')) {
    const image = document.createElement('img');
    image.alt = '';
    image.addEventListener('error', fallback, { once: true });
    portrait.append(image);
    image.src = profile.avatar;
  } else {
    fallback();
  }
  return portrait;
}

export function renderProfileTree(ctx, tree) {
  const { state } = ctx;
  tree.replaceChildren();
  for (const [id, email] of state.accountByTab) {
    const entry = document.createElement('button');
    entry.type = 'button';
    entry.className = 'tree-item';
    entry.dataset.target = id;
    entry.setAttribute('aria-current', String(state.active === id));
    entry.append(profilePortrait(state, email));

    const label = document.createElement('span');
    label.className = 'tree-label';
    label.textContent = state.accountMetadata.details[email]?.name || email;
    label.dataset.tooltip = email;
    entry.append(label);

    const info = state.accountMetadata.details[email];
    const isActive = state.accountMetadata.last_active === email;
    if (isActive) {
      const dot = document.createElement('span');
      const unsaved = !info?.saved;
      dot.className = unsaved ? 'status-dot is-pending' : 'status-dot';
      dot.dataset.tooltip = unsaved ? 'Active account (not saved)' : 'Active account';
      entry.append(dot);
    } else if (info?.ephemeral) {
      const dot = document.createElement('span');
      dot.className = 'status-dot is-pending';
      dot.dataset.tooltip = 'Not saved';
      entry.append(dot);
    } else if (info?.session_expired || state.usageByEmail.get(email)?.session_expired) {
      const dot = document.createElement('span');
      dot.className = 'status-dot is-expired';
      dot.dataset.tooltip = 'Session expired';
      entry.append(dot);
    }
    tree.append(entry);
  }
  if (state.accountMetadata.keyring_warning) {
    const warn = document.createElement('p');
    warn.className = 'tree-empty is-warn';
    warn.textContent = state.accountMetadata.keyring_warning;
    tree.append(warn);
  } else if (!state.accountByTab.size) {
    tree.innerHTML = '<p class="tree-empty">No Antigravity accounts detected</p>';
  }
}

function formatResetTime(iso) {
  if (!iso) return '';
  const diffMs = Date.parse(iso) - Date.now();
  if (Number.isNaN(diffMs)) return '';
  if (diffMs <= 60_000) return 'Resets in <1m';
  const totalMinutes = Math.floor(diffMs / 60_000);
  const days = Math.floor(totalMinutes / 1440);
  const hours = Math.floor((totalMinutes % 1440) / 60);
  const minutes = totalMinutes % 60;
  if (days > 0) return hours > 0 ? `Resets in ${days}d ${hours}h` : `Resets in ${days}d`;
  if (hours > 0) return minutes > 0 ? `Resets in ${hours}h ${minutes}m` : `Resets in ${hours}h`;
  return `Resets in ${minutes}m`;
}

export function renderProfilePanel(ctx, email) {
  const { state } = ctx;
  const panel = ctx.get('account-panel');
  const profile = state.accountMetadata.details[email];
  const quota = state.usageByEmail.get(email);
  const error = state.usageErrorByEmail.get(email);
  const loading = state.pendingUsage.has(email);
  const plan = quota?.plan || profile?.plan || '';

  panel.replaceChildren();

  if (state.accountMetadata.keyring_warning) {
    const banner = document.createElement('div');
    banner.className = 'keyring-warning-banner';
    banner.textContent = state.accountMetadata.keyring_warning;
    panel.append(banner);
  }

  const header = document.createElement('div');
  header.className = 'profile-header';
  const identity = document.createElement('div');
  identity.className = 'profile-identity';
  identity.append(profilePortrait(state, email));
  const textWrap = document.createElement('div');
  textWrap.className = 'profile-title-wrap';
  const titleRow = document.createElement('div');
  titleRow.className = 'profile-title-row';
  const heading = document.createElement('h2');
  heading.textContent = profile?.name || email;
  titleRow.append(heading);

  const isActive = state.accountMetadata.last_active === email;
  const isSaved = profile?.saved === true;
  const isEphemeral = profile?.ephemeral === true && !isSaved && !isActive;
  const isExpired = Boolean(quota?.session_expired || profile?.session_expired);

  if (isActive) {
    const activeTag = document.createElement('span');
    activeTag.className = 'profile-tag is-active';
    activeTag.textContent = 'Active';
    titleRow.append(activeTag);
  }
  if (!isSaved && (isActive || isEphemeral)) {
    const unsavedTag = document.createElement('span');
    unsavedTag.className = 'profile-tag is-unsaved';
    unsavedTag.textContent = 'Not saved';
    titleRow.append(unsavedTag);
  }
  if (isExpired) {
    const expTag = document.createElement('span');
    expTag.className = 'profile-tag is-expired';
    expTag.textContent = 'Session expired';
    titleRow.append(expTag);
  }

  textWrap.append(titleRow);
  if (profile?.name) {
    const subEmail = document.createElement('p');
    subEmail.className = 'sub';
    subEmail.textContent = email;
    textWrap.append(subEmail);
  }
  identity.append(textWrap);
  header.append(identity);

  const actions = document.createElement('div');
  actions.className = 'actions';
  const profileBusy = ctx.isBusy('profile:' + email);
  if (!isActive && (isSaved || isEphemeral)) {
    const switchBtn = document.createElement('button');
    switchBtn.type = 'button';
    switchBtn.className = 'action primary';
    switchBtn.dataset.action = 'switch-profile';
    switchBtn.textContent = profileBusy ? 'Switching…' : 'Switch';
    switchBtn.disabled = profileBusy;
    actions.append(switchBtn);
  }
  if (!isSaved && (isActive || isEphemeral)) {
    const saveBtn = document.createElement('button');
    saveBtn.type = 'button';
    saveBtn.className = isActive ? 'action primary' : 'action';
    saveBtn.dataset.action = 'save-profile';
    saveBtn.textContent = profileBusy ? 'Saving…' : 'Save';
    saveBtn.disabled = profileBusy;
    actions.append(saveBtn);
  }
  if (isSaved) {
    const delBtn = document.createElement('button');
    delBtn.type = 'button';
    delBtn.className = 'action';
    delBtn.dataset.action = 'delete-profile';
    delBtn.textContent = 'Delete';
    delBtn.disabled = profileBusy;
    actions.append(delBtn);
  }
  if (actions.childElementCount) header.append(actions);
  panel.append(header);

  const usageSection = document.createElement('section');
  usageSection.setAttribute('aria-label', 'Antigravity usage');
  const usageHeading = document.createElement('div');
  usageHeading.className = 'usage-heading';
  const h3 = document.createElement('h3');
  h3.textContent = 'Usage';
  if (plan) {
    const planSpan = document.createElement('span');
    planSpan.className = 'sub';
    planSpan.textContent = ' · ' + plan;
    h3.append(planSpan);
  }
  const refreshBtn = document.createElement('button');
  refreshBtn.type = 'button';
  refreshBtn.className = 'action';
  refreshBtn.dataset.action = 'refresh-usage';
  refreshBtn.textContent = loading ? 'Refreshing…' : 'Refresh';
  refreshBtn.disabled = loading;
  usageHeading.append(h3, refreshBtn);
  usageSection.append(usageHeading);

  const results = document.createElement('div');
  results.setAttribute('aria-live', 'polite');
  results.setAttribute('aria-busy', String(loading));

  if (loading && !quota) {
    const msg = document.createElement('p');
    msg.className = 'sub';
    msg.textContent = 'Loading usage…';
    results.append(msg);
  } else if (quota?.verification) {
    const card = document.createElement('div');
    card.className = 'verification-card';
    const msg = document.createElement('p');
    msg.className = 'verification-title';
    msg.textContent = quota.verification.message || 'Google requires account verification to continue.';
    const hint = document.createElement('p');
    hint.className = 'sub';
    hint.textContent = `Complete verification for ${email} in your browser, then click Refresh.`;
    card.append(msg, hint);

    const btnRow = document.createElement('div');
    btnRow.className = 'actions verification-actions';
    if (quota.verification.url) {
      const verifyBtn = document.createElement('button');
      verifyBtn.type = 'button';
      verifyBtn.className = 'action primary';
      verifyBtn.dataset.action = 'open-url';
      verifyBtn.dataset.url = quota.verification.url;
      verifyBtn.textContent = quota.verification.label || 'Verify Account';
      btnRow.append(verifyBtn);
    }
    if (quota.verification.learn_more_url) {
      const moreBtn = document.createElement('button');
      moreBtn.type = 'button';
      moreBtn.className = 'action';
      moreBtn.dataset.action = 'open-url';
      moreBtn.dataset.url = quota.verification.learn_more_url;
      moreBtn.textContent = 'Learn more';
      btnRow.append(moreBtn);
    }
    if (btnRow.childElementCount) card.append(btnRow);
    results.append(card);
  } else if (isExpired && !quota?.groups?.length) {
    const card = document.createElement('div');
    card.className = 'session-expired-card';
    const title = document.createElement('p');
    title.className = 'session-expired-title';
    title.textContent = 'Session expired';
    const hint = document.createElement('p');
    hint.className = 'sub';
    hint.textContent = quota?.description || 'Sign in to this account again in Antigravity.';
    card.append(title, hint);
    results.append(card);
  } else if (error && !quota) {
    const msg = document.createElement('p');
    msg.className = 'sub usage-error';
    msg.textContent = error;
    results.append(msg);
  } else if (!quota?.groups?.length) {
    const msg = document.createElement('p');
    msg.className = 'sub';
    msg.textContent = 'No quota information available.';
    results.append(msg);
  } else {
    if (error) {
      const warn = document.createElement('p');
      warn.className = 'sub usage-warning';
      warn.textContent = `Refresh failed: ${error}`;
      results.append(warn);
    }
    for (const group of quota.groups) {
      const block = document.createElement('div');
      block.className = 'model-quota';
      const title = document.createElement('h4');
      title.textContent = group.display_name;
      block.append(title);
      if (group.description) {
        const desc = document.createElement('p');
        desc.className = 'sub quota-group-desc';
        desc.textContent = group.description;
        block.append(desc);
      }
      const buckets = group.buckets || [];
      if (!buckets.length && !group.description) {
        const empty = document.createElement('p');
        empty.className = 'sub';
        empty.textContent = 'No active limits reported for this group.';
        block.append(empty);
      }
      for (const bucket of buckets) {
        const row = document.createElement('div');
        row.className = 'quota-window';
        const label = document.createElement('span');
        label.className = 'quota-label';
        label.textContent = bucket.display_name;
        row.append(label);

        const hasFraction = !bucket.disabled && typeof bucket.remaining_fraction === 'number';
        const percent = hasFraction ? Math.max(0, Math.min(100, Math.round(bucket.remaining_fraction * 100))) : 0;
        const bar = document.createElement('progress');
        bar.max = 100;
        bar.value = percent;
        if (bucket.disabled) {
          bar.dataset.level = 'disabled';
        } else if (hasFraction) {
          if (bucket.remaining_fraction < 0.1) bar.dataset.level = 'critical';
          else if (bucket.remaining_fraction < 0.25) bar.dataset.level = 'low';
        }
        bar.setAttribute('aria-label', `${group.display_name}, ${bucket.display_name}`);
        row.append(bar);

        const pct = document.createElement('span');
        pct.textContent = bucket.disabled
          ? 'Unavailable'
          : hasFraction
            ? `${percent}% left`
            : (bucket.remaining_amount || '—');
        row.append(pct);

        const showReset = !bucket.disabled && (!hasFraction || bucket.remaining_fraction < 1);
        const resetText = (showReset ? formatResetTime(bucket.reset_time) : '') || bucket.description || '';
        if (resetText) {
          const reset = document.createElement('span');
          reset.className = 'quota-reset';
          reset.textContent = resetText;
          row.append(reset);
        }
        block.append(row);
      }
      results.append(block);
    }
    if (quota.description) {
      const footer = document.createElement('p');
      footer.className = 'sub quota-note';
      footer.textContent = quota.description;
      results.append(footer);
    }
  }

  usageSection.append(results);
  panel.append(usageSection);
}

export async function loadUsage(ctx, email, force = false) {
  const { state } = ctx;
  if (state.pendingUsage.has(email)) return;
  state.pendingUsage.add(email);
  ctx.syncProgressBar();
  if (force) state.usageErrorByEmail.delete(email);
  if (state.accountByTab.get(state.active) === email) renderProfilePanel(ctx, email);
  try {
    const quota = await ctx.invoke('fetch_profile_quota', { email, force });
    state.usageByEmail.set(email, quota);
    state.usageFetchedAt.set(email, Date.now());
    state.usageErrorByEmail.delete(email);
    if (state.accountMetadata.details[email]) {
      if (quota.plan) state.accountMetadata.details[email].plan = quota.plan;
      state.accountMetadata.details[email].session_expired = Boolean(quota.session_expired);
    }
    if (state.sidebar === 'accounts') ctx.renderSidebar();
  } catch (error) {
    const message = String(error);
    state.usageFetchedAt.set(email, Date.now());
    state.usageErrorByEmail.set(email, message);
    ctx.log(`Quota fetch failed for ${email}: ${message}`, 'error');
  } finally {
    state.pendingUsage.delete(email);
    ctx.syncProgressBar();
    if (state.accountByTab.get(state.active) === email) renderProfilePanel(ctx, email);
  }
}

export function showProfiles(ctx, metadata) {
  const { state } = ctx;
  state.accountMetadata = metadata;
  const emails = Object.keys(metadata.details).sort((a, b) => {
    if (a === metadata.last_active) return -1;
    if (b === metadata.last_active) return 1;
    const aEph = Boolean(metadata.details[a]?.ephemeral);
    const bEph = Boolean(metadata.details[b]?.ephemeral);
    if (aEph !== bEph) return aEph ? -1 : 1;
    return a.localeCompare(b);
  });
  const previous = [...state.accountByTab.keys()];
  state.accountByTab.clear();
  for (const email of emails) state.accountByTab.set('profile-' + encodeURIComponent(email), email);
  for (const id of previous) {
    if (!state.accountByTab.has(id) && state.tabs.some(tab => tab.id === id)) ctx.closeTab(id);
  }
  if (state.sidebar === 'accounts') ctx.renderSidebar();
  if (state.tabs.some(tab => state.accountByTab.has(tab.id))) ctx.renderTabs();
  if (state.accountByTab.has(state.active)) ctx.renderEditor();
}

export async function runProfileAction(ctx, action, email) {
  const { state } = ctx;
  const scope = 'profile:' + email;
  if (ctx.isBusy(scope)) return;

  if (action === 'delete-profile') {
    const confirmed = await confirmDialog(ctx, {
      title: 'Delete Profile',
      message: `Remove ${email} from saved profiles?`,
      confirmLabel: 'Delete',
      tone: 'warn',
    });
    if (!confirmed) return;
  }

  let saveCurrent = false;
  if (action === 'switch-profile') {
    const activeEmail = state.accountMetadata.last_active;
    const activeUnsaved = Boolean(
      activeEmail && activeEmail !== email && !state.accountMetadata.details[activeEmail]?.saved
    );
    const running = await ctx.invoke('running_session_apps').catch(() => []);
    const list = formatAppList(running);
    const plural = running.length > 1;
    const closeDetail = running.length ? `${list} will be closed before switching.` : '';

    if (running.length) {
      ctx.showTerminal(true);
      ctx.log(
        `Detected open ${plural ? 'applications' : 'application'}: ${list}. Waiting for confirmation before switching accounts.`,
        'warn'
      );
    }

    if (activeUnsaved) {
      const choice = await showModal(ctx, {
        title: 'Switch Account',
        message: `Save ${activeEmail} before switching to ${email}?`,
        detail: closeDetail,
        confirmLabel: 'Save & Switch',
        secondaryLabel: "Don't Save",
        cancelLabel: 'Cancel',
        tone: 'warn',
      });
      if (choice === 'cancel') {
        if (running.length) ctx.log(`Account switch canceled — kept ${list} open.`, 'info');
        return;
      }
      saveCurrent = choice === 'confirm';
    } else {
      const confirmed = await confirmDialog(ctx, {
        title: 'Switch Account',
        message: `Switch active account to ${email}?`,
        detail: closeDetail,
        confirmLabel: 'Switch',
        cancelLabel: 'Cancel',
        tone: running.length ? 'warn' : 'info',
      });
      if (!confirmed) {
        if (running.length) ctx.log(`Account switch canceled — kept ${list} open.`, 'info');
        return;
      }
    }
    ctx.showTerminal(true);
    ctx.log(`Switching active account to ${email}…`, 'info');
  }

  ctx.setBusy(scope, true);
  ctx.renderEditor();
  try {
    const cmd = action.replace('-', '_');
    const payload = action === 'switch-profile'
      ? { email, closeRunning: true, saveCurrent }
      : { email };
    const updated = await ctx.invoke(cmd, payload);
    showProfiles(ctx, updated);
    if (action === 'save-profile') {
      state.usageErrorByEmail.delete(email);
    } else if (action === 'delete-profile') {
      ctx.log(`Removed saved profile ${email}.`, 'warn');
    } else if (action === 'switch-profile') {
      ctx.log(`Switched active account to ${email}.`, 'ok');
    }
  } catch (error) {
    ctx.showTerminal(true);
    ctx.log(String(error), 'error');
  } finally {
    ctx.setBusy(scope, false);
    ctx.renderEditor();
  }
}

let syncProbeRunning = false;
let lastSyncProbeAt = 0;

export function triggerSmartProfileSync(ctx) {
  if (syncProbeRunning || ctx.hasBusyPrefix('profile:')) return;
  const now = Date.now();
  if (now - lastSyncProbeAt < MIN_SYNC_PROBE_INTERVAL_MS) return;
  syncProbeRunning = true;
  lastSyncProbeAt = now;
  ctx.invoke('sync_profiles_if_changed')
    .then(updated => {
      if (updated) showProfiles(ctx, updated);
    })
    .catch(() => {})
    .finally(() => {
      syncProbeRunning = false;
    });
}

export async function initProfiles(ctx) {
  let focusTimer = null;

  window.addEventListener('focus', () => {
    if (focusTimer) clearTimeout(focusTimer);
    focusTimer = setTimeout(() => {
      focusTimer = null;
      triggerSmartProfileSync(ctx);
    }, 300);
  });

  try {
    if (window.__TAURI__?.event?.listen) {
      window.__TAURI__.event.listen('profile-updated', event => {
        if (event?.payload) showProfiles(ctx, event.payload);
      });
      window.__TAURI__.event.listen('terminal-log', event => {
        if (event?.payload?.message) ctx.log(event.payload.message, event.payload.level || 'info');
      });
    }
    showProfiles(ctx, await ctx.invoke('cached_profiles'));
    showProfiles(ctx, await ctx.invoke('scan_profiles'));
  } catch (error) {
    ctx.log('Could not read local profile metadata: ' + error, 'error');
  }
}
