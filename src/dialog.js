let activeModalResolve = null;

export function formatAppList(items) {
  if (!items?.length) return '';
  if (items.length === 1) return items[0];
  if (items.length === 2) return `${items[0]} and ${items[1]}`;
  return `${items.slice(0, -1).join(', ')}, and ${items[items.length - 1]}`;
}

export function showModal(ctx, {
  title,
  message,
  detail = '',
  confirmLabel = 'Confirm',
  secondaryLabel = '',
  cancelLabel = 'Cancel',
  tone = 'warn',
}) {
  if (activeModalResolve) activeModalResolve('cancel');
  const modal = ctx.get('modal');
  const iconEl = ctx.get('modal-icon');
  const titleEl = ctx.get('modal-title');
  const descEl = ctx.get('modal-desc');
  const detailEl = ctx.get('modal-detail');
  const inputWrap = ctx.get('modal-input-wrap');
  const passwordInput = ctx.get('modal-password');
  const errorEl = ctx.get('modal-error');
  const cancelBtn = ctx.get('modal-cancel');
  const secondaryBtn = ctx.get('modal-secondary');
  const confirmBtn = ctx.get('modal-confirm');
  const previousFocus = document.activeElement;

  if (inputWrap) inputWrap.hidden = true;
  if (passwordInput) passwordInput.value = '';
  if (errorEl) {
    errorEl.textContent = '';
    errorEl.hidden = true;
  }

  iconEl.dataset.tone = tone;
  iconEl.innerHTML = ctx.icon(tone === 'info' ? 'account' : 'warning');
  titleEl.textContent = title;
  descEl.textContent = message;
  detailEl.textContent = detail;
  detailEl.hidden = !detail;
  cancelBtn.textContent = cancelLabel;
  secondaryBtn.textContent = secondaryLabel;
  secondaryBtn.hidden = !secondaryLabel;
  confirmBtn.textContent = confirmLabel;
  modal.hidden = false;
  confirmBtn.focus();

  return new Promise(resolve => {
    const finish = choice => {
      if (activeModalResolve !== finish) return;
      activeModalResolve = null;
      modal.hidden = true;
      secondaryBtn.hidden = true;
      document.removeEventListener('keydown', onKeyDown, true);
      modal.removeEventListener('click', onBackdropClick);
      cancelBtn.removeEventListener('click', onCancel);
      secondaryBtn.removeEventListener('click', onSecondary);
      confirmBtn.removeEventListener('click', onConfirm);
      if (previousFocus?.focus) previousFocus.focus();
      resolve(choice);
    };
    const onCancel = () => finish('cancel');
    const onSecondary = () => finish('secondary');
    const onConfirm = () => finish('confirm');
    const onBackdropClick = event => {
      if (event.target === modal) finish('cancel');
    };
    const onKeyDown = event => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        finish('cancel');
      } else if (event.key === 'Tab') {
        const focusable = secondaryLabel
          ? [cancelBtn, secondaryBtn, confirmBtn]
          : [cancelBtn, confirmBtn];
        const idx = focusable.indexOf(document.activeElement);
        event.preventDefault();
        const next = event.shiftKey
          ? (idx <= 0 ? focusable.length - 1 : idx - 1)
          : (idx < 0 || idx >= focusable.length - 1 ? 0 : idx + 1);
        focusable[next].focus();
      }
    };
    activeModalResolve = finish;
    document.addEventListener('keydown', onKeyDown, true);
    modal.addEventListener('click', onBackdropClick);
    cancelBtn.addEventListener('click', onCancel);
    secondaryBtn.addEventListener('click', onSecondary);
    confirmBtn.addEventListener('click', onConfirm);
  });
}

export async function confirmDialog(ctx, options) {
  return (await showModal(ctx, options)) === 'confirm';
}

export function promptPasswordModal(ctx, {
  title = 'Authentication Required',
  message = 'Administrator privileges are required to complete this action.',
  detail = '',
  confirmLabel = 'Authenticate',
  cancelLabel = 'Cancel',
  errorText = '',
}) {
  if (activeModalResolve) activeModalResolve(null);
  const modal = ctx.get('modal');
  const iconEl = ctx.get('modal-icon');
  const titleEl = ctx.get('modal-title');
  const descEl = ctx.get('modal-desc');
  const detailEl = ctx.get('modal-detail');
  const inputWrap = ctx.get('modal-input-wrap');
  const passwordInput = ctx.get('modal-password');
  const errorEl = ctx.get('modal-error');
  const cancelBtn = ctx.get('modal-cancel');
  const secondaryBtn = ctx.get('modal-secondary');
  const confirmBtn = ctx.get('modal-confirm');
  const previousFocus = document.activeElement;

  iconEl.dataset.tone = 'info';
  iconEl.innerHTML = ctx.icon('lock');
  titleEl.textContent = title;
  descEl.textContent = message;
  detailEl.textContent = detail;
  detailEl.hidden = !detail;
  secondaryBtn.hidden = true;
  cancelBtn.textContent = cancelLabel;
  confirmBtn.textContent = confirmLabel;

  inputWrap.hidden = false;
  passwordInput.value = '';
  errorEl.textContent = errorText;
  errorEl.hidden = !errorText;
  passwordInput.classList.toggle('has-error', Boolean(errorText));

  modal.hidden = false;
  passwordInput.focus();

  return new Promise(resolve => {
    const finish = result => {
      if (activeModalResolve !== finish) return;
      activeModalResolve = null;
      passwordInput.value = '';
      passwordInput.classList.remove('has-error');
      inputWrap.hidden = true;
      errorEl.textContent = '';
      errorEl.hidden = true;
      modal.hidden = true;
      document.removeEventListener('keydown', onKeyDown, true);
      modal.removeEventListener('click', onBackdropClick);
      cancelBtn.removeEventListener('click', onCancel);
      confirmBtn.removeEventListener('click', onConfirm);
      passwordInput.removeEventListener('input', onInput);
      if (previousFocus?.focus) previousFocus.focus();
      resolve(result);
    };

    const submit = () => {
      const value = passwordInput.value;
      if (!value) {
        errorEl.textContent = 'Please enter your system password.';
        errorEl.hidden = false;
        passwordInput.classList.add('has-error');
        passwordInput.focus();
        return;
      }
      finish(value);
    };

    const onInput = () => {
      if (!errorEl.hidden) {
        errorEl.hidden = true;
        passwordInput.classList.remove('has-error');
      }
    };
    const onCancel = () => finish(null);
    const onConfirm = () => submit();
    const onBackdropClick = event => {
      if (event.target === modal) finish(null);
    };
    const onKeyDown = event => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        finish(null);
      } else if (event.key === 'Enter' && document.activeElement === passwordInput) {
        event.preventDefault();
        event.stopPropagation();
        submit();
      } else if (event.key === 'Tab') {
        const focusable = [passwordInput, cancelBtn, confirmBtn];
        const idx = focusable.indexOf(document.activeElement);
        event.preventDefault();
        const next = event.shiftKey
          ? (idx <= 0 ? focusable.length - 1 : idx - 1)
          : (idx < 0 || idx >= focusable.length - 1 ? 0 : idx + 1);
        focusable[next].focus();
      }
    };

    activeModalResolve = finish;
    document.addEventListener('keydown', onKeyDown, true);
    modal.addEventListener('click', onBackdropClick);
    cancelBtn.addEventListener('click', onCancel);
    confirmBtn.addEventListener('click', onConfirm);
    passwordInput.addEventListener('input', onInput);
  });
}
