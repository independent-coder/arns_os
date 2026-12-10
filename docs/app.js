(() => {
  // 1. Live Command Reference Search + Category Filter
  const searchInput = document.getElementById('cmd-search');
  const chips = Array.from(document.querySelectorAll('.chip'));
  const rows = Array.from(document.querySelectorAll('#cmd-table tbody tr'));
  let activeCat = 'all';

  function filterCommands() {
    const q = (searchInput ? searchInput.value : '').trim().toLowerCase();
    for (const row of rows) {
      const cat = row.dataset.cat || '';
      const text = row.textContent.toLowerCase();
      const matchCat = activeCat === 'all' || cat === activeCat;
      const matchQ = !q || text.includes(q);
      row.classList.toggle('hidden', !(matchCat && matchQ));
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

  // 2. Screenshot Lightbox
  const lb = document.getElementById('lightbox');
  const lbImg = document.getElementById('lightbox-img');
  const lbCap = document.getElementById('lightbox-cap');
  const lbClose = document.getElementById('lightbox-close');

  document.querySelectorAll('.shot').forEach((card) => {
    card.addEventListener('click', () => {
      const img = card.querySelector('img');
      const cap = card.querySelector('figcaption');
      if (!img || !lb || !lbImg || !lbCap) return;
      lbImg.src = img.src;
      lbCap.textContent = cap ? cap.textContent : '';
      lb.classList.add('open');
    });
  });

  function closeLb() {
    if (lb) lb.classList.remove('open');
  }
  if (lbClose) lbClose.addEventListener('click', closeLb);
  if (lb) lb.addEventListener('click', (e) => { if (e.target === lb) closeLb(); });
  document.addEventListener('keydown', (e) => { if (e.key === 'Escape') closeLb(); });

  // 3. One-click Copy Buttons on Code Blocks
  document.querySelectorAll('pre').forEach((pre) => {
    const btn = document.createElement('button');
    btn.className = 'copy-btn';
    btn.textContent = 'Copy';
    btn.addEventListener('click', async () => {
      const code = pre.querySelector('code');
      if (!code) return;
      try {
        await navigator.clipboard.writeText(code.textContent);
        btn.textContent = 'Copied!';
        setTimeout(() => { btn.textContent = 'Copy'; }, 1400);
      } catch {
        btn.textContent = 'Error';
      }
    });
    pre.appendChild(btn);
  });

  // 4. Mobile Sidebar Toggle + Active Section Highlight
  const sidebar = document.querySelector('.sidebar');
  const mobBtn = document.getElementById('mobile-toggle');
  if (mobBtn && sidebar) {
    mobBtn.addEventListener('click', () => sidebar.classList.toggle('open'));
    sidebar.querySelectorAll('a').forEach((a) => {
      a.addEventListener('click', () => sidebar.classList.remove('open'));
    });
  }

  const navLinks = Array.from(document.querySelectorAll('.nav-link'));
  const sections = navLinks
    .map((l) => document.querySelector(l.getAttribute('href')))
    .filter(Boolean);

  window.addEventListener('scroll', () => {
    let cur = sections[0];
    for (const s of sections) {
      if (s.getBoundingClientRect().top <= 120) cur = s;
    }
    if (cur) {
      navLinks.forEach((l) => {
        l.classList.toggle('active', l.getAttribute('href') === '#' + cur.id);
      });
    }
  }, { passive: true });
})();
