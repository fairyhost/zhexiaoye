// ask 确认窗：内容由 Rust 侧 ask:show 事件下发（动态复用同一窗口），答案带回 id
// 防止旧确认的迟到答案误答新确认
(function () {
  let cur = null;
  const $text = document.getElementById('q-text');
  const $hint = document.getElementById('q-hint');
  const $yes = document.getElementById('yes');
  const $no = document.getElementById('no');

  window.askAPI.onShow((p) => {
    cur = p || null;
    $text.textContent = (p && p.text) || '';
    $hint.textContent = (p && p.hint) || '';
    $hint.style.display = p && p.hint ? '' : 'none';
    $yes.textContent = (p && p.yesLabel) || '确定';
    $no.textContent = (p && p.noLabel) || '取消';
  });

  $yes.addEventListener('click', () => window.askAPI.answer(true, cur && cur.id));
  $no.addEventListener('click', () => window.askAPI.answer(false, cur && cur.id));

  // 页面加载完毕：通知主进程重发挂起中的确认内容（窗口刚建好时 emit 会丢）
  window.askAPI.ready();
})();
