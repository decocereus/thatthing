var KIT = (function () {
  var INTER = "'Inter', system-ui, sans-serif";
  var DARK = { bg: '#0f0f0e', panel: '#191918', raise: '#272726', line: 'rgba(255,255,255,.1)', line2: 'rgba(255,255,255,.15)', tx: '#f1f0ec', tx2: '#a3a29b', tx3: '#6e6d67', btn: '#f1f0ec', btntx: '#141414', acc: '#9d95ff', ok: '#4FB477',
    a0: '#D9A05B', a1: '#B592E8', a2: '#5FB98A', a3: '#58B5C4', a4: '#D98A8A', segbg: '#1a1a19', segon: '#0f0f0e', sbbg: '#141413', detbg: '#151514', hover: 'rgba(255,255,255,.05)',
    shadow: '0 1px 2px rgba(0,0,0,.4), 0 16px 32px -16px rgba(0,0,0,.7)', stage: 'linear-gradient(160deg,#2c2c2a,#191918)' };
  var LIGHT = { bg: '#f5f4f1', panel: '#ffffff', raise: '#ecebe7', line: 'rgba(27,27,25,.1)', line2: 'rgba(27,27,25,.18)', tx: '#1b1b19', tx2: '#6d6c67', tx3: '#a09f99', btn: '#1b1b19', btntx: '#ffffff', acc: '#2f78f0', ok: '#3a9a4a',
    a0: '#e8861c', a1: '#5a4fd0', a2: '#3a9a4a', a3: '#2f78f0', a4: '#dc4a41', segbg: '#ecebe7', segon: '#ffffff', sbbg: '#efeeea', detbg: '#faf9f7', hover: 'rgba(27,27,25,.045)',
    shadow: '0 1px 2px rgba(27,27,25,.05), 0 16px 32px -16px rgba(27,27,25,.22)', stage: 'linear-gradient(160deg,#dedcd5,#c8c6be)' };
  var BASE = { rc: '10px', rk: '12px', rw: '12px', rp: '999px', rch: '6px', rbx: '12px', rb: '16px', font: INTER, hfont: INTER, hw: 600, ht: '-.025em', h1: '22px', lfont: INTER, ls: '11.5px', lt: 'none', lk: '0', pad: '8px', dw: '280px' };

  function D(n, g, th, nav, ask, rows, brain, lib, note, v, cls) { return { n: n, g: g, th: th, nav: nav, ask: ask, rows: rows, brain: brain, lib: lib, note: note, v: v || {}, cls: cls || '' }; }
  var DESIGNS = [
    D('Studio', 'Dark', 'dark', 'top', 'hero', 'table', 'cloud', 'split', 'Pill tabs on top, one centred box, hairline rows. The baseline.'),
    D('Sidebar', 'Dark', 'dark', 'side', 'left', 'cards', 'areas', 'split', 'Areas live in a left sidebar and keep their colours in the brain. Rows become cards.', { dw: '250px' }),
    D('Rail', 'Dark', 'dark', 'rail', 'chat', 'compact', 'cloud', 'grid', 'A slim icon rail. Ask is a feed with the box pinned to the bottom.', { pad: '6px' }),
    D('Dock', 'Dark', 'dark', 'dock', 'digest', 'cards', 'areas', 'grid', 'No chrome on top. A floating dock switches tabs, and Ask opens on a morning digest.', { rk: '16px', rch: '999px', rbx: '16px' }),
    D('Command', 'Dark', 'dark', 'cmd', 'left', 'table', 'halftone', 'table', 'The search field sits in the title bar. The brain is drawn as a halftone plate.', { acc: '#ff7d74' }, 'mono-areas'),
    D('Ledger', 'Dark', 'dark', 'under', 'hero', 'compact', 'panel', 'table', 'The densest one. Underlined tabs, tight rows, small corners, capital labels.', { rc: '6px', rk: '8px', rw: '10px', rp: '6px', rbx: '8px', rb: '8px', rch: '4px', pad: '5px', lt: 'uppercase', lk: '.05em', ls: '10px', h1: '19px' }, 'mono-areas'),
    D('Quiet', 'Dark', 'dark', 'top', 'hero', 'table', 'cloud', 'split', 'The calmest one. Bigger headline, more air, only three recent saves.', { h1: '28px', pad: '11px', rk: '16px', rbx: '16px' }, 'mono-areas few'),
    D('Edge', 'Dark', 'dark', 'rail', 'digest', 'cards', 'areas', 'split', 'One white button with a rainbow edge per screen, taken straight from the reference site.', { acc: '#ff7d74' }, 'edge'),
    D('Paper', 'Light', 'light', 'top', 'hero', 'table', 'cloud', 'split', 'The baseline in the reference site’s own light values.'),
    D('Sheet', 'Light', 'light', 'side', 'left', 'cards', 'cloud', 'split', 'White sheet on a sunk sidebar. Green is the only colour.', { bg: '#ffffff', panel: '#f5f4f1', segon: '#ffffff', detbg: '#faf9f7', acc: '#009a42', dw: '250px' }),
    D('Index', 'Light', 'light', 'under', 'hero', 'compact', 'halftone', 'table', 'Dense and ruled like a filing index. Capital labels, small corners.', { rc: '6px', rk: '8px', rw: '10px', rp: '6px', rbx: '8px', rb: '8px', rch: '4px', pad: '5px', lt: 'uppercase', lk: '.05em', ls: '10px', h1: '19px', acc: '#e8861c' }, 'mono-areas'),
    D('Tray', 'Light', 'light', 'dock', 'digest', 'cards', 'areas', 'grid', 'Soft and rounded. Floating dock, digest cards, coloured areas.', { rk: '16px', rch: '999px', rbx: '16px', acc: '#5a4fd0' }),
    D('Margin', 'Light', 'light', 'rail', 'chat', 'table', 'panel', 'split', 'Icon rail and a feed. Reads like a well-kept inbox, and the brain gets a list beside it.', { acc: '#009a42' }, 'mono-areas'),
    D('Graphite', 'Stretch', 'dark', 'side', 'left', 'table', 'halftone', 'split', 'Departs from the reference: system font, system greys and system blue, like a stock Mac app.', { bg: '#1e1e1e', panel: '#2a2a2c', raise: '#3a3a3c', tx: '#e8e8e8', tx2: '#98989d', tx3: '#6c6c70', btn: '#0a84ff', btntx: '#ffffff', acc: '#0a84ff', sbbg: '#262628', detbg: '#232325', segbg: '#2a2a2c', segon: '#48484a', font: '-apple-system, system-ui, sans-serif', hfont: '-apple-system, system-ui, sans-serif', lfont: '-apple-system, system-ui, sans-serif', rc: '6px', rk: '10px', rbx: '10px', dw: '250px', stage: 'linear-gradient(160deg,#4a4a4e,#2a2a2c)' }),
    D('Glass', 'Stretch', 'dark', 'side', 'hero', 'cards', 'areas', 'split', 'Departs from the reference: a see-through sidebar with colour behind it, the Liquid Glass hint from your first brief.', { winbg: 'radial-gradient(70% 90% at 0% 0%, #3d2f66 0%, transparent 62%), radial-gradient(60% 80% at 0% 100%, #1d4d50 0%, transparent 62%), #0f0f0e', sbbg: 'rgba(255,255,255,.055)', mainbg: 'rgba(15,15,14,.86)', rk: '14px', rbx: '14px', dw: '250px' }),
    D('Editorial', 'Stretch', 'light', 'top', 'digest', 'table', 'cloud', 'split', 'Departs from the reference: headlines in a serif, everything else unchanged.', { hfont: "'Newsreader', Georgia, serif", hw: 500, ht: '-.015em', h1: '27px', acc: '#dc4a41' }, 'mono-areas'),
    D('Spec', 'Stretch', 'dark', 'under', 'chat', 'compact', 'halftone', 'table', 'Departs from the reference: labels in a mono face and square corners, closer to a developer tool.', { lfont: "'JetBrains Mono', ui-monospace, monospace", lt: 'uppercase', lk: '.02em', ls: '10px', rc: '3px', rk: '4px', rw: '8px', rp: '3px', rbx: '4px', rb: '4px', rch: '2px', pad: '6px', acc: '#7fd18b' }, 'mono-areas'),
    D('Noir', 'Stretch', 'dark', 'dock', 'hero', 'table', 'cloud', 'split', 'Departs from the reference: pure black and pure white, stronger lines, coral for agents.', { bg: '#000000', panel: '#0e0e0e', raise: '#1e1e1e', tx: '#ffffff', tx2: '#b4b4b4', tx3: '#737373', btn: '#ffffff', btntx: '#000000', line: 'rgba(255,255,255,.16)', line2: 'rgba(255,255,255,.24)', segbg: '#0e0e0e', segon: '#000000', sbbg: '#070707', detbg: '#070707', acc: '#ff7d74', rw: '14px' }, 'mono-areas')
  ];
  var SCREENS = [['cap', 'Capture'], ['ask', 'Ask'], ['ans', 'Answer'], ['brain', 'Brain'], ['area', 'Inside an area'], ['lib', 'Library'], ['ob', 'Onboarding'], ['set', 'Settings']];

  var P = { note: 'M3.5 2.5h9v11h-9z M6 6h4 M6 8.5h4 M6 11h2', article: 'M8 2a6 6 0 1 0 0 12a6 6 0 0 0 0-12 M2 8h12 M8 2c2.2 2 2.2 10 0 12 M8 2c-2.2 2-2.2 10 0 12', video: 'M2.5 3.5h11v9h-11z M6.8 6l3 2-3 2z', image: 'M2.5 3.5h11v9h-11z M2.5 10.5l3-3 3 3 2-2 3 3', voice: 'M4 6.5v3 M6.5 4v8 M9 5.5v5 M11.5 3.5v9',
    up: 'M8 12.5v-9 M4.5 7l3.5-3.5 3.5 3.5', link: 'M6.5 9.5l3-3 M7 4.5l1-1a2.5 2.5 0 0 1 3.5 3.5l-1 1 M9 11.5l-1 1a2.5 2.5 0 0 1-3.5-3.5l1-1', edit: 'M3 13l.5-2.5 7-7 2 2-7 7z', chev: 'M4.5 6.5l3.5 3.5 3.5-3.5', plus: 'M8 3.5v9 M3.5 8h9',
    set: 'M3 5h6 M12 5h1 M3 11h1 M7 11h6 M10.5 3.5v3 M5.5 9.5v3', search: 'M7 2.5a4.5 4.5 0 1 0 0 9a4.5 4.5 0 0 0 0-9 M10.5 10.5l3 3', lib: 'M3 3.5h4v4h-4z M9 3.5h4v4h-4z M3 9.5h4v3h-4z M9 9.5h4v3h-4z', grip: 'M6 4v.01 M10 4v.01 M6 8v.01 M10 8v.01 M6 12v.01 M10 12v.01', right: 'M6.5 4.5l3.5 3.5-3.5 3.5' };
  function I(n, c) {
    if (n === 'brain') return '<svg class="ic ' + (c || '') + '" viewBox="0 0 16 16"><g fill="currentColor" stroke="none"><circle cx="8" cy="8" r="2"/><circle cx="8" cy="2.8" r=".9"/><circle cx="12.5" cy="5.4" r="1.05"/><circle cx="12.5" cy="10.6" r="1.2"/><circle cx="8" cy="13.2" r="1.35"/><circle cx="3.5" cy="10.6" r="1.5"/><circle cx="3.5" cy="5.4" r="1.65"/></g></svg>';
    return '<svg class="ic ' + (c || '') + '" viewBox="0 0 16 16"><path d="' + P[n] + '"/></svg>';
  }
  function mark(px) { var o = ''; for (var i = 0; i < 6; i++) { var t = i / 6 * 6.2832 - 1.5708; o += '<circle cx="' + (50 + Math.cos(t) * 24).toFixed(1) + '" cy="' + (50 + Math.sin(t) * 24).toFixed(1) + '" r="' + (3.4 + i * .95).toFixed(1) + '" fill="currentColor"/>'; }
    return '<span class="mark" style="width:' + px + 'px;height:' + px + 'px"><svg viewBox="0 0 100 100">' + o + '<circle cx="50" cy="50" r="8.5" fill="var(--acc)"/></svg></span>'; }

  var AREAS = [['Spring Film', 142], ['Instagram', 318], ['Client work', 207], ['Reading', 421], ['Loose ideas', 196]];
  var ITEMS = [
    { k: 'note', t: 'what if the credits run backwards', a: 0, s: 'agent', st: 'Codex picked this up', tm: '1:04 am' },
    { k: 'voice', t: 'the intro could just be the sound of the room', a: 0, s: 'link', st: '2 connections', tm: '12:51 am' },
    { k: 'article', t: 'Storytelling in thirty seconds', a: 1, s: 'link', st: '3 connections', tm: 'Yesterday' },
    { k: 'video', t: 'How to frame a two-person conversation', a: 0, s: 'link', st: '1 connection', tm: 'Yesterday' },
    { k: 'image', t: 'Poster reference, red on cream', a: 2, s: 'none', st: 'Not used yet', tm: 'Mon' },
    { k: 'article', t: 'Pricing a small studio', a: 2, s: 'none', st: 'Not used yet', tm: 'Sun' }];
  var LIB = [['Storytelling in thirty seconds', 'Essay · 8 min read · Yesterday', 1, 3, 'Yesterday'], ['Writing captions people finish', 'Guide · 5 min read · Sunday', 1, 2, 'Sunday'], ['Notes on natural light interviews', 'Blog post · 11 min read · 2 Dec', 0, 4, '2 Dec'], ['A short history of title sequences', 'Essay · 14 min read · 29 Nov', 0, 1, '29 Nov'], ['Pricing a small studio', 'Blog post · 6 min read · 27 Nov', 2, 0, '27 Nov'], ['Why first lines matter', 'Essay · 4 min read · 21 Nov', 3, 2, '21 Nov'], ['The case for shorter edits', 'Newsletter · 7 min read · 18 Nov', 3, 1, '18 Nov'], ['Colour scripts for short films', 'Essay · 9 min read · 12 Nov', 0, 2, '12 Nov']];

  function ach(a) { return '<span class="chip"><i class="dot a' + a + '"></i>' + AREAS[a][0] + '</span>'; }
  function stt(it) { return it.s === 'agent' ? '<span class="stt acc"><i class="dot acc"></i>' + it.st + '</span>' : it.s === 'link' ? '<span class="stt">' + I('link', 'mu3') + it.st + '</span>' : '<span class="stt mu3">' + it.st + '</span>'; }
  function row(it) { return '<div class="it">' + I(it.k, 'mu') + '<span class="ti">' + it.t + '</span>' + ach(it.a) + stt(it) + '<span class="tm">' + it.tm + '</span></div>'; }
  function mini(it, n) { return '<div class="it mini">' + (n ? '<span class="lbl">' + n + '</span>' : I(it.k, 'mu')) + '<span class="ti">' + it.t + '</span><span class="tm">' + it.tm + '</span></div>'; }
  function box(ph, one) {
    var bf = '<div class="bf">' + (one ? '<span class="phs">' + ph + '</span>' : '<span class="chip">' + I('plus') + 'Attach</span>') + '<span class="sp"></span><span class="mu ho">Hand off to</span><span class="chip sel">Claude Code ' + I('chev', 'mu3') + '</span><span class="send">' + I('up') + '</span></div>';
    return '<div class="box' + (one ? ' one' : '') + '">' + (one ? '' : '<div class="ph">' + ph + '</div>') + bf + '</div>';
  }
  var PH = 'Search, ask a question, or save a thought';
  var LIGHTS = '<span class="lights"><i></i><i></i><i></i></span>', STATUS = '<span class="st"><i class="dot ok"></i>Synced</span>';
  var TABS = ['Ask', 'Brain', 'Library'], TI = { Ask: 'search', Brain: 'brain', Library: 'lib' };

  function shell(d, tab, body, h) {
    var open = '<div class="win" style="--h:' + h + 'px">', m;
    function each(f) { return TABS.map(f).join(''); }
    if (d.nav === 'top') m = '<div class="bar">' + LIGHTS + '<span class="seg mid">' + each(function (t) { return '<span' + (t === tab ? ' class="on"' : '') + '>' + t + '</span>'; }) + '</span><span class="sp"></span>' + STATUS + I('set', 'mu') + '</div>';
    else if (d.nav === 'under') m = '<div class="bar">' + LIGHTS + mark(18) + '<span class="ut">' + each(function (t) { return '<span' + (t === tab ? ' class="on"' : '') + '>' + t + '</span>'; }) + '</span><span class="sp"></span>' + STATUS + I('set', 'mu') + '</div>';
    else if (d.nav === 'cmd') m = '<div class="bar">' + LIGHTS + '<span class="ut">' + each(function (t) { return '<span' + (t === tab ? ' class="on"' : '') + '>' + t + '</span>'; }) + '</span><span class="cmd">' + I('search') + 'Search or ask<span class="sp"></span><kbd>⌘ K</kbd></span>' + STATUS + '</div>';
    else if (d.nav === 'dock') m = '<div class="bar">' + LIGHTS + '<span class="ttl">That Thing</span><span class="sp"></span>' + STATUS + I('set', 'mu') + '</div>';
    else m = '<div class="bar"><b style="font-weight:500">' + tab + '</b><span class="sp"></span>' + STATUS + '</div>';
    var side = '';
    if (d.nav === 'side') side = '<div class="sb">' + LIGHTS + '<div class="brand">' + mark(20) + 'That Thing</div>' + each(function (t) { return '<div class="ni' + (t === tab ? ' on' : '') + '">' + I(TI[t]) + t + '</div>'; }) + '<span class="lbl">Areas</span>' + AREAS.map(function (a, i) { return '<div class="ni sm"><i class="dot a' + i + '"></i>' + a[0] + '<em>' + a[1] + '</em></div>'; }).join('') + '<span class="sp"></span><div class="ni sm">' + I('set') + 'Settings</div></div>';
    if (d.nav === 'rail') side = '<div class="rl">' + LIGHTS + mark(24) + '<span style="height:8px"></span>' + each(function (t) { return '<span class="rb' + (t === tab ? ' on' : '') + '">' + I(TI[t]) + '</span>'; }) + '<span class="sp"></span><span class="rb">' + I('set') + '</span></div>';
    var dock = d.nav === 'dock' ? '<div class="dock">' + each(function (t) { return '<span' + (t === tab ? ' class="on"' : '') + '>' + I(TI[t]) + t + '</span>'; }) + '</div>' : '';
    return open + side + '<div class="main">' + m + '<div class="body">' + body + '</div>' + dock + '</div></div>';
  }

  function askBody(d) {
    var few = /few/.test(d.cls), dense = d.rows === 'compact';
    var sug = '<div class="sug"><span class="chip">Pick up last night’s saves</span><span class="chip">What did I save about storytelling?</span><span class="chip">Open Spring Film</span></div>';
    if (d.ask === 'hero') { var n = few ? 3 : d.nav === 'dock' ? (dense ? 5 : 4) : dense ? 6 : d.rows === 'cards' ? 4 : 5;
      return '<div class="ask"><div class="pad"><div class="col"><h1 class="h c">What do you need?</h1>' + box(PH) + sug + '</div></div><div class="sect"><span class="lbl">Recent</span><span class="lbl">' + n + ' of 1,284</span></div><div class="list">' + ITEMS.slice(0, n).map(row).join('') + '</div></div>'; }
    if (d.ask === 'left') return '<div class="ask"><div class="pad" style="padding-top:22px"><div class="colw"><span class="lbl top">Tuesday · 9:14 am</span><h1 class="h">Three saves from last night.</h1>' + box(PH) + '</div><div class="two"><div><span class="lbl">Picked up by agents</span>' + mini(ITEMS[0]) + mini(ITEMS[2]) + mini(ITEMS[5]) + '</div><div><span class="lbl">Recent</span>' + mini(ITEMS[1]) + mini(ITEMS[3]) + mini(ITEMS[4]) + '</div></div></div></div>';
    if (d.ask === 'chat') return '<div class="feed"><span class="lbl">Last night</span>' + ITEMS.slice(0, 2).map(row).join('') + '<span class="lbl">Yesterday</span>' + ITEMS.slice(2, 4).map(row).join('') + '<span class="lbl">Earlier this week</span>' + ITEMS.slice(4, 6).map(row).join('') + '</div><div class="composer">' + box(PH, true) + '</div>';
    return '<div class="ask"><div class="pad" style="padding-top:22px"><div class="colw"><span class="lbl top">Tuesday · 9:14 am</span><h1 class="h">Three things from last night</h1></div><div class="cards3">' + ITEMS.slice(0, 3).map(function (it) { return '<div class="cd"><span class="lbl row" style="gap:6px">' + I(it.k) + it.tm + '</span><b>' + it.t + '</b>' + ach(it.a) + stt(it) + '</div>'; }).join('') + '</div><div class="colw" style="margin-top:14px">' + box(PH, true) + '</div></div>' + (d.nav === 'dock' ? '' : '<div class="sect"><span class="lbl">Recent</span><span class="lbl">2 of 1,284</span></div><div class="list">' + ITEMS.slice(3, 5).map(row).join('') + '</div>') + '</div>';
  }
  function ansBody(d) {
    return '<div class="ans"><div class="colw"><div class="q">what did I save about the film’s opening?</div><div class="a">Three things. The strongest thread is sound first: <b>the intro could just be the sound of the room</b><sup>1</sup>, then the idea to <b>run the credits backwards</b><sup>2</sup>. The framing video<sup>3</sup> is connected to both.</div><div class="srcs">' + mini(ITEMS[1], '1') + mini(ITEMS[0], '2') + mini(ITEMS[3], '3') + '</div><div class="hand"><span class="sp"><b>Start a thread with this</b><small>Sends your question and the three saves</small></span><span class="btn s pri">Claude Code</span><span class="btn s o">Codex</span><span class="btn s o">T3 Code</span></div>' + (d.nav === 'dock' ? '<div class="sug" style="justify-content:flex-start"><span class="chip">' + I('plus') + 'Ask a follow-up</span><span class="chip">Show these in Brain</span></div>' : '') + '</div></div>' + (d.nav === 'dock' ? '' : '<div class="composer">' + box('Ask a follow-up', true) + '</div>');
  }

  function rng(seed) { var s = seed; return function () { s = (s * 16807) % 2147483647; return s / 2147483647; }; }
  var BA = [{ x: 440, y: 168, lx: 452, ly: 140 }, { x: 320, y: 104, lx: 320, ly: 94 }, { x: 336, y: 228, lx: 336, ly: 220 }, { x: 188, y: 160, lx: 188, ly: 152 }, { x: 182, y: 290, lx: 182, ly: 282 }];
  function inBrain(x, y) { var a = (x - 316) / 206, b = (y - 172) / 118, c = (x - 186) / 78, d = (y - 288) / 38; return (a * a + b * b < 1 && y < 264) || c * c + d * d < 1 || (Math.abs(x - 268 + (y - 288) * .12) < 12 && y > 282 && y < 356); }
  function near(x, y) { var b = 0, bd = 1e9; BA.forEach(function (q, i) { var dd = (q.x - x) * (q.x - x) + (q.y - y) * (q.y - y); if (dd < bd) { bd = dd; b = i; } }); return b; }
  var BRAIN_CACHE = {};
  function brainSVG(mode, N) {
    var ck = mode + (N || ''); if (BRAIN_CACHE[ck]) return BRAIN_CACHE[ck];
    var r = rng(9091), o = '', hov = 0, col = function (a) { return mode === 'areas' ? 'var(--a' + a + ')' : 'var(--tx)'; };
    if (!N) [[0, 1], [1, 3], [3, 4], [2, 3], [1, 2]].forEach(function (p) { var q = BA[p[0]], m = BA[p[1]]; o += '<path d="M' + q.x + ',' + q.y + ' Q' + ((q.x + m.x) / 2 + 14) + ',' + ((q.y + m.y) / 2 - 26) + ' ' + m.x + ',' + m.y + '" fill="none" stroke="var(--tx)" stroke-width=".8" opacity=".16"/>'; });
    function dot(x, y, rad, a) { var on = a === hov, lo = mode === 'areas' ? .42 : N ? .5 : .2; o += '<circle cx="' + x.toFixed(1) + '" cy="' + y.toFixed(1) + '" r="' + rad.toFixed(2) + '" fill="' + col(a) + '" opacity="' + ((on ? .6 : lo) + r() * (on ? .4 : .26)).toFixed(2) + '"/>'; }
    if (mode === 'halftone') {
      for (var y = 54; y < 360; y += 9.5) for (var x = 100; x < 540; x += 9.5) { if (!inBrain(x, y)) continue; var v = 0; BA.forEach(function (q, i) { v += AREAS[i][1] / 421 * Math.exp(-((x - q.x) * (x - q.x) + (y - q.y) * (y - q.y)) / 4200); }); dot(x, y, .8 + Math.min(1, v) * 3 * (.7 + r() * .3), near(x, y)); }
    } else { var n = 0, g = 0; while (n < (N || 860) && g++ < 40000) { var px = 90 + r() * 460, py = 46 + r() * 320; if (!inBrain(px, py)) continue; var u = r(); dot(px, py, u < .05 ? 3.1 : u < .22 ? 2 : 1.25, near(px, py)); n++; } }
    var q = BA[2], m = BA[0];
    if (!N) o += '<path d="M' + q.x + ',' + q.y + ' Q' + ((q.x + m.x) / 2 + 20) + ',' + ((q.y + m.y) / 2 + 34) + ' ' + m.x + ',' + m.y + '" fill="none" stroke="var(--acc)" stroke-width="1.3"/><circle cx="' + q.x + '" cy="' + q.y + '" r="3.2" fill="var(--acc)"/><circle cx="' + m.x + '" cy="' + m.y + '" r="4.2" fill="var(--acc)"/><circle cx="' + m.x + '" cy="' + m.y + '" r="9" fill="none" stroke="var(--acc)" opacity=".4"/>';
    if (!N) BA.forEach(function (b, i) { o += '<text x="' + b.lx + '" y="' + b.ly + '" text-anchor="middle"' + (i === hov ? ' class="on"' : '') + '>' + AREAS[i][0] + ' <tspan dx="3">' + AREAS[i][1] + '</tspan></text>'; });
    return (BRAIN_CACHE[ck] = '<svg class="bs" viewBox="60 30 520 344" preserveAspectRatio="xMidYMid meet">' + o + '</svg>');
  }
  function brainBody(d) {
    var panel = d.brain === 'panel', mode = panel ? 'cloud' : d.brain;
    var pop = '<div class="pop" style="right:' + (d.nav === 'side' || d.nav === 'rail' ? 12 : 18) + 'px;bottom:40px"><div class="row" style="gap:7px;font-weight:600;margin-bottom:6px"><i class="dot a0"></i>Spring Film</div><div class="kv"><span>Saves</span><b>142</b></div><div class="kv"><span>Groups</span><b>4</b></div><div class="kv"><span>Connections</span><b>38</b></div><div class="ag"><i class="dot acc"></i>Codex is reading it now</div></div>';
    var side = '<div class="bpanel"><span class="lbl" style="display:block;padding:2px 8px 8px">Areas · 1,284 saves</span>' + AREAS.map(function (a, i) { return '<div class="ar' + (i === 0 ? ' on' : '') + '"><div class="row"><span class="row" style="gap:7px"><i class="dot a' + i + '"></i>' + a[0] + '</span><em>' + a[1] + '</em></div><div class="mt"><i style="width:' + Math.round(a[1] / 421 * 100) + '%"></i></div></div>'; }).join('') + '<div class="ag acc row" style="gap:6px;font-size:12px;padding:10px 8px 0"><i class="dot acc"></i>Codex is in Spring Film</div></div>';
    return '<div class="brain' + (panel ? ' withp' : '') + '">' + brainSVG(mode) + '<div class="crumb">Brain</div>' + (panel ? side : '<div class="stats">1,284 saves · 5 areas</div>' + pop) + '<div class="hint"' + (panel ? ' style="right:176px"' : '') + '><span>Click an area to go in</span><span><kbd>esc</kbd>&nbsp; Back</span></div></div>';
  }
  var AREA_CACHE = {};
  function areaBody(d) {
    var mode = d.brain === 'areas' ? 'areas' : 'ink';
    if (!AREA_CACHE[mode]) {
      var r = rng(4711), o = '', G = [['Opening', 46, 184, 164, 70], ['Sound', 31, 404, 130, 56], ['Titles', 38, 474, 290, 62], ['Interviews', 27, 334, 300, 46]], col = mode === 'areas' ? 'var(--a0)' : 'var(--tx)';
      o += '<path d="M184,164 Q300,96 404,130" fill="none" stroke="var(--tx)" stroke-width=".8" opacity=".2"/><path d="M404,130 Q480,200 474,290" fill="none" stroke="var(--tx)" stroke-width=".8" opacity=".2"/>';
      G.forEach(function (g, gi) { o += '<circle cx="' + g[2] + '" cy="' + g[3] + '" r="' + (g[4] + 8) + '" fill="none" stroke="var(--line)"/>';
        for (var i = 0; i < g[1] * 2; i++) { var t = r() * 6.2832, rr = g[4] * Math.sqrt(r()) * .96, u = r(); o += '<circle cx="' + (g[2] + Math.cos(t) * rr).toFixed(1) + '" cy="' + (g[3] + Math.sin(t) * rr).toFixed(1) + '" r="' + (u < .08 ? 4 : u < .3 ? 2.7 : 1.8) + '" fill="' + col + '" opacity="' + ((gi === 0 ? .55 : .3) + r() * .4).toFixed(2) + '"/>'; }
        o += '<text x="' + g[2] + '" y="' + (g[3] - g[4] - 16) + '" text-anchor="middle"' + (gi === 0 ? ' class="on"' : '') + '>' + g[0] + ' <tspan dx="3">' + g[1] + '</tspan></text>'; });
      o += '<path d="M206,186 L206,262" fill="none" stroke="var(--acc)" stroke-width="1" opacity=".7"/><circle cx="206" cy="186" r="5.5" fill="var(--acc)"/><circle cx="206" cy="186" r="11" fill="none" stroke="var(--acc)" opacity=".45"/>';
      o += '<foreignObject x="84" y="258" width="184" height="100"><div xmlns="http://www.w3.org/1999/xhtml" class="pop in"><div class="lbl row" style="gap:6px">' + I('note') + 'Note · 1:04 am</div><div style="font-weight:500;margin:4px 0 6px;line-height:1.3">what if the credits run backwards</div><div class="ag" style="margin-top:0;padding-top:6px"><i class="dot acc"></i>Codex picked this up</div></div></foreignObject>';
      AREA_CACHE[mode] = '<svg class="bs" viewBox="70 30 500 344" preserveAspectRatio="xMidYMid meet">' + o + '</svg>';
    }
    return '<div class="brain">' + AREA_CACHE[mode] + '<div class="crumb"><span class="mu">Brain</span>' + I('right', 'mu3') + '<i class="dot a0" style="align-self:center"></i>Spring Film</div><div class="stats">142 saves · 4 groups</div><div class="hint"><span>Click a dot to open it</span><span><kbd>esc</kbd>&nbsp; Back to brain</span></div></div>';
  }

  function detail(short) {
    return '<div class="det"><span class="lbl">Article · 8 min read</span><h2 class="h">Storytelling in thirty seconds</h2><div class="row" style="gap:6px">' + ach(1) + '<span class="chip">Yesterday, 6:40 pm</span></div>' +
      '<div class="blk"><div class="lbl"><span>Why you saved it</span><span class="row" style="gap:5px">' + I('edit') + '</span></div><div style="line-height:1.5">For the Instagram series. You wanted a tighter way to open each reel.</div></div>' +
      '<div class="blk"><div class="lbl"><span>Connected to</span><span class="row" style="gap:4px">' + I('plus') + '</span></div><div class="cn">' + I('note', 'mu') + '<span class="n">Reel 04 script draft</span><i class="dot a1"></i></div><div class="cn">' + I('note', 'mu') + '<span class="n">Hooks that worked in March</span><i class="dot a1"></i></div>' + (short ? '' : '<div class="cn">' + I('note', 'mu') + '<span class="n">what if the credits run backwards</span><i class="dot a0"></i></div>') + '</div>' +
      '<div class="blk"><div class="lbl"><span>Agent activity</span></div><div class="tl acc"><i class="dot acc"></i><span>Claude Code read this, today 9:14</span></div><div class="tl mu"><i class="dot"></i><span>Used in three draft hooks, 9:20</span></div></div></div>';
  }
  function libBody(d) {
    var dk = d.nav === 'dock', tabs = '<div class="tabs"><span class="t">All <em>1,284</em></span><span class="t on">Articles <em>312</em></span><span class="t">Videos <em>96</em></span><span class="t">Images <em>540</em></span><span class="t">Notes <em>301</em></span><span class="t">Voice <em>35</em></span></div>';
    if (d.lib === 'table') return tabs + '<div class="tbl"><div class="tr hd lbl"><span></span><span>Title</span><span>Area</span><span>Saved</span></div>' + LIB.map(function (l, i) { return '<div class="tr' + (i === 0 ? ' on' : '') + '">' + I('article', 'mu') + '<b>' + l[0] + '</b><span class="r row" style="gap:6px"><i class="dot a' + l[2] + '"></i>' + AREAS[l[2]][0] + '</span><span class="r mu3">' + l[4] + '</span></div>'; }).join('') + '<div class="peek">' + detail(true) + '</div></div>';
    if (d.lib === 'grid') return tabs + '<div class="split"><div class="gridc">' + LIB.slice(0, dk ? 6 : 8).map(function (l, i) { return '<div class="cd' + (i === 0 ? ' on' : '') + '"><span class="lbl row" style="gap:6px">' + I('article') + l[1].split(' · ')[0] + '</span><b>' + l[0] + '</b><span class="s">' + l[1].split(' · ').slice(1).join(' · ') + '</span></div>'; }).join('') + '</div>' + detail(dk) + '</div>';
    return tabs + '<div class="split"><div class="lst">' + LIB.slice(0, dk ? 6 : 7).map(function (l, i) { return '<div class="li' + (i === 0 ? ' on' : '') + '">' + I('article', 'mu') + '<div style="min-width:0"><b>' + l[0] + '</b><div class="s">' + l[1] + '</div></div>' + ach(l[2]) + '</div>'; }).join('') + '</div>' + detail(dk) + '</div>';
  }

  function capture(d) {
    var card = d.rows === 'cards';
    return '<div class="stage"><div class="capp"><div class="t">' + mark(20) + '<span>what if the credits run backwards<span class="caret"></span></span></div>' + (card ? '<div class="att"><span class="chip">' + I('image') + 'frame-012.png</span><span class="chip">' + I('link') + 'vimeo.com/…</span></div>' : '') + '<div class="f"><span><kbd>↵</kbd>&nbsp; Save</span><span><kbd>⌘ ↵</kbd>&nbsp; Save and ask</span><span class="sp"></span><span class="row" style="gap:6px"><i class="dot a0"></i>Filing under Spring Film</span></div></div></div>';
  }
  function pg(n) { var o = ''; for (var i = 1; i <= 6; i++) o += '<i' + (i <= n ? ' class="on"' : '') + '></i>'; return '<span class="pg">' + o + '</span>'; }
  function onboarding() {
    return '<div class="obg">' +
      '<div class="ob wide">' + mark(44) + '<div class="h" style="font-size:26px;margin-top:12px">That Thing</div><div class="mu" style="font-size:14px;margin:6px 0 16px">Drop it now. Pick it up tomorrow, in any agent.</div><span class="btn pri" style="padding:0 22px">Begin</span></div>' +
      '<div class="ob"><span class="lbl">Step 1 of 6</span><h3 class="h">Where your brain lives</h3><div class="deck">Plain Markdown files on this Mac. Yours to open, move, or back up.</div><div class="r"><span class="sp"><b style="font-weight:500">~/ThatThing</b><small>New folder · 0 files</small></span><span class="btn s o">Change</span></div><div class="ft">' + pg(1) + '<span class="btn s pri">Continue</span></div></div>' +
      '<div class="ob"><span class="lbl">Step 2 of 6</span><h3 class="h">Save your first thought</h3><div class="deck">Press the shortcut anywhere and type anything. This is the whole habit.</div><div class="r"><span class="sp"><b style="font-weight:500">Capture shortcut</b><small>Click to record another</small></span><kbd style="font-size:12.5px;padding:3px 9px">⌥ Space</kbd></div><div class="r acc" style="gap:7px;font-size:12px"><i class="dot acc"></i>Waiting for your first thought</div><div class="ft">' + pg(2) + '<span class="mu3" style="font-size:12px">Nothing leaves this Mac</span></div></div>' +
      '<div class="ob"><span class="lbl">Step 3 of 6 · permission 2 of 3</span><h3 class="h" style="max-width:9.5ch">Let That Thing read screenshots</h3><div style="margin-top:16px"><span class="drag">' + mark(18) + 'That Thing<span class="sp"></span>' + I('grip', 'mu3') + '</span></div><svg style="position:absolute;left:150px;top:128px" width="34" height="30" viewBox="0 0 34 30"><path d="M2,6 C12,5 20,12 28,21" fill="none" stroke="var(--tx2)" stroke-width="1.2" stroke-dasharray="3 3"/><path d="M21,22 L29,22 L28,14" fill="none" stroke="var(--tx2)" stroke-width="1.2"/></svg><div class="sysm"><div style="color:#111;font-weight:600;padding:0 4px 4px">Screen Recording</div><div class="ap"><i></i>Another App</div><div class="ap"><i></i>Another App</div><div class="slot">Drop here</div></div><div class="ft">' + pg(3) + '<span class="mu3" style="font-size:12px">Skip this one</span></div></div>' +
      '<div class="ob"><span class="lbl">Step 4 of 6</span><h3 class="h">Connect your agents</h3><div class="deck" style="margin-bottom:8px">Turn on the ones you use.</div><div class="r" style="padding:5px 0"><b class="sp" style="font-weight:500">Claude Code</b><span class="tog"></span></div><div class="r" style="padding:5px 0"><b class="sp" style="font-weight:500">Codex</b><span class="tog"></span></div><div class="r" style="padding:5px 0"><b class="sp" style="font-weight:500">T3 Code</b><span class="tog off"></span></div><div class="ft">' + pg(4) + '<span class="btn s pri">Continue</span></div></div>' +
      '<div class="ob"><span class="lbl">Step 5 of 6</span><h3 class="h">Bring your phone</h3><div class="deck" style="max-width:21ch">Scan to pair. Everything is encrypted before it leaves a device.</div><div class="qr"><div></div></div><span class="mu3" style="font-size:12px">Recovery key saved to your keychain</span><div class="ft">' + pg(5) + '<span class="mu3" style="font-size:12px">Later</span></div></div>' +
      '<div class="ob"><span class="lbl">Step 6 of 6</span><h3 class="h">Now ask any agent</h3><div class="deck" style="margin-bottom:8px">Open one and ask what you just saved.</div><div class="q" style="font-size:12.5px">What did I just save?</div><div class="mu" style="margin-top:8px;font-size:12.5px">One thought, two minutes ago:</div><div style="font-weight:500;margin-top:2px">“what if the credits run backwards”</div><div class="ft">' + pg(6) + '<span class="btn s pri">Open That Thing</span></div></div>' +
      '</div>';
  }
  function settings(d) {
    var lt = d.th === 'light', sw = d.sw || ['#f5f4f1', '#0f0f0e'];
    var nav = ['General', 'Capture', 'Agents', 'Sync and devices', 'Vault', 'Updates', 'About'];
    function ag(n, s, on, b) { return '<div class="r"><span class="sp"><b style="font-weight:500">' + n + '</b><small>' + s + '</small></span>' + (b ? '<span class="btn s o">' + b + '</span>' : '<span class="tog' + (on ? '' : ' off') + '"></span>') + '</div>'; }
    return '<div class="win" style="--h:318px"><div class="set"><div class="snav">' + LIGHTS + nav.map(function (n) { return '<div class="ni' + (n === 'Agents' ? ' on' : '') + '">' + n + '</div>'; }).join('') + '</div><div class="pane"><h2 class="h">Agents</h2><div class="deck">Tools that can read and add to your brain.</div>' + ag('Claude Code', 'Last read 9:14 today · 3 items picked up this week', 1) + ag('Codex', 'Last read yesterday', 1) + ag('T3 Code', 'Threads can be started from Ask', 1) + ag('Cursor', 'Found, not connected', 0, 'Connect') + ag('Another tool', 'Copy the MCP config into any client', 0, 'Copy config') + '</div></div></div>' +
      '<div class="tri"><div class="scard"><h4>General</h4><div class="thp"><div' + (lt ? ' class="on"' : '') + '><i style="background:' + sw[0] + '"></i>Light</div><div' + (lt ? '' : ' class="on"') + '><i style="background:' + sw[1] + '"></i>Dark</div><div><i style="background:linear-gradient(105deg,' + sw[0] + ' 50%,' + sw[1] + ' 50%)"></i>System</div></div><div class="kv2"><span>Capture shortcut</span><kbd>⌥ Space</kbd></div><div class="kv2"><span>Open at login</span><span class="tog"></span></div></div>' +
      '<div class="scard"><h4>Sync and devices</h4><div class="kv2" style="border-top:0"><span>This Mac</span><span class="mu">Up to date</span></div><div class="kv2"><span>iPhone</span><span class="mu">2 min ago</span></div><div class="kv2"><span>Encryption</span><span class="mu">End-to-end</span></div><div class="kv2"><span class="btn s o">Add a device</span><span class="btn s o">Recovery key</span></div></div>' +
      '<div class="scard"><h4>Updates</h4><div class="kv2" style="border-top:0"><span>Version</span><span class="mu">0.4.0 (212)</span></div><div class="kv2"><span>Channel</span><span class="seg" style="padding:2px"><span class="on" style="padding:2px 9px">Stable</span><span style="padding:2px 9px">Nightly</span></span></div><div class="kv2"><span>Update automatically</span><span class="tog"></span></div><div class="kv2"><span class="btn s o">Check now</span><span class="mu3">Licenses</span></div></div></div>';
  }

  function tokens(d) { var t = {}, k, src = d.th === 'light' ? LIGHT : DARK; for (k in BASE) t[k] = BASE[k]; for (k in src) t[k] = src[k]; for (k in d.v) t[k] = d.v[k]; var s = ''; for (k in t) s += '--' + k + ':' + t[k] + ';'; return s; }
  function render(d, key) {
    var inner = key === 'cap' ? capture(d) : key === 'ask' ? shell(d, 'Ask', askBody(d), 480) : key === 'ans' ? shell(d, 'Ask', ansBody(d), 480) : key === 'brain' ? shell(d, 'Brain', brainBody(d), 480) : key === 'area' ? shell(d, 'Brain', areaBody(d), 480) : key === 'lib' ? shell(d, 'Library', libBody(d), 480) : key === 'ob' ? onboarding() : settings(d);
    return '<div class="d nav-' + d.nav + ' rows-' + d.rows + ' ' + d.cls + '" style="' + tokens(d).replace(/"/g, "'") + '">' + inner + '</div>';
  }
  // The direction picked on 2026-12-08: Quiet's layout in Graphite's colours, with a matching light theme.
  var QUIET = { h1: '28px', pad: '11px', rk: '16px', rbx: '16px' }, SW = ['#f5f5f7', '#1e1e1e'];
  function pick(th, note, v) { var d = D('Graphite Quiet', 'Pick', th, 'top', 'hero', 'table', 'cloud', 'split', note, v, 'mono-areas few cap-h'), k; for (k in QUIET) d.v[k] = QUIET[k]; d.v.font = d.v.lfont = "'Geist', system-ui, sans-serif"; d.v.hfont = "'Bricolage Grotesque', 'Geist', system-ui, sans-serif"; d.v.ht = '-.03em'; d.sw = SW; return d; }
  var PICKS = [
    pick('dark', 'Dark. Graphite greys, one blue, Quiet’s layout.', { bg: '#1e1e1e', panel: '#2a2a2c', raise: '#3a3a3c', tx: '#e8e8e8', tx2: '#98989d', tx3: '#6c6c70', btn: '#0a84ff', btntx: '#ffffff', acc: '#0a84ff', sbbg: '#262628', detbg: '#232325', segbg: '#2a2a2c', segon: '#48484a', stage: 'linear-gradient(160deg,#4a4a4e,#2a2a2c)' }),
    pick('light', 'Light. The same greys turned over, the same blue one step deeper.', { bg: '#f5f5f7', panel: '#ffffff', raise: '#e1e1e6', line: 'rgba(0,0,0,.09)', line2: 'rgba(0,0,0,.15)', tx: '#1d1d1f', tx2: '#6e6e73', tx3: '#8e8e93', btn: '#0071e3', btntx: '#ffffff', acc: '#0071e3', ok: '#2f9e4b', sbbg: '#eeeef1', detbg: '#fbfbfd', segbg: '#e6e6eb', segon: '#ffffff', hover: 'rgba(0,0,0,.04)', shadow: '0 1px 2px rgba(0,0,0,.06), 0 16px 32px -16px rgba(0,0,0,.2)', stage: 'linear-gradient(160deg,#dcdce1,#c2c2c9)' })
  ];
  var FONTS = [
    { n: 'Inter', b: "'Inter'", note: 'The current choice. Neutral, built for screens, the safe one.' },
    { n: 'Geist', b: "'Geist'", note: 'Tighter and more geometric. Reads as current, precise software.' },
    { n: 'Hanken Grotesk', b: "'Hanken Grotesk'", note: 'A classic grotesque. The nearest free relative of the reference site\u2019s face.' },
    { n: 'Schibsted Grotesk', b: "'Schibsted Grotesk'", note: 'Slightly editorial. Sharper shapes, more character in headlines.' },
    { n: 'Instrument Sans', b: "'Instrument Sans'", note: 'A little narrow and crisp. Looks designed without being loud.' },
    { n: 'DM Sans', b: "'DM Sans'", note: 'Rounder and friendlier. Less enterprise, more consumer.' },
    { n: 'Figtree', b: "'Figtree'", note: 'Soft and clean. Friendly without turning cute.' },
    { n: 'Manrope', b: "'Manrope'", note: 'Wide and geometric, with distinct numbers. A technical tone.' },
    { n: 'Onest', b: "'Onest'", note: 'Calm and even, with open shapes. Holds up at small sizes.' },
    { n: 'IBM Plex Sans', b: "'IBM Plex Sans'", ht: '-.015em', note: 'Engineered and a touch industrial. The most corporate of the set.' },
    { n: 'Bricolage + Inter', b: "'Inter'", h: "'Bricolage Grotesque'", ht: '-.03em', note: 'Quirky headlines over neutral text. The playful one.' },
    { n: 'Bricolage + Geist', b: "'Geist'", h: "'Bricolage Grotesque'", ht: '-.03em', note: 'Quirky headlines over tighter, more geometric text.' },
    { n: 'Space Grotesk + Inter', b: "'Inter'", h: "'Space Grotesk'", ht: '-.03em', note: 'Geometric headlines with odd details. Technical and a bit louder.' }
  ];
  function withType(d, f) { var c = {}, k; for (k in d) c[k] = d[k]; c.v = {}; for (k in d.v) c.v[k] = d.v[k]; if (f) { c.v.font = c.v.lfont = f.b + ', system-ui, sans-serif'; c.v.hfont = (f.h || f.b) + ', system-ui, sans-serif'; if (f.ht) c.v.ht = f.ht; } return c; }
  function spec(d) { return '<div class="d" style="' + tokens(d).replace(/"/g, "'") + '"><div class="spec"><div class="h" style="font-size:27px">What do you need?</div><div style="font-weight:500;margin-top:12px">the intro could just be the sound of the room</div><div class="mu" style="font-size:12px;margin-top:2px">2 connections · 12:51 am · 1,284 saves</div><div class="row" style="gap:8px;margin-top:13px"><span class="btn s pri">Claude Code</span><span class="chip">Spring Film</span><kbd>\u2325 Space</kbd><span class="sp"></span><span class="lbl">Recent</span></div></div></div>'; }
  var AX = { nav: { top: 'Pill tabs on top', side: 'Sidebar', rail: 'Icon rail', dock: 'Floating dock', cmd: 'Command bar', under: 'Underlined tabs' }, ask: { hero: 'Centred box', left: 'Box and two lists', chat: 'Feed, box at the bottom', digest: 'Digest cards' }, rows: { table: 'Ruled rows', cards: 'Card rows', compact: 'Tight rows' }, brain: { cloud: 'Point cloud', areas: 'Coloured areas', halftone: 'Halftone', panel: 'Cloud and area list' }, lib: { split: 'List and card', grid: 'Tiles and card', table: 'Table and floating card' } };
  function axes(d) { return ['nav', 'ask', 'rows', 'brain', 'lib'].map(function (k) { return AX[k][d[k]]; }); }
  return { DESIGNS: DESIGNS, SCREENS: SCREENS, render: render, axes: axes, PICKS: PICKS, withType: withType, FONTS: FONTS, spec: spec, tok: function (d) { return tokens(d).replace(/"/g, "'"); }, mark: mark, icon: I, brain: brainSVG, pad2: function (i) { return (i < 9 ? '0' : '') + (i + 1); } };
})();
