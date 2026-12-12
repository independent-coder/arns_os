(() => {
  // 1. Dark / Light Theme Toggle (persisted)
  const root = document.documentElement;
  const themeBtn = document.getElementById('theme-toggle');
  const savedTheme = localStorage.getItem('arnsos-docs-theme');
  if (savedTheme === 'light' || savedTheme === 'dark') {
    root.dataset.theme = savedTheme;
  }
  function syncThemeBtn() {
    if (!themeBtn) return;
    const isLight = root.dataset.theme === 'light';
    themeBtn.textContent = isLight ? 'Dark' : 'Light';
  }
  syncThemeBtn();
  if (themeBtn) {
    themeBtn.addEventListener('click', () => {
      const next = root.dataset.theme === 'light' ? 'dark' : 'light';
      root.dataset.theme = next;
      localStorage.setItem('arnsos-docs-theme', next);
      syncThemeBtn();
    });
  }

  // 2. Auto-generate Right "On This Page" Table of Contents
  const tocList = document.getElementById('toc-list');
  const headings = Array.from(document.querySelectorAll('.article h2, .article h3'));
  const tocLinks = [];
  if (tocList) {
    headings.forEach((h) => {
      if (!h.id) {
        h.id = h.textContent
          .toLowerCase()
          .replace(/[^a-z0-9]+/g, '-')
          .replace(/^-|-$/g, '');
      }
      const li = document.createElement('li');
      const a = document.createElement('a');
      a.href = '#' + h.id;
      a.textContent = h.textContent.trim();
      if (h.tagName === 'H3') a.className = 'toc-h3';
      li.appendChild(a);
      tocList.appendChild(li);
      tocLinks.push({ id: h.id, el: a, target: h });
    });
  }

  // 3. Scroll-Spy for Left Sidebar & Right TOC
  const navItems = Array.from(document.querySelectorAll('.sidebar .nav-item[href^="#"]'));
  const navSections = navItems
    .map((a) => ({ a, sec: document.querySelector(a.getAttribute('href')) }))
    .filter((x) => x.sec);

  function updateScrollSpy() {
    let activeSec = navSections[0]?.sec;
    for (const item of navSections) {
      if (item.sec.getBoundingClientRect().top <= 110) activeSec = item.sec;
    }
    if (activeSec) {
      navItems.forEach((a) => a.classList.toggle('active', a.getAttribute('href') === '#' + activeSec.id));
    }

    let activeToc = tocLinks[0];
    for (const t of tocLinks) {
      if (t.target.getBoundingClientRect().top <= 110) activeToc = t;
    }
    if (activeToc) {
      tocLinks.forEach((t) => t.el.classList.toggle('active', t === activeToc));
    }
  }
  window.addEventListener('scroll', () => requestAnimationFrame(updateScrollSpy), { passive: true });
  updateScrollSpy();

  // 4. Mobile Sidebar Drawer
  const sidebar = document.querySelector('.sidebar');
  const menuBtn = document.getElementById('menu-btn');
  if (menuBtn && sidebar) {
    menuBtn.addEventListener('click', () => sidebar.classList.toggle('open'));
    sidebar.querySelectorAll('a').forEach((a) => {
      a.addEventListener('click', () => sidebar.classList.remove('open'));
    });
  }

  // 5. Command Reference Filter + Category Chips + Live Count
  const cmdInput = document.getElementById('cmd-filter');
  const chips = Array.from(document.querySelectorAll('.chip'));
  const tbody = document.querySelector('#cmd-table tbody');
  const cmdRows = tbody ? Array.from(tbody.querySelectorAll('tr')) : [];
  const countEl = document.getElementById('cmd-count');
  let activeCat = 'all';

  let emptyRow = null;
  if (tbody) {
    emptyRow = document.createElement('tr');
    emptyRow.className = 'hidden';
    emptyRow.innerHTML = '<td colspan="4" style="text-align:center;color:var(--text-muted);padding:18px;">No matching commands found.</td>';
    tbody.appendChild(emptyRow);
  }

  function filterCmds() {
    const q = (cmdInput ? cmdInput.value : '').trim().toLowerCase();
    let shown = 0;
    for (const row of cmdRows) {
      const cat = row.dataset.cat || '';
      const txt = row.textContent.toLowerCase();
      const vis = (activeCat === 'all' || cat === activeCat) && (!q || txt.includes(q));
      row.classList.toggle('hidden', !vis);
      if (vis) shown++;
    }
    if (emptyRow) emptyRow.classList.toggle('hidden', shown > 0);
    if (countEl) countEl.textContent = `Showing ${shown} of ${cmdRows.length} commands`;
  }

  if (cmdInput) cmdInput.addEventListener('input', filterCmds);
  chips.forEach((chip) => {
    chip.addEventListener('click', () => {
      activeCat = chip.dataset.cat || 'all';
      chips.forEach((c) => c.classList.toggle('active', c === chip));
      filterCmds();
    });
  });
  filterCmds();

  // 6. Global Ctrl+K Search Modal (searches ALL headings + ALL commands!)
  const modalBg = document.getElementById('search-modal-bg');
  const modalInput = document.getElementById('search-modal-input');
  const modalResults = document.getElementById('search-results');
  const searchTrigger = document.getElementById('search-trigger');

  const searchIndex = [];
  headings.forEach((h) => {
    searchIndex.push({
      type: 'Section',
      title: h.textContent.trim(),
      sub: '#' + h.id,
      action: () => {
        closeModal();
        h.scrollIntoView({ behavior: 'smooth', block: 'start' });
      },
    });
  });
  cmdRows.forEach((row) => {
    const cmd = row.children[0]?.textContent.trim() || '';
    const desc = row.children[3]?.textContent.trim() || '';
    const cat = row.children[1]?.textContent.trim() || 'Command';
    searchIndex.push({
      type: cat,
      title: cmd,
      sub: desc,
      action: () => {
        closeModal();
        if (cmdInput) {
          activeCat = 'all';
          chips.forEach((c) => c.classList.toggle('active', c.dataset.cat === 'all'));
          cmdInput.value = cmd.split(/[\s,/]/)[0];
          filterCmds();
        }
        document.getElementById('commands')?.scrollIntoView({ behavior: 'smooth', block: 'start' });
      },
    });
  });

  function renderModalResults(query) {
    if (!modalResults) return;
    const q = query.trim().toLowerCase();
    const matches = q
      ? searchIndex.filter((it) => it.title.toLowerCase().includes(q) || it.sub.toLowerCase().includes(q)).slice(0, 16)
      : searchIndex.slice(0, 10);
    modalResults.innerHTML = '';
    if (matches.length === 0) {
      modalResults.innerHTML = '<div style="padding:18px;text-align:center;color:var(--text-muted);font-size:0.86rem;">No results found.</div>';
      return;
    }
    matches.forEach((it, idx) => {
      const div = document.createElement('div');
      div.className = 'search-result-item' + (idx === 0 ? ' selected' : '');
      div.innerHTML = `<span><strong>${it.title}</strong> <span class="cat-badge" style="margin-left:6px;">${it.type}</span></span><span class="search-result-sub">${it.sub}</span>`;
      div.addEventListener('click', it.action);
      modalResults.appendChild(div);
    });
  }

  function openModal() {
    if (!modalBg || !modalInput) return;
    modalBg.classList.add('open');
    modalInput.value = '';
    renderModalResults('');
    setTimeout(() => modalInput.focus(), 20);
  }
  function closeModal() {
    if (modalBg) modalBg.classList.remove('open');
  }

  if (searchTrigger) searchTrigger.addEventListener('click', openModal);
  if (modalBg) modalBg.addEventListener('click', (e) => { if (e.target === modalBg) closeModal(); });
  if (modalInput) {
    modalInput.addEventListener('input', () => renderModalResults(modalInput.value));
    modalInput.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') {
        const first = modalResults?.querySelector('.search-result-item');
        if (first) first.click();
      }
    });
  }

  document.addEventListener('keydown', (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
      e.preventDefault();
      openModal();
    } else if (e.key === 'Escape') {
      closeModal();
      closeLb();
    }
  });

  // 7. Code Block Copy Buttons
  document.querySelectorAll('.code-block').forEach((blk) => {
    const btn = blk.querySelector('.copy-btn');
    const code = blk.querySelector('code');
    if (!btn || !code) return;
    btn.addEventListener('click', async () => {
      try {
        await navigator.clipboard.writeText(code.textContent);
        btn.textContent = 'Copied';
        btn.classList.add('copied');
        setTimeout(() => {
          btn.textContent = 'Copy';
          btn.classList.remove('copied');
        }, 1400);
      } catch {
        btn.textContent = 'Error';
      }
    });
  });

  // 8. Screenshot Lightbox
  const shots = Array.from(document.querySelectorAll('.shot'));
  const lb = document.getElementById('lightbox');
  const lbImg = document.getElementById('lightbox-img');
  const lbCap = document.getElementById('lightbox-cap');
  const lbPrev = document.getElementById('lb-prev');
  const lbNext = document.getElementById('lb-next');
  const lbClose = document.getElementById('lb-close');
  let lbIdx = 0;

  function renderLb() {
    const card = shots[lbIdx];
    if (!card || !lbImg || !lbCap) return;
    lbImg.src = card.querySelector('img')?.src || '';
    const cap = card.querySelector('figcaption')?.textContent || '';
    lbCap.textContent = `${cap} (${lbIdx + 1} / ${shots.length})`;
  }
  function openLb(i) {
    if (!lb || !shots.length) return;
    lbIdx = (i + shots.length) % shots.length;
    renderLb();
    lb.classList.add('open');
  }
  function closeLb() {
    if (lb) lb.classList.remove('open');
  }
  shots.forEach((s, i) => s.addEventListener('click', () => openLb(i)));
  if (lbPrev) lbPrev.addEventListener('click', (e) => { e.stopPropagation(); openLb(lbIdx - 1); });
  if (lbNext) lbNext.addEventListener('click', (e) => { e.stopPropagation(); openLb(lbIdx + 1); });
  if (lbClose) lbClose.addEventListener('click', closeLb);
  if (lb) lb.addEventListener('click', (e) => { if (e.target === lb) closeLb(); });
  document.addEventListener('keydown', (e) => {
    if (!lb || !lb.classList.contains('open')) return;
    if (e.key === 'ArrowLeft') openLb(lbIdx - 1);
    else if (e.key === 'ArrowRight') openLb(lbIdx + 1);
  });
})();
