// bridge.js —— Electron → Tauri 兼容桥
// 保持 zheye 原有页面代码（window.widgetAPI / memoAPI / ganttAPI / askAPI）签名不变，
// 底层改走 Tauri 的 invoke + event。页面 JS 无需任何修改。
//
// 拖拽方案：不用页面 mousemove 回放坐标，改为页面只发 drag-start / drag-end，
// 移动由 Rust 主进程 16ms 光标轮询驱动（与 zheye 原版 onDragTick 架构一致）。
// 这样贴边吸附/沿边滑动/拖离解除等逻辑全部留在主进程，页面零感知。
(function () {
  if (!window.__TAURI__) return; // 非 Tauri 环境直接跳过
  const invoke = window.__TAURI__.core.invoke;
  const listen = window.__TAURI__.event.listen;

  window.widgetAPI = {
    dragStart: () => invoke('widget_drag_start'),
    dragEnd: () => invoke('widget_drag_end'),
    toggleMemo: () => invoke('widget_toggle_memo'),
    showMenu: () => invoke('widget_menu'),
    setPeek: (on) => invoke('widget_peek', { on: !!on }),
    onBubble: (cb) => listen('widget:bubble', (e) => cb(e.payload)),
    onDockState: (cb) => {
      const p = listen('widget:dock-state', (e) => cb(e.payload));
      // 页面监听就绪后主动拉取一次当前停靠状态（否则启动恢复停靠态时页面收不到）
      invoke('widget_ready').catch(() => {});
      return p;
    },
  };

  window.memoAPI = {
    getState: () => invoke('memo_get_state'),
    addTask: (payload) => invoke('memo_add_task', { payload }),
    toggleDone: (id) => invoke('memo_toggle_done', { id }),
    updateTask: (payload) => invoke('memo_update_task', { payload }),
    deleteTask: (id) => invoke('memo_delete_task', { id }),
    hide: () => invoke('memo_hide'),
    getPinned: () => invoke('win_get_pinned', { which: 'memo' }),
    setPinned: (p) => invoke('win_set_pinned', { which: 'memo', pinned: !!p }),
    onState: (cb) => listen('memo:state', (e) => cb(e.payload)),
  };

  window.askAPI = {
    answer: (yes, id) => invoke('ask_answer', { yes: !!yes, id: id ?? null }),
    onShow: (cb) => listen('ask:show', (e) => cb(e.payload)),
    ready: () => invoke('ask_ready').catch(() => {}),
  };

  window.ganttAPI = {
    toggle: () => invoke('gantt_toggle'),
    ready: () => invoke('gantt_ready').catch(() => {}),
    getPinned: () => invoke('win_get_pinned', { which: 'gantt' }),
    setPinned: (p) => invoke('win_set_pinned', { which: 'gantt', pinned: !!p }),
  };
})();
