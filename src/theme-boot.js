(function () {
  const KEY = 'agy.theme';
  let pref = 'system';
  try {
    const saved = localStorage.getItem(KEY);
    if (saved === 'dark' || saved === 'light' || saved === 'system') pref = saved;
  } catch {}
  const sysLight = typeof matchMedia === 'function' && matchMedia('(prefers-color-scheme: light)').matches;
  const resolved = pref === 'system' ? (sysLight ? 'light' : 'dark') : pref;
  document.documentElement.dataset.themePref = pref;
  document.documentElement.dataset.resolvedTheme = resolved;
})();
