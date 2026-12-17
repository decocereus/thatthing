(function () {
  // The chosen website direction ("Guides"): centred, two guide lines, statements with inline chips, no cards.
  // __IDX__: 0 = the full responsive page, 1 to 3 = thirds of it as fixed 1280px thumbnails, +10 = light. Hash: #light, #still (no motion).
  var IDX = __IDX__, part = IDX % 10, th = IDX > 9 || /light/.test(location.hash) ? 1 : 0, full = part === 0, mark = KIT.mark, I = KIT.icon;
  var RM = (window.matchMedia && matchMedia('(prefers-reduced-motion: reduce)').matches) || /still/.test(location.hash), timers = [], io = null;
  var AG = ['Claude Code', 'Codex', 'Cursor', 'T3 Code', 'Windsurf', 'OpenCode'];
  var STEPS = [['Capture', 'Press ⌥ Space anywhere and type. One line is enough.', '1:04 am'], ['It files itself', 'That Thing works out where it belongs and what it connects to. You never sort anything.', '1:04 am'], ['Pick it up', 'Open any agent the next day and mention it. Your saves are already there.', '9:14 am']];
  var PRIV = [['Plain Markdown', 'Every save is a file in a folder you choose. Open it, move it, back it up.'], ['Encrypted sync', 'Pair a phone or a second Mac. Everything is encrypted before it leaves a device.'], ['Search stays local', 'Your saves are indexed on your Mac, so finding things works offline.']];
  var GROW = [[40, 'Week one', '40 saves'], [300, 'Month two', '300 saves'], [0, 'A year in', '1,284 saves']];
  var SAVE = [['Why you saved it', 'For the Instagram series. You wanted a tighter way to open each reel.', 'Written for you when you save. Edit it any time.'], ['Connected to', 'Reel 04 script draft<br>Hooks that worked in March', 'The drafts, notes and projects it belongs with.'], ['Agent activity', '<span class="acc"><i></i>Claude Code read this, today 9:14</span>', 'Which agent used it, and when.']];
  function dot(i) { var s = (7 + i * 2.2).toFixed(0); return '<i style="width:' + s + 'px;height:' + s + 'px"></i>'; }
  function cta(pri, sec) { return '<div class="x-cta"><span class="btn pri">' + pri + '</span>' + (sec ? '<span class="ln">' + sec + ' ' + I('right') + '</span>' : '') + '</div>'; }
  function capp(text, foot, wide) { return '<div class="capp"><div class="t">' + mark(wide ? 30 : 22) + '<span>' + text + '<span class="caret"></span></span></div><div class="f"><span><kbd>↵</kbd>&nbsp; Save</span>' + (wide ? '<span><kbd>⌘ ↵</kbd>&nbsp; Save and ask</span>' : '') + '<span class="sp"></span><span class="row" style="gap:6px"><i class="dot a0"></i>' + foot + '</span></div></div>'; }
  function chip(t, i, after) { var c = '<span class="b-chip">' + (i == null ? '' : dot(i)) + t + '</span>'; return after ? '<span class="nw">' + c + after + '</span>' : c; }
  function vis(i) {
    if (i === 0) return '<div class="v-capp">' + capp('credits run backwards', 'Spring Film') + '</div>';
    if (i === 1) return '<div class="v-item"><div class="lbl row" style="gap:6px">' + I('note') + 'Note · 1:04 am</div><div class="ti">what if the credits run backwards</div><div class="ln"><i class="dot a0"></i>Filed under Spring Film</div><div class="ln">' + I('link', 'mu3') + 'Connected to “the sound of the room”</div></div>';
    return '<div class="v-mono"><b>&gt; pick up last night’s film ideas</b><br><span class="a">● thatthing</span> brain_search “film”<br>&nbsp;1 &nbsp;<b>the sound of the room</b><br>&nbsp;2 &nbsp;<b>credits run backwards</b></div>';
  }
  var RULE = '<div class="b-rule"></div>', CUT = '<!--cut-->';

  function build(d) {
    var theme = d.th === 'light' ? 'light' : 'dark';
    return '<div class="x-nav"><span class="bn">' + mark(26) + 'That Thing</span><span class="h">Product</span><span class="h">How it works</span><span class="h">Privacy</span><span class="h">Changelog</span><span class="sp"></span><span class="h">Docs</span><span class="btn s pri">Download</span></div>' +
      '<div class="b-hero"><h1 class="b-h1 rv">Everything you saved,<br><em>ready when your agent is.</em></h1><p class="b-sub rv" style="--dl:.08s">That Thing catches thoughts, links and screenshots the second you have them, then hands them to whichever agent you open next.</p><div class="rv" style="--dl:.16s">' + cta('Download for Mac', 'See how it works') + '<div class="x-fine">Local-first. Your saves stay plain Markdown on your Mac.</div></div>' +
      '<div class="rv" style="--dl:.24s"><span class="b-tabs"><span class="on">Ask your saves</span><span>See the brain</span><span>Browse the library</span></span><div class="b-shot">' + ['ask', 'brain', 'lib'].map(function (k, i) { return '<div class="scr' + (i ? '' : ' on') + '">' + KIT.render(d, k) + '</div>'; }).join('') + '</div></div></div>' + RULE +
      '<div class="b-say"><p class="rv">Save a thought ' + chip(mark(30) + 'once', null, '.') + '</p><p class="rv" style="--dl:.1s">It’s already in ' + chip('Claude Code', 0, ',') + ' ' + chip('Codex', 1) + ' and ' + chip('Cursor', 2) + '</p><p class="dim rv" style="--dl:.2s">and anything else that speaks ' + chip('MCP', null, '.') + '</p></div>' +
      '<div class="b-names rv">' + AG.map(function (a, i) { return '<span>' + dot(i) + a + '</span>'; }).join('') + '</div>' + RULE +
      '<div class="b-sec"><h2 class="b-h2 rv">Tonight’s thought.<br><em>Tomorrow’s thread.</em></h2><div class="b-time">' + STEPS.map(function (s, i) { return '<div class="rv" style="--dl:' + (i * .12) + 's"><div class="vis">' + vis(i) + '</div><div class="tk"><small>' + s[2] + '</small><h3>' + s[0] + '</h3><p>' + s[1] + '</p></div></div>'; }).join('') + '</div></div>' + RULE + CUT +
      '<div class="b-sec"><h2 class="b-h2 rv">Two seconds,<br><em>then back to what you were doing.</em></h2><p class="b-lead rv">Press <kbd>⌥ Space</kbd> from anywhere. That Thing guesses where the thought goes while you type, saves it and gets out of the way.</p>' +
      '<div class="b-live rv">' + (full ? '<iframe title="Capture demo" loading="lazy" allowtransparency="true" src="thatthing-capture.html#bare,plain,loop,theme=' + theme + '"></iframe>' : capp('what if the credits run backwards', 'Filing under Spring Film', 1)) + '</div>' +
      '<div class="b-say"><p class="rv">Type a ' + chip(I('note') + 'thought', null, ',') + ' paste a ' + chip(I('link') + 'link', null, ',') + '</p><p class="rv" style="--dl:.1s">drop a ' + chip(I('image') + 'screenshot') + ' <span class="dim">or just ' + chip(I('voice') + 'say it', null, '.') + '</span></p></div></div>' + RULE +
      '<div class="b-sec" style="padding-bottom:84px"><h2 class="b-h2 rv">A brain that fills in<br><em>as you go.</em></h2><p class="b-lead rv">Every save is a dot. Related saves gather into areas, and the links between them show up on their own.</p><div class="b-cloud rv">' + GROW.map(function (g, i) { return '<div class="cl' + (g[0] ? ' few' : '') + (i === 2 ? ' on' : '') + '">' + KIT.brain('cloud', g[0]) + '</div>'; }).join('') + '</div><div class="b-caps">' + GROW.map(function (g, i) { return '<span' + (i === 2 ? ' class="on"' : '') + '><b>' + g[1] + '</b>' + g[2] + '</span>'; }).join('') + '</div></div>' + RULE +
      '<div class="b-sec"><h2 class="b-h2 rv">It remembers<br><em>why you saved it.</em></h2><p class="b-lead rv">That Thing fills in the context for every save. Here is one.</p><div class="b-save rv"><div class="hd"><span class="lbl">Article · 8 min read · saved yesterday</span><h3>Storytelling in thirty seconds</h3></div>' + SAVE.map(function (r) { return '<div class="rw"><b>' + r[0] + '</b><span>' + r[1] + '</span><small>' + r[2] + '</small></div>'; }).join('') + '</div></div>' + RULE + CUT +
      '<div class="b-sec"><h2 class="b-h2 rv">Your files.<br><em>Your Mac.</em></h2><div class="b-list rv">' + PRIV.map(function (p) { return '<div><b>' + p[0] + '</b><span>' + p[1] + '</span></div>'; }).join('') + '</div></div>' + RULE +
      '<div class="b-end"><h2 class="b-h1 rv">Have the thought now.<br><em>Deal with it tomorrow.</em></h2>' + cta('Download for Mac', 'Read the docs') + '<div class="x-fine">Stable and nightly builds.</div><div class="b-links"><span>Docs</span><span>Changelog</span><span>MCP setup</span><span>Privacy</span><span>Contact</span><span>© 2026 That Thing</span></div><div class="b-word">That Thing</div></div>';
  }

  function ws() { return document.querySelector('.ws'); }
  function fit() {
    var el = ws(); if (!el || !full) return; var W = el.clientWidth, sm = W < 700, md = !sm && W < 1100, gx = sm ? 16 : md ? 40 : 140;
    el.classList.toggle('sm', sm); el.classList.toggle('md', md); el.style.setProperty('--z', Math.max(.74, (W - 2 * gx - 2 * (sm ? 8 : 17) - 2) / 690).toFixed(4));
  }
  function each(sel, f) { [].forEach.call(document.querySelectorAll(sel), f); }
  function wire() {
    timers.forEach(clearInterval); timers = []; if (io) io.disconnect();
    var tabs = [].slice.call(document.querySelectorAll('.b-tabs span')), scr = [].slice.call(document.querySelectorAll('.b-shot .scr')), cur = 0;
    function tab(i) { cur = i; tabs.forEach(function (t, k) { t.classList.toggle('on', k === i); }); scr.forEach(function (s, k) { s.classList.toggle('on', k === i); }); }
    var auto = RM ? 0 : setInterval(function () { tab((cur + 1) % 3); }, 5000); timers.push(auto);
    tabs.forEach(function (t, i) { t.addEventListener('click', function () { clearInterval(auto); tab(i); }); });
    var caps = [].slice.call(document.querySelectorAll('.b-caps span')), cls = [].slice.call(document.querySelectorAll('.b-cloud .cl')), grown = false;
    function stage(i) { caps.forEach(function (c, k) { c.classList.toggle('on', k === i); }); cls.forEach(function (c, k) { c.classList.toggle('on', k === i); }); }
    caps.forEach(function (c, i) { c.addEventListener('click', function () { grown = true; timers.forEach(clearTimeout); stage(i); }); });
    function grow() { if (grown) return; grown = true; stage(0); timers.push(setTimeout(function () { stage(1); }, 1500), setTimeout(function () { stage(2); }, 3000)); }
    if (RM || !('IntersectionObserver' in window)) return;
    ws().classList.add('anim');
    io = new IntersectionObserver(function (es) { es.forEach(function (e) { if (!e.isIntersecting) return; e.target.classList.add('in'); io.unobserve(e.target); if (e.target.classList.contains('b-cloud')) grow(); }); }, { threshold: .15 });
    each('.rv', function (e) { io.observe(e); });
  }
  function paint() {
    var d = KIT.PICKS[th], all = build(d), html = '<div class="d ' + d.cls + ' ws' + (th ? ' lt' : '') + '" style="' + KIT.tok(d) + '">' + (full ? all : all.split(CUT)[part - 1]) + '</div>';
    document.getElementById('g').innerHTML = full ? html : '<div class="th">' + html + '</div>';
    if (full) { document.body.style.background = d.v.bg; fit(); wire(); }
  }
  if (full) {
    var c = document.createElement('div'); c.className = 'p-ctl'; c.innerHTML = '<button data-t="0">Dark</button><button data-t="1">Light</button>'; document.body.appendChild(c);
    var sync = function () { [].forEach.call(c.children, function (b) { b.classList.toggle('on', +b.getAttribute('data-t') === th); }); };
    c.addEventListener('click', function (e) { var b = e.target.closest('button'); if (!b) return; th = +b.getAttribute('data-t'); sync(); var y = window.scrollY; paint(); window.scrollTo(0, y); }); sync();
    window.addEventListener('resize', fit);
  }
  paint();
})();
