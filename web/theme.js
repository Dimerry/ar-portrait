/* 主题引导：A 浅色（默认）/ B 暗房 / C 暖色；支持 ?theme=a|b|c，右下角小圆点展开切换，记忆在 localStorage */
  (function () {
    var KEY = 'ar-theme';
    var q = new URLSearchParams(location.search).get('theme');
    var t = (q && /^(a|b|c)$/.test(q)) ? q : (localStorage.getItem(KEY) || 'a');
    if (!/^(a|b|c)$/.test(t)) t = 'a';
    document.documentElement.setAttribute('data-theme', t);
    if (q) { try { localStorage.setItem(KEY, t); } catch (e) {} }
    var NAMES = { a: 'A 浅色', b: 'B 暗色', c: 'C 暖色' };
    window.__setTheme = function (v) {
      if (!NAMES[v]) v = 'a';
      document.documentElement.setAttribute('data-theme', v);
      try { localStorage.setItem(KEY, v); } catch (e) {}
      var btn = document.querySelector('.theme-fab .t-btn');
      if (btn) btn.textContent = v.toUpperCase();
      Array.prototype.forEach.call(document.querySelectorAll('.theme-fab .t-list button'), function (b) {
        b.classList.toggle('on', b.getAttribute('data-t') === v);
      });
    };
    window.addEventListener('DOMContentLoaded', function () {
      if (document.querySelector('.theme-fab')) return;
      var d = document.createElement('div');
      d.className = 'theme-fab';
      d.innerHTML = '<button class="t-btn" type="button" aria-label="切换主题"></button>' +
        '<div class="t-list">' + [['a', 'A 浅色'], ['b', 'B 暗色'], ['c', 'C 暖色']].map(function (x) {
          return '<button type="button" data-t="' + x[0] + '">' + x[1] + '</button>';
        }).join('') + '</div>';
      document.body.appendChild(d);
      d.querySelector('.t-btn').addEventListener('click', function (ev) {
        ev.stopPropagation();
        d.classList.toggle('open');
      });
      Array.prototype.forEach.call(d.querySelectorAll('.t-list button'), function (b) {
        b.addEventListener('click', function (ev) {
          ev.stopPropagation();
          window.__setTheme(b.getAttribute('data-t'));
          d.classList.remove('open');
        });
      });
      document.addEventListener('click', function () { d.classList.remove('open'); });
      window.__setTheme(document.documentElement.getAttribute('data-theme') || 'a');
    });
  })();
