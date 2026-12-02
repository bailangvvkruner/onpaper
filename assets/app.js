/* OnPaper · 前台交互：主题 / 阅读进度 / 目录高亮 / 图片查看 / 代码复制 */
(function () {
  'use strict';

  var root = document.documentElement;

  // 界面文案跟着页面语言走，脚本里不出现第二种语言的残留
  var LANG = document.body && document.body.getAttribute('data-lang') === 'en' ? 'en' : 'zh';
  var T = {
    zh: {
      themeLight: '切换到浅色模式',
      themeDark: '切换到深色模式',
      copy: '复制',
      copyAria: '复制这段代码',
      copied: '已复制',
      copyFail: '复制失败',
      viewImage: '查看大图',
      close: '关闭',
      toTop: '回到顶部'
    },
    en: {
      themeLight: 'Switch to light mode',
      themeDark: 'Switch to dark mode',
      copy: 'Copy',
      copyAria: 'Copy this code',
      copied: 'Copied',
      copyFail: 'Copy failed',
      viewImage: 'View image',
      close: 'Close',
      toTop: 'Back to top'
    }
  }[LANG];

  /* ---------------- 站内预取：悬停 70ms 后再取，避免划过就下载 ---------------- */
  var connection = navigator.connection || navigator.mozConnection || navigator.webkitConnection;
  var canPrefetch = !(connection && (connection.saveData || /(^|-)2g/.test(connection.effectiveType || '')));
  var prefetched = {};
  var prefetchTimer = null;
  var prefetchTarget = null;

  function prefetch(href) {
    if (!canPrefetch || !href || prefetched[href]) return;
    prefetched[href] = true;
    var link = document.createElement('link');
    link.rel = 'prefetch';
    link.as = 'document';
    link.href = href;
    document.head.appendChild(link);
  }

  document.addEventListener(
    'pointerover',
    function (e) {
      var a = e.target.closest ? e.target.closest('a[href^="/post/"], a[href^="/p/"]') : null;
      if (!a) return;
      var href = a.getAttribute('href');
      prefetchTarget = href;
      clearTimeout(prefetchTimer);
      prefetchTimer = setTimeout(function () {
        if (prefetchTarget === href) prefetch(href);
      }, 70);
    },
    { passive: true }
  );

  document.addEventListener(
    'pointerout',
    function () {
      clearTimeout(prefetchTimer);
      prefetchTarget = null;
    },
    { passive: true }
  );

  document.addEventListener('focusin', function (e) {
    var a = e.target.closest ? e.target.closest('a[href^="/post/"], a[href^="/p/"]') : null;
    if (a) prefetch(a.getAttribute('href'));
  });

  /* ---------------- 主题切换 ---------------- */
  var toggle = document.querySelector('.theme-toggle');
  if (toggle) {
    var sync = function () {
      var dark = root.getAttribute('data-theme') === 'dark';
      toggle.setAttribute('aria-label', dark ? T.themeLight : T.themeDark);
      toggle.setAttribute('aria-pressed', dark ? 'true' : 'false');
    };
    sync();
    toggle.addEventListener('click', function () {
      var next = root.getAttribute('data-theme') === 'dark' ? 'light' : 'dark';
      root.setAttribute('data-theme', next);
      try {
        localStorage.setItem('op-theme', next);
      } catch (e) {
        /* 忽略 */
      }
      sync();
    });
  }

  /* ---------------- 阅读进度 ---------------- */
  var bar = document.querySelector('.progress-bar');
  if (bar) {
    var ticking = false;
    var update = function () {
      ticking = false;
      var doc = root;
      var max = doc.scrollHeight - doc.clientHeight;
      var ratio = max > 0 ? doc.scrollTop / max : 0;
      bar.style.width = Math.min(100, Math.max(0, ratio * 100)) + '%';
    };
    var onScroll = function () {
      if (!ticking) {
        ticking = true;
        window.requestAnimationFrame(update);
      }
    };
    update();
    window.addEventListener('scroll', onScroll, { passive: true });
    window.addEventListener('resize', onScroll);
  }

  /* ---------------- 目录高亮 ---------------- */
  var tocLinks = Array.prototype.slice.call(document.querySelectorAll('.toc-list a'));
  var headings = Array.prototype.slice.call(document.querySelectorAll('.prose h2, .prose h3'));
  if (tocLinks.length && headings.length && 'IntersectionObserver' in window) {
    var linkById = {};
    tocLinks.forEach(function (a) {
      linkById[a.getAttribute('href').slice(1)] = a;
    });

    var visible = {};
    var observer = new IntersectionObserver(
      function (entries) {
        entries.forEach(function (entry) {
          visible[entry.target.id] = entry.isIntersecting;
        });
        var activeId = null;
        for (var i = 0; i < headings.length; i++) {
          if (visible[headings[i].id]) {
            activeId = headings[i].id;
            break;
          }
        }
        tocLinks.forEach(function (a) {
          a.classList.remove('is-active');
        });
        if (activeId && linkById[activeId]) linkById[activeId].classList.add('is-active');
      },
      { rootMargin: '-90px 0px -70% 0px', threshold: 0 }
    );

    headings.forEach(function (h) {
      observer.observe(h);
    });
  }

  /* ---------------- 代码块：复制按钮 ---------------- */
  var pres = document.querySelectorAll('.prose pre');
  Array.prototype.forEach.call(pres, function (pre) {
    if (pre.querySelector('.code-copy')) return;
    var code = pre.querySelector('code');
    if (!code) return;
    var btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'code-copy';
    btn.textContent = T.copy;
    btn.setAttribute('aria-label', T.copyAria);
    btn.addEventListener('click', function () {
      var text = code.innerText;
      var done = function () {
        btn.textContent = T.copied;
        btn.classList.add('is-done');
        setTimeout(function () {
          btn.textContent = T.copy;
          btn.classList.remove('is-done');
        }, 1600);
      };
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(text).then(done, fallback);
      } else {
        fallback();
      }
      function fallback() {
        var ta = document.createElement('textarea');
        ta.value = text;
        ta.setAttribute('readonly', '');
        ta.style.position = 'fixed';
        ta.style.opacity = '0';
        document.body.appendChild(ta);
        ta.select();
        try {
          document.execCommand('copy');
          done();
        } catch (e) {
          btn.textContent = T.copyFail;
        }
        document.body.removeChild(ta);
      }
    });
    pre.appendChild(btn);
  });

  /* ---------------- 表格：窄屏横向滚动 ---------------- */
  Array.prototype.forEach.call(document.querySelectorAll('.prose table'), function (table) {
    if (table.parentElement && table.parentElement.classList.contains('table-scroll')) return;
    var wrap = document.createElement('div');
    wrap.className = 'table-scroll';
    table.parentNode.insertBefore(wrap, table);
    wrap.appendChild(table);
  });

  /* ---------------- 图片查看器 ---------------- */
  var images = Array.prototype.slice.call(document.querySelectorAll('.prose .md-img'));
  if (images.length) {
    var box = document.createElement('div');
    box.className = 'lightbox';
    box.setAttribute('role', 'dialog');
    box.setAttribute('aria-modal', 'true');
    box.setAttribute('aria-label', T.viewImage);
    box.innerHTML =
      '<button type="button" class="lightbox-close" aria-label="' + T.close + '">✕</button><img alt="">';
    document.body.appendChild(box);

    var big = box.querySelector('img');
    var close = function () {
      box.classList.remove('is-open');
      root.classList.remove('is-locked');
    };
    var open = function (src, alt) {
      big.src = src;
      big.alt = alt || '';
      box.classList.add('is-open');
      root.classList.add('is-locked');
    };

    // 事件委托：一百张图也只有一个监听器
    var proseRoot = document.querySelector('.prose');
    if (proseRoot) {
      proseRoot.addEventListener('click', function (e) {
        var img = e.target.closest ? e.target.closest('img.md-img') : null;
        if (img) open(img.currentSrc || img.src, img.alt);
      });
    }
    box.addEventListener('click', function (e) {
      if (e.target === box || e.target.classList.contains('lightbox-close')) close();
    });
    document.addEventListener('keydown', function (e) {
      if (e.key === 'Escape') close();
    });
  }

  /* ---------------- 回到顶部 ---------------- */
  var toTop = document.createElement('button');
  toTop.type = 'button';
  toTop.className = 'to-top';
  toTop.setAttribute('aria-label', T.toTop);
  toTop.innerHTML =
    '<svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true"><path d="M12 19V5M6 11l6-6 6 6" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/></svg>';
  document.body.appendChild(toTop);
  toTop.addEventListener('click', function () {
    window.scrollTo({ top: 0, behavior: 'smooth' });
  });
  var topTicking = false;
  var toggleTop = function () {
    if (topTicking) return;
    topTicking = true;
    window.requestAnimationFrame(function () {
      topTicking = false;
      if (window.scrollY > 640) {
        toTop.classList.add('is-visible');
      } else {
        toTop.classList.remove('is-visible');
        toTop.classList.remove('is-dragging');
      }
    });
  };
  window.addEventListener('scroll', toggleTop, { passive: true });
  toggleTop();

  /* ---------------- 站内快捷键：/ 聚焦搜索 ---------------- */
  document.addEventListener('keydown', function (e) {
    if (e.metaKey || e.ctrlKey || e.altKey) return;
    var tag = (e.target.tagName || '').toLowerCase();
    if (tag === 'input' || tag === 'textarea' || tag === 'select' || e.target.isContentEditable) return;
    if (e.key === '/') {
      var input = document.querySelector('.search-field input');
      if (input) {
        e.preventDefault();
        input.focus();
      }
    }
  });

  /* ---------------- 浏览量：页面是缓存直出的，数字单独取 ---------------- */
  var viewEl = document.querySelector('[data-views-for]');
  if (viewEl && window.fetch) {
    fetch('/views/' + encodeURIComponent(viewEl.getAttribute('data-views-for')), {
      headers: { Accept: 'application/json' },
      credentials: 'same-origin'
    })
      .then(function (res) { return res.ok ? res.json() : null; })
      .then(function (data) {
        if (!data || typeof data.n !== 'number') return;
        var num = viewEl.querySelector('[data-views-n]');
        if (num) num.textContent = String(data.n);
        viewEl.hidden = false;
        var dot = document.querySelector('[data-views-dot]');
        if (dot) dot.hidden = false;
      })
      .catch(function () { /* 拿不到就保持服务端那个数，不影响阅读 */ });
  }
})();
