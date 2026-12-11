(() => {
  // 1. Top Reading Progress Bar + Back-to-Top Button
  const progressBar = document.createElement('div');
  progressBar.className = 'scroll-progress';
  document.body.appendChild(progressBar);

  const backTop = document.createElement('button');
  backTop.className = 'back-top';
  backTop.title = 'Back to top';
  backTop.setAttribute('aria-label', 'Back to top');
  backTop.textContent = '↑';
  backTop.addEventListener('click', () => window.scrollTo({ top: 0, behavior: 'smooth' }));
  document.body.appendChild(backTop);

  let rafPending = false;
  function onScrollFrame() {
    rafPending = false;
    const docH = document.documentElement.scrollHeight - window.innerHeight;
    const pct = docH > 0 ? Math.min(100, Math.max(0, (window.scrollY / docH) * 100)) : 0;
    progressBar.style.width = pct.toFixed(1) + '%';
    backTop.classList.toggle('visible', window.scrollY > 420);
    updateActiveNav();
  }
  window.addEventListener('scroll', () => {
    if (!rafPending) {
      rafPending = true;
      requestAnimationFrame(onScrollFrame);
    }
  }, { passive: true });

  // 2. Live Command Reference Search + Category Filter + Count + Ctrl+K / '/' Shortcut
  const searchInput = document.getElementById('cmd-search');
  const chips = Array.from(document.querySelectorAll('.chip'));
  const tbody = document.querySelector('#cmd-table tbody');
  const rows = tbody ? Array.from(tbody.querySelectorAll('tr')) : [];
  const metaEl = document.getElementById('cmd-meta');
  let activeCat = 'all';

  // Style category badges automatically
  const catClassMap = {
    ai: 'cat-ai',
    gfx: 'cat-gfx',
    sys: 'cat-sys',
    net: 'cat-net',
    files: 'cat-files',
    games: 'cat-games',
  };
  for (const row of rows) {
    const cat = row.dataset.cat || '';
    const cell = row.children[1];
    if (cell && !cell.querySelector('.cat-pill')) {
      const pill = document.createElement('span');
      pill.className = 'cat-pill ' + (catClassMap[cat] || '');
      pill.textContent = cell.textContent.trim();
      cell.textContent = '';
      cell.appendChild(pill);
    }
  }

  let emptyRow = null;
  if (tbody) {
    emptyRow = document.createElement('tr');
    emptyRow.className = 'hidden';
    emptyRow.innerHTML = '<td colspan="3" style="text-align:center;color:var(--text-dim);padding:20px;">No commands match your filter.</td>';
    tbody.appendChild(emptyRow);
  }

  function filterCommands() {
    const q = (searchInput ? searchInput.value : '').trim().toLowerCase();
    let shown = 0;
    for (const row of rows) {
      const cat = row.dataset.cat || '';
      const text = row.textContent.toLowerCase();
      const matchCat = activeCat === 'all' || cat === activeCat;
      const matchQ = !q || text.includes(q);
      const vis = matchCat && matchQ;
      row.classList.toggle('hidden', !vis);
      if (vis) shown++;
    }
    if (emptyRow) emptyRow.classList.toggle('hidden', shown > 0);
    if (metaEl) {
      metaEl.textContent = `Showing ${shown} of ${rows.length} commands`;
    }
  }

  if (searchInput) {
    searchInput.addEventListener('input', filterCommands);
  }
  for (const chip of chips) {
    chip.addEventListener('click', () => {
      activeCat = chip.dataset.cat || 'all';
      chips.forEach((c) => c.classList.toggle('active', c === chip));
      filterCommands();
    });
  }
  filterCommands();

  // Sidebar quick-search button + Ctrl+K / '/' shortcut
  function focusCmdSearch() {
    if (!searchInput) return;
    document.getElementById('commands')?.scrollIntoView({ behavior: 'smooth', block: 'start' });
    setTimeout(() => {
      searchInput.focus();
      searchInput.select();
    }, 250);
  }
  const kbdHint = document.getElementById('kbd-search-trigger');
  if (kbdHint) kbdHint.addEventListener('click', focusCmdSearch);

  document.addEventListener('keydown', (e) => {
    const tag = document.activeElement?.tagName;
    const typing = tag === 'INPUT' || tag === 'TEXTAREA';
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
      e.preventDefault();
      focusCmdSearch();
    } else if (!typing && e.key === '/') {
      e.preventDefault();
      focusCmdSearch();
    }
  });

  // 3. Enhanced Screenshot Lightbox (Next / Prev + Keyboard + Counter + Hover Zoom Pill)
  const shots = Array.from(document.querySelectorAll('.shot'));
  const lb = document.getElementById('lightbox');
  const lbImg = document.getElementById('lightbox-img');
  const lbCap = document.getElementById('lightbox-cap');
  const lbCounter = document.getElementById('lightbox-counter');
  const lbClose = document.getElementById('lightbox-close');
  const lbPrev = document.getElementById('lb-prev');
  const lbNext = document.getElementById('lb-next');
  let lbIndex = 0;

  // Wrap shot images for smooth zoom + hover pill
  shots.forEach((card, idx) => {
    const img = card.querySelector('img');
    if (img && !card.querySelector('.shot-img-wrap')) {
      const wrap = document.createElement('div');
      wrap.className = 'shot-img-wrap';
      img.parentNode.insertBefore(wrap, img);
      wrap.appendChild(img);
      const pill = document.createElement('span');
      pill.className = 'shot-zoom-pill';
      pill.textContent = 'Expand ⤢';
      wrap.appendChild(pill);
    }
    card.addEventListener('click', () => openLightbox(idx));
  });

  function renderLightbox() {
    const card = shots[lbIndex];
    if (!card || !lbImg || !lbCap) return;
    const img = card.querySelector('img');
    const cap = card.querySelector('figcaption');
    if (img) lbImg.src = img.src;
    lbCap.textContent = cap ? cap.textContent : '';
    if (lbCounter) lbCounter.textContent = `${lbIndex + 1} / ${shots.length}`;
  }

  function openLightbox(idx) {
    if (!lb || shots.length === 0) return;
    lbIndex = (idx + shots.length) % shots.length;
    renderLightbox();
    lb.classList.add('open');
  }
  function closeLightbox() {
    if (lb) lb.classList.remove('open');
  }
  function stepLightbox(delta) {
    if (!lb || !lb.classList.contains('open')) return;
    lbIndex = (lbIndex + delta + shots.length) % shots.length;
    renderLightbox();
  }

  if (lbClose) lbClose.addEventListener('click', closeLightbox);
  if (lbPrev) lbPrev.addEventListener('click', (e) => { e.stopPropagation(); stepLightbox(-1); });
  if (lbNext) lbNext.addEventListener('click', (e) => { e.stopPropagation(); stepLightbox(1); });
  if (lb) lb.addEventListener('click', (e) => { if (e.target === lb) closeLightbox(); });
  document.addEventListener('keydown', (e) => {
    if (!lb || !lb.classList.contains('open')) return;
    if (e.key === 'Escape') closeLightbox();
    else if (e.key === 'ArrowLeft') stepLightbox(-1);
    else if (e.key === 'ArrowRight') stepLightbox(1);
  });

  // 4. Terminal-Chrome Code Blocks + One-Click Copy
  function guessLang(codeText) {
    if (codeText.includes('pub trait ') || codeText.includes('fn name(&self)')) return 'rust';
    if (codeText.includes('fn fib(') || codeText.includes('for i = 0 to')) return 'arnsscript';
    if (codeText.includes('cargo run') || codeText.includes('git clone')) return 'shell';
    return 'arnsos';
  }

  document.querySelectorAll('pre').forEach((pre) => {
    const code = pre.querySelector('code');
    if (!code || pre.parentElement?.classList.contains('code-wrap')) return;

    const wrap = document.createElement('div');
    wrap.className = 'code-wrap';

    const head = document.createElement('div');
    head.className = 'code-head';
    head.innerHTML = `<div class="code-dots"><span></span><span></span><span></span><span class="code-lang">${guessLang(code.textContent)}</span></div>`;

    const btn = document.createElement('button');
    btn.className = 'copy-btn';
    btn.textContent = 'Copy';
    btn.addEventListener('click', async () => {
      try {
        await navigator.clipboard.writeText(code.textContent);
        btn.textContent = '✓ Copied';
        btn.classList.add('copied');
        setTimeout(() => {
          btn.textContent = 'Copy';
          btn.classList.remove('copied');
        }, 1500);
      } catch {
        btn.textContent = 'Error';
      }
    });
    head.appendChild(btn);

    pre.parentNode.insertBefore(wrap, pre);
    wrap.appendChild(head);
    wrap.appendChild(pre);
  });

  // 5. Scroll-Reveal Animation (IntersectionObserver)
  const revealTargets = document.querySelectorAll('.card, .shot, section h2');
  if ('IntersectionObserver' in window) {
    const io = new IntersectionObserver(
      (entries) => {
        for (const e of entries) {
          if (e.isIntersecting) {
            e.target.classList.add('in-view');
            io.unobserve(e.target);
          }
        }
      },
      { threshold: 0.08, rootMargin: '0px 0px -30px 0px' }
    );
    revealTargets.forEach((el) => {
      el.classList.add('reveal');
      io.observe(el);
    });
  }

  // 6. Mobile Sidebar Toggle + Active Section Spy
  const sidebar = document.querySelector('.sidebar');
  const mobBtn = document.getElementById('mobile-toggle');
  if (mobBtn && sidebar) {
    mobBtn.addEventListener('click', () => sidebar.classList.toggle('open'));
    sidebar.querySelectorAll('a').forEach((a) => {
      a.addEventListener('click', () => sidebar.classList.remove('open'));
    });
  }

  const navLinks = Array.from(document.querySelectorAll('.nav-link[href^="#"]'));
  const sections = navLinks
    .map((l) => document.querySelector(l.getAttribute('href')))
    .filter(Boolean);

  function updateActiveNav() {
    let cur = sections[0];
    for (const s of sections) {
      if (s.getBoundingClientRect().top <= 130) cur = s;
    }
    if (cur) {
      navLinks.forEach((l) => {
        l.classList.toggle('active', l.getAttribute('href') === '#' + cur.id);
      });
    }
  }
  updateActiveNav();
})();
