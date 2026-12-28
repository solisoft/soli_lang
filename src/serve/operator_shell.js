/* Progressive-enhancement helpers for /__soli/* pages:
 * - Day/Night theme toggle (persisted in localStorage)
 * - Collapsible sidebar (persisted on desktop, drawer on mobile)
 * - Copy buttons on .codebox blocks ([data-copy]); a click anywhere on the box copies too
 * - PreviewStage viewport & background switches ([data-stage])
 * - Client-side quick filter ([data-filter-input] / [data-filter-item])
 * - Page finder ([data-find], Ctrl K or Cmd K) over the links of the sidebar
 * - Keyboard shortcuts: `[` sidebar, `t` theme, `/` focus search/filter
 */
(function () {
  var root = document.documentElement;
  var mq = window.matchMedia && window.matchMedia('(prefers-color-scheme: light)');

  function currentTheme() {
    var explicit = root.dataset.theme;
    if (explicit === 'light' || explicit === 'dark') return explicit;
    return mq && mq.matches ? 'light' : 'dark';
  }

  function setTheme(theme) {
    root.dataset.theme = theme;
    try { localStorage.setItem('soli-console-theme', theme); } catch (_) {}
    document.querySelectorAll('[data-theme-toggle]').forEach(function (btn) {
      btn.textContent = theme === 'dark' ? 'Day' : 'Night';
      btn.setAttribute('aria-pressed', theme === 'light' ? 'true' : 'false');
    });
  }

  document.querySelectorAll('[data-theme-toggle]').forEach(function (btn) {
    btn.textContent = currentTheme() === 'dark' ? 'Day' : 'Night';
    btn.addEventListener('click', function () {
      setTheme(currentTheme() === 'dark' ? 'light' : 'dark');
    });
  });

  // Sidebar collapse (desktop) / drawer (mobile)
  function isMobile() { return window.innerWidth <= 860; }
  function toggleSidebar() {
    if (isMobile()) {
      root.dataset.sidebar = root.dataset.sidebar === 'open' ? '' : 'open';
    } else {
      var collapsed = root.dataset.sidebar === 'collapsed';
      root.dataset.sidebar = collapsed ? '' : 'collapsed';
      try { localStorage.setItem('soli-console-sidebar', root.dataset.sidebar); } catch (_) {}
    }
  }
  document.querySelectorAll('[data-sidebar-toggle]').forEach(function (btn) {
    btn.addEventListener('click', toggleSidebar);
  });
  // The page on screen stays in sight in a sidebar longer than the window.
  document.querySelectorAll('.sidebar nav [aria-current="page"]').forEach(function (link) {
    var nav = link.closest('nav');
    var above = link.getBoundingClientRect().top - nav.getBoundingClientRect().top;
    if (above + link.offsetHeight > nav.clientHeight) nav.scrollTop += above - nav.clientHeight / 2;
  });
  var backdrop = document.getElementById('sb-backdrop');
  if (backdrop) {
    backdrop.addEventListener('click', function () { root.dataset.sidebar = ''; });
  }

  // Copy buttons for .codebox / textarea
  function copyFrom(btn) {
    var sel = btn.getAttribute('data-copy-target');
    var el = sel ? document.querySelector(sel) : null;
    var text = el ? ('value' in el && el.value !== undefined ? el.value : el.textContent) : '';
    if (!text || !navigator.clipboard) return;
    navigator.clipboard.writeText(text).then(function () {
      if (!btn.dataset.label) btn.dataset.label = btn.textContent;
      btn.textContent = 'Copied';
      clearTimeout(btn._copied);
      btn._copied = setTimeout(function () { btn.textContent = btn.dataset.label; }, 1400);
    }).catch(function () {});
  }
  document.querySelectorAll('[data-copy-target]').forEach(function (btn) {
    btn.addEventListener('click', function (e) {
      e.stopPropagation();
      copyFrom(btn);
    });
  });
  // A click anywhere on a code box copies it, unless the click ended a
  // selection: part of the text can still be selected and copied by hand.
  document.querySelectorAll('.codebox').forEach(function (box) {
    var btn = box.querySelector('[data-copy-target]');
    if (!btn) return;
    box.classList.add('copyable');
    box.title = 'Click to copy';
    box.addEventListener('click', function () {
      var picked = window.getSelection ? String(window.getSelection()) : '';
      if (picked.length > 0) return;
      copyFrom(btn);
    });
  });

  // PreviewStage controls (width + background)
  document.querySelectorAll('[data-stage]').forEach(function (stage) {
    var frame = stage.querySelector('iframe');
    var canvas = stage.querySelector('.stage-canvas');
    stage.querySelectorAll('[data-stage-width]').forEach(function (btn) {
      btn.addEventListener('click', function () {
        var w = btn.getAttribute('data-stage-width');
        if (frame && w) frame.style.maxWidth = w;
        stage.querySelectorAll('[data-stage-width]').forEach(function (b) {
          b.setAttribute('aria-pressed', b === btn ? 'true' : 'false');
        });
      });
    });
    stage.querySelectorAll('[data-stage-bg]').forEach(function (btn) {
      btn.addEventListener('click', function () {
        var bg = btn.getAttribute('data-stage-bg');
        if (canvas && bg) canvas.setAttribute('data-bg', bg);
        stage.querySelectorAll('[data-stage-bg]').forEach(function (b) {
          b.setAttribute('aria-pressed', b === btn ? 'true' : 'false');
        });
      });
    });
  });

  // Instant client-side filter for galleries and test lists
  document.querySelectorAll('[data-filter-input]').forEach(function (input) {
    var group = input.getAttribute('data-filter-input');
    var items = document.querySelectorAll('[data-filter-item="' + group + '"]');
    var counter = document.querySelector('[data-filter-count="' + group + '"]');
    function apply() {
      var q = input.value.trim().toLowerCase();
      var shown = 0;
      items.forEach(function (item) {
        var hay = (item.getAttribute('data-filter-text') || item.textContent || '').toLowerCase();
        var match = !q || hay.indexOf(q) !== -1;
        item.hidden = !match;
        if (match) shown++;
      });
      if (counter) counter.textContent = shown + ' / ' + items.length;
    }
    input.addEventListener('input', apply);
  });

  // Status filter buttons (e.g. Tests page)
  document.querySelectorAll('[data-status-filter]').forEach(function (bar) {
    var group = bar.getAttribute('data-status-filter');
    var items = document.querySelectorAll('[data-status-item="' + group + '"]');
    var buttons = bar.querySelectorAll('[data-status-val]');
    buttons.forEach(function (btn) {
      btn.addEventListener('click', function () {
        var want = btn.getAttribute('data-status-val');
        buttons.forEach(function (b) { b.setAttribute('aria-pressed', b === btn ? 'true' : 'false'); });
        items.forEach(function (item) {
          var st = item.getAttribute('data-status') || '';
          item.hidden = !(want === 'all' || st === want);
        });
      });
    });
  });

  // Page finder: the sidebar's own links, so it lists what this server serves
  var finder = document.querySelector('[data-find]');
  if (finder && window.HTMLDialogElement) {
    var links = Array.prototype.slice.call(document.querySelectorAll('.sections a'));
    var dialog = document.createElement('dialog');
    var field = document.createElement('input');
    var results = document.createElement('div');
    var chosen = 0;
    dialog.className = 'finder';
    dialog.setAttribute('aria-label', 'Go to a console page');
    field.placeholder = 'Find a tool or page…';
    field.setAttribute('aria-label', 'Find a tool or page');
    dialog.append(field, results);
    document.body.append(dialog);

    var choose = function (i) {
      var found = results.querySelectorAll('a');
      if (!found.length) return;
      chosen = (i + found.length) % found.length;
      found.forEach(function (el, j) { el.classList.toggle('chosen', j === chosen); });
      found[chosen].scrollIntoView({ block: 'nearest' });
    };
    var search = function () {
      var q = field.value.trim().toLowerCase();
      results.replaceChildren();
      links.forEach(function (link) {
        if ((link.textContent + ' ' + link.pathname).toLowerCase().indexOf(q) === -1) return;
        var result = link.cloneNode(true);
        var path = document.createElement('small');
        result.removeAttribute('aria-current');
        path.textContent = link.pathname;
        result.append(path);
        results.append(result);
      });
      if (!results.childElementCount) results.textContent = 'No matching pages.';
      choose(0);
    };
    var openFinder = function () {
      field.value = '';
      dialog.showModal();
      search();
      field.focus();
    };
    field.addEventListener('input', search);
    field.addEventListener('keydown', function (e) {
      if (e.key === 'Enter') {
        var target = results.querySelector('.chosen');
        if (target) target.click();
      } else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault();
        choose(chosen + (e.key === 'ArrowDown' ? 1 : -1));
      }
    });
    dialog.addEventListener('click', function (e) { if (e.target === dialog) dialog.close(); });
    finder.addEventListener('click', openFinder);
    if (navigator.platform.indexOf('Mac') !== -1) finder.querySelector('kbd').textContent = '⌘ K';
    document.addEventListener('keydown', function (e) {
      if (!(e.ctrlKey || e.metaKey) || e.key.toLowerCase() !== 'k') return;
      e.preventDefault();
      if (dialog.open) dialog.close(); else openFinder();
    });
  }

  // Keyboard shortcuts
  document.addEventListener('keydown', function (e) {
    if (e.metaKey || e.ctrlKey || e.altKey) return;
    var tag = (e.target && e.target.tagName) || '';
    if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return;
    if (e.key === '[') {
      toggleSidebar();
    } else if (e.key === 't') {
      setTheme(currentTheme() === 'dark' ? 'light' : 'dark');
    } else if (e.key === '/') {
      var search = document.querySelector('input[type="search"]');
      if (search) { e.preventDefault(); search.focus(); }
    }
  });
})();
