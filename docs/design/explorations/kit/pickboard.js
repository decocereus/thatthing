document.getElementById('main').innerHTML = KIT.PICKS.map(function (d) {
  return '<section class="' + d.th + '"><h2>' + d.n + '</h2><p class="nt">' + d.note + '</p><p class="ax">' + KIT.axes(d).join(' · ') + '</p><div class="grid" style="min-height:0">' + KIT.SCREENS.map(function (s) { return '<div><p>' + s[1] + '</p>' + KIT.render(d, s[0]) + '</div>'; }).join('') + '</div></section>';
}).join('');
