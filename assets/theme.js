(function () {
  try {
    var stored = localStorage.getItem('op-theme');
    var theme = stored;
    if (theme !== 'light' && theme !== 'dark') {
      theme = window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches
        ? 'dark'
        : 'light';
    }
    document.documentElement.setAttribute('data-theme', theme);
  } catch (e) {
    /* 隐私模式下忽略，交给 CSS 的 prefers-color-scheme 兜底 */
  }
})();
