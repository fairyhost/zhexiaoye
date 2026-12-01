// 折小页（zhexiaoye）—— 折页的 Tauri 轻量化重构
// 功能：透明置顶挂件 + 清单窗 + 甘特窗 + 托盘 + 任务 CRUD + 置顶开关
//       + 尺寸切换 + 贴边吸附（右缘）+ 悬停弹出（加速球式）
// 已含：到期提醒调度、数据位置切换、托盘左键开关清单、单实例锁
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use tauri_plugin_notification::NotificationExt;
use tauri::{
    menu::{CheckMenuItem, ContextMenu, Menu, MenuItem, PredefinedMenuItem, Submenu},
    tray::TrayIconBuilder,
    AppHandle, Emitter, Manager, Monitor, State, WebviewUrl, WebviewWindowBuilder,
};

// ---------------------------------------------------------------------------
// 常量（与 zheye main.js 对齐）
// ---------------------------------------------------------------------------

const SNAP_PX: f64 = 8.0;        // 距屏幕边多少逻辑像素内才算"顶到边"
const DOCK_DWELL_MS: u64 = 500;  // 顶住边缘多久才吸附（防止路过/停放误触发）
const PEEK_COOLDOWN_MS: u64 = 250; // 弹出后冷却期内不收回，防尺寸切换瞬间误判抖动
const REVEAL_RATIO: f64 = 0.35;  // 收起条宽度占全身高度比例（皮肤 manifest dock.reveal）
const WIDGET_SIZES: [(&str, f64); 4] = [("极小", 100.0), ("小", 140.0), ("中", 200.0), ("大", 280.0)];

// ---------------------------------------------------------------------------
// 本地 JSON 存储（对应 zheye 的 store.js：临时文件 + 原子替换，防断电损坏）
// ---------------------------------------------------------------------------

struct Store {
    path: PathBuf,
    data: Value,
}

impl Store {
    fn load(dir: &PathBuf, name: &str, defaults: Value) -> Store {
        let path = dir.join(name);
        let mut data = defaults;
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(Value::Object(parsed)) = serde_json::from_str(&raw) {
                if let Some(obj) = data.as_object_mut() {
                    for (k, v) in parsed {
                        obj.insert(k, v);
                    }
                }
            }
        }
        Store { path, data }
    }

    fn save(&self) {
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp = self.path.with_extension("tmp");
        if let Ok(s) = serde_json::to_string_pretty(&self.data) {
            if fs::write(&tmp, s).is_ok() {
                let _ = fs::rename(&tmp, &self.path);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 停靠 / 拖拽运行时状态（对应 zheye 的 dragState / peeked / peekCooldownUntil）
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct DockInfo {
    side: String,       // 只支持 "right"（原版设计：仅右停靠）
    along: f64,         // 沿边位置（物理像素，右停靠时为窗口中心 y）
    display_name: String, // 吸附时锁定的显示器（防止两屏交界串屏）
}

struct DragState {
    off_x: f64,           // 光标→窗口左上角偏移（物理像素）
    off_y: f64,
    start_x: f64,         // 拖拽起点光标位置
    start_y: f64,
    dock: Option<DockInfo>, // 拖拽中的停靠状态（从配置克隆）
    peek_drag: bool,        // 弹出态按下：沿边滑动保持全身尺寸
    pending_since: Option<u64>, // 顶边吸附的起始时刻
    dock_start_dist: Option<f64>, // 拖拽起点光标到停靠边的距离
    start_along: Option<f64>,     // 沿边滑动的 along 基准
}

struct DockRuntime {
    drag: Option<DragState>,
    peeked: bool,
    cooldown_until: u64,
}

struct AppState {
    tasks: Mutex<Store>,
    config: Mutex<Store>,
    dock_rt: Mutex<DockRuntime>,
    ask: Mutex<Option<AskPending>>,
    // 甘特窗创建时间戳(ms)；0=页面已 ready 并显示。用于防创建竞态期间的重复触发
    gantt_born: Mutex<u64>,
    // 挂件首帧是否已亮出：页面(CSS/JS/停靠态)就绪前窗口保持隐藏，
    // 否则 WebView2 会把"样式生效前"的白底首帧定格下来（开机自启时可见）
    widget_shown: AtomicBool,
}

// 进行中的 ask 确认：ask_ready 重发 payload 用（窗口刚建好时 emit 会丢），tx 回传结果
struct AskPending {
    id: String,
    tx: std::sync::mpsc::Sender<bool>,
    payload: Value,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn uid() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    format!("{:x}{:x}", now_ms(), RandomState::new().build_hasher().finish())
}

// Unix 时间戳 → "YYYY-MM-DDTHH:MM:SS" 本地近似（civil_from_days 算法，仅用于备份文件元信息）
fn iso_now() -> String {
    let secs = now_ms() / 1000;
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let (y, m, d) = civil_date(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        y, m, d, rem / 3600, rem % 3600 / 60, rem % 60
    )
}

// 天数（自 epoch）→ 公历年月日（Howard Hinnant civil_from_days）
fn civil_date(days: i64) -> (i64, u32, u32) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

// 当天日期字符串（按东八区近似本地日；仅用于示例任务，无关紧要处）
fn date_str(day_offset: i64) -> String {
    let days = ((now_ms() / 1000 + 8 * 3600) / 86400) as i64 + day_offset;
    let (y, m, d) = civil_date(days);
    format!("{:04}-{:02}-{:02}", y, m, d)
}

// 首次启动预置示例任务（对应 zheye main.js 的 firstRun 预置，让新用户直接看到各状态样式）
fn preset_tasks() -> Value {
    let mk = |text: &str, start: String, deadline: String| {
        json!({
            "id": uid(),
            "text": text,
            "start": start,
            "deadline": deadline,
            "desc": "",
            "done": false,
            "createdAt": now_ms(),
            "finishedAt": Value::Null,
            "remindedAt": Value::Null,
        })
    };
    json!({ "items": [
        mk("示例：我在甘特图里是一根完整横条（开始→完成）", format!("{}T09:00", date_str(-1)), format!("{}T18:00", date_str(1))),
        mk("示例：点左侧 ✓ 完成我，看看划线沉底", String::new(), format!("{}T23:59", date_str(0))),
        mk("示例：我是逾期标红的样子，不需要就删掉", String::new(), format!("{}T18:00", date_str(-1))),
        mk("示例：留空日期就是「待安排」，归长远", String::new(), String::new()),
    ] })
}

// ---------------------------------------------------------------------------
// 停靠几何工具（全部物理像素；对应 zheye 的 dockGeom / dockExpandedGeom 等）
// ---------------------------------------------------------------------------

fn widget_h(state: &State<AppState>) -> f64 {
    state.config.lock().unwrap().data["widgetHeight"].as_f64().unwrap_or(100.0)
}

fn peek_mode(config: &Store) -> &'static str {
    if config.data["dockPeekMode"].as_str() == Some("pinned") { "pinned" } else { "hover" }
}

fn parse_dock(v: &Value) -> Option<DockInfo> {
    let side = v["side"].as_str()?;
    let along = v["along"].as_f64()?;
    if !along.is_finite() {
        return None; // along 脏数据按未停靠处理
    }
    Some(DockInfo {
        side: side.to_string(),
        along,
        display_name: v["display"].as_str().unwrap_or("").to_string(),
    })
}

fn dock_to_json(d: &DockInfo) -> Value {
    json!({ "side": d.side, "along": d.along, "display": d.display_name })
}

// 吸附时记住的显示器优先，防止两屏交界处（主屏右缘=副屏左缘）串屏
fn find_dock_monitor(app: &AppHandle, dock: &DockInfo) -> Option<Monitor> {
    let monitors = app.available_monitors().ok()?;
    if !dock.display_name.is_empty() {
        if let Some(m) = monitors
            .iter()
            .find(|m| m.name().map(|n| n == &dock.display_name).unwrap_or(false))
        {
            return Some(m.clone());
        }
    }
    monitors
        .iter()
        .find(|m| {
            let wa = m.work_area();
            dock.along >= wa.position.y as f64
                && dock.along <= wa.position.y as f64 + wa.size.height as f64
        })
        .cloned()
}

// 显示器 d 的右缘是否是真实屏幕外缘（右侧没有相邻显示器）。
// 两屏交界不能吸附——"收进边缘"会把身子推进隔壁屏幕。
fn is_outer_right_edge(app: &AppHandle, d: &Monitor) -> bool {
    let Ok(monitors) = app.available_monitors() else { return true };
    !monitors.iter().any(|o| {
        o.name() != d.name() && o.position().x >= d.position().x + d.size().width as i32 - 1
    })
}

// 收起态（加速球式）：窗口只占露出条宽度，贴图以全身尺寸渲染、右侧溢出被窗口裁掉。
// 窗口全程不出屏，规避越界窗口在 Windows 上的怪癖。
fn dock_geom(dock: &DockInfo, h_phys: f64, m: &Monitor) -> (f64, f64, f64, f64) {
    let wa = m.work_area();
    let sf = m.scale_factor();
    let reveal = (h_phys * REVEAL_RATIO).round().max((24.0 * sf).round());
    let along = if dock.along.is_finite() {
        dock.along
    } else {
        wa.position.y as f64 + wa.size.height as f64 / 2.0
    };
    let y = (along - h_phys / 2.0).clamp(
        wa.position.y as f64,
        wa.position.y as f64 + wa.size.height as f64 - h_phys,
    );
    (
        (wa.position.x + wa.size.width as i32) as f64 - reveal,
        y,
        reveal,
        h_phys,
    )
}

// 悬停弹出态：全身尺寸贴着停靠边，沿边位置不变
fn dock_expanded_geom(dock: &DockInfo, h_phys: f64, m: &Monitor) -> (f64, f64, f64, f64) {
    let wa = m.work_area();
    let along = if dock.along.is_finite() {
        dock.along
    } else {
        wa.position.y as f64 + wa.size.height as f64 / 2.0
    };
    let y = (along - h_phys / 2.0).clamp(
        wa.position.y as f64,
        wa.position.y as f64 + wa.size.height as f64 - h_phys,
    );
    (
        (wa.position.x + wa.size.width as i32) as f64 - h_phys,
        y,
        h_phys,
        h_phys,
    )
}

fn set_window_geom(w: &tauri::WebviewWindow, g: (f64, f64, f64, f64)) {
    let _ = w.set_size(tauri::PhysicalSize::new(g.2.round() as u32, g.3.round() as u32));
    let _ = w.set_position(tauri::PhysicalPosition::new(g.0.round() as i32, g.1.round() as i32));
}

// 显示器工作区 → 物理像素元组（带兜底）
fn work_area_px(m: Option<Monitor>) -> (f64, f64, f64, f64) {
    m.map(|mm| {
        let r = mm.work_area();
        (
            r.position.x as f64,
            r.position.y as f64,
            r.size.width as f64,
            r.size.height as f64,
        )
    })
    .unwrap_or((0.0, 0.0, 1920.0, 1040.0))
}

// 广播停靠状态给挂件页面（widget.js 的 onDockState 据此切换 CSS 类）
fn send_dock_state(app: &AppHandle) {
    let state: State<AppState> = app.state();
    let rt = state.dock_rt.lock().unwrap();
    let config = state.config.lock().unwrap();
    let dock = match rt.drag.as_ref() {
        Some(d) => d.dock.clone(),
        None => parse_dock(&config.data["dock"]),
    };
    let peeking = dock.is_some()
        && rt.peeked
        && (rt.drag.is_none() || rt.drag.as_ref().map(|d| d.peek_drag).unwrap_or(false));
    let payload = json!({
        "docked": dock.is_some(),
        "side": dock.as_ref().map(|d| d.side.clone()),
        "peeked": peeking,
        "widget": config.data["widgetHeight"].as_f64().unwrap_or(100.0),
        "peekMode": peek_mode(&config),
    });
    drop(rt);
    drop(config);
    if let Some(w) = app.get_webview_window("widget") {
        let _ = w.emit("widget:dock-state", payload);
    }
}

// ---------------------------------------------------------------------------
// 窗口管理
// ---------------------------------------------------------------------------

fn set_memo_visible(app: &AppHandle, show: bool) {
    if let Some(w) = app.get_webview_window("memo") {
        if show {
            let _ = w.show();
            let _ = w.set_focus();
        } else {
            let _ = w.hide();
        }
    }
}

// 清单窗目标位置：贴着挂件旁边（默认左侧弹出，左放不下翻右侧，夹在工作区内）。
// 对应 zheye main.js 的 memoTargetPos()，坐标统一用逻辑像素
fn place_memo_near_widget(app: &AppHandle) {
    let Some(widget) = app.get_webview_window("widget") else { return };
    let Some(memo) = app.get_webview_window("memo") else { return };
    let sf = widget.scale_factor().unwrap_or(1.0);
    let (wx, wy) = widget
        .outer_position()
        .map(|p| (p.x as f64 / sf, p.y as f64 / sf))
        .unwrap_or((0.0, 0.0));
    let ww = widget
        .outer_size()
        .map(|s| s.width as f64 / sf)
        .unwrap_or(100.0);
    let (mw, mh) = {
        let measured = memo
            .outer_size()
            .ok()
            .map(|s| (s.width as f64 / sf, s.height as f64 / sf));
        let state: State<AppState> = app.state();
        let config = state.config.lock().unwrap();
        let cw = config.data["memoSize"]["width"].as_f64().unwrap_or(360.0);
        let ch = config.data["memoSize"]["height"].as_f64().unwrap_or(520.0);
        measured.unwrap_or((cw, ch))
    };
    let (wa_x, wa_y, wa_w, wa_h) = widget
        .current_monitor()
        .ok()
        .flatten()
        .map(|m| {
            let msf = m.scale_factor();
            let r = m.work_area();
            (
                r.position.x as f64 / msf,
                r.position.y as f64 / msf,
                r.size.width as f64 / msf,
                r.size.height as f64 / msf,
            )
        })
        .unwrap_or((0.0, 0.0, 1920.0, 1040.0));
    let mut x = wx - mw - 14.0; // 默认在挂件左侧弹出
    if x < wa_x {
        x = wx + ww + 14.0; // 左侧放不下 → 翻到挂件右侧
    }
    x = x.clamp(wa_x, wa_x + wa_w - mw);
    let y = wy.clamp(wa_y, wa_y + wa_h - mh);
    let _ = memo.set_position(tauri::LogicalPosition::new(x, y));
}

fn toggle_memo(app: &AppHandle) {
    match app.get_webview_window("memo") {
        Some(w) => {
            let visible = w.is_visible().unwrap_or(false);
            if visible {
                set_memo_visible(app, false);
            } else {
                place_memo_near_widget(app); // 先定位后显示，避免可见跳位
                set_memo_visible(app, true);
            }
        }
        None => {
            if create_memo_window(app).is_ok() {
                place_memo_near_widget(app);
                set_memo_visible(app, true);
            }
        }
    }
}

fn toggle_gantt(app: &AppHandle) {
    let born = {
        let state: State<AppState> = app.state();
        let b = *state.gantt_born.lock().unwrap();
        b
    };
    if let Some(w) = app.get_webview_window("gantt") {
        // 创建后 1.5s 内忽略重复触发：窗口还在加载（页面未 ready）时，
        // 第二次 toggle 会把刚出现的窗口当"已可见"藏掉，表现为白屏后消失
        if born > 0 && now_ms().saturating_sub(born) < 1500 {
            return;
        }
        if w.is_visible().unwrap_or(false) {
            let _ = w.hide();
        } else {
            let _ = w.show();
            let _ = w.set_focus();
        }
        return;
    }
    // 关键防重：窗口正在创建中（build 已发起但还没注册进管理器）时，
    // get_webview_window 拿不到窗口，后续点击会各自走创建路径 → 连点弹出多个甘特窗。
    // 因此创建路径也要冷却：最近 2.5s 内发起过创建就直接忽略本次点击
    if born > 0 && now_ms().saturating_sub(born) < 2500 {
        return;
    }
    let state: State<AppState> = app.state();
    let (pinned, width, height) = {
        let config = state.config.lock().unwrap();
        (
            config.data["ganttPinned"].as_bool().unwrap_or(true),
            config.data["ganttSize"]["width"].as_f64().unwrap_or(1000.0),
            config.data["ganttSize"]["height"].as_f64().unwrap_or(640.0),
        )
    };
    *state.gantt_born.lock().unwrap() = now_ms();
    match WebviewWindowBuilder::new(app, "gantt", WebviewUrl::App("gantt.html".into()))
        .title("甘特图")
        .inner_size(width, height)
        .always_on_top(pinned)
        // 渲染完成前不显示（gantt.js 首次渲染后调 gantt_ready 显示），杜绝白屏
        .visible(false)
        .build()
    {
        Ok(_) => {
            // 兜底：页面 2.5s 内未 ready（加载失败等）则强制显示，避免窗口永远隐形
            let h = app.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(2500));
                let still_loading = {
                    let state: State<AppState> = h.state();
                    let v = *state.gantt_born.lock().unwrap();
                    v != 0
                };
                if still_loading {
                    if let Some(w) = h.get_webview_window("gantt") {
                        let _ = w.show();
                        let _ = w.set_focus();
                    }
                }
            });
        }
        Err(_) => {
            // 创建失败：清掉时间戳，让下次点击能重新走创建路径
            *state.gantt_born.lock().unwrap() = 0;
        }
    }
}

// 甘特页首次渲染完成回调：显示窗口（对应 ask_ready 的隐藏创建模式）
#[tauri::command]
async fn gantt_ready(app: AppHandle) -> Result<(), String> {
    {
        let state: State<AppState> = app.state();
        *state.gantt_born.lock().unwrap() = 0;
    }
    if let Some(w) = app.get_webview_window("gantt") {
        let _ = w.show();
        let _ = w.set_focus();
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 开机启动（对应 zheye 的 getAutoStart/setAutoStart；插件写 HKCU Run 注册表）
// ---------------------------------------------------------------------------

fn get_autostart(app: &AppHandle) -> bool {
    use tauri_plugin_autostart::ManagerExt;
    app.autolaunch().is_enabled().unwrap_or(false)
}

fn set_autostart(app: &AppHandle, on: bool) {
    use tauri_plugin_autostart::ManagerExt;
    // 调试版不写开机启动：debug 构建是 console 子系统，注册进去以后每次开机都会
    // 多挂一个黑框控制台（Windows Terminal 里一个空白标签），关掉它等于杀掉应用。
    if on && cfg!(debug_assertions) {
        if let Some(w) = app.get_webview_window("widget") {
            let _ = w.emit("widget:bubble", json!({ "text": "调试版不写开机启动，请用安装版" }));
        }
        return;
    }
    let al = app.autolaunch();
    let r = if on { al.enable() } else { al.disable() };
    if let Err(e) = r {
        notify_bubble(app, &format!("开机启动设置失败：{}", e));
    }
}

// 导入/导出结果反馈：挂件气泡 + 打开清单窗让用户确认（对应 zheye 的 notifyDone）
fn notify_bubble(app: &AppHandle, text: &str) {
    if let Some(w) = app.get_webview_window("widget") {
        let _ = w.emit("widget:bubble", json!({ "text": text.chars().take(24).collect::<String>() }));
    }
    if !app
        .get_webview_window("memo")
        .map(|m| m.is_visible().unwrap_or(false))
        .unwrap_or(false)
    {
        toggle_memo(app);
    }
}

// ---------------------------------------------------------------------------
// 数据导入 / 导出（对应 zheye 的 exportData/importData，备份格式与折页互通）
// ---------------------------------------------------------------------------

const DATA_APP_ID: &str = "zheye"; // 与折页备份格式保持一致，跨版本互导

fn export_data(app: &AppHandle) {
    use tauri_plugin_dialog::DialogExt;
    let state: State<AppState> = app.state();
    let (tasks_v, config_v) = {
        let tasks = state.tasks.lock().unwrap();
        let config = state.config.lock().unwrap();
        (tasks.data.clone(), config.data.clone())
    };
    let stamp = iso_now()[..10].replace('-', "");
    let path = app
        .dialog()
        .file()
        .add_filter("JSON 备份", &["json"])
        .set_file_name(format!("zheye-backup-{}.json", stamp))
        .blocking_save_file();
    let Some(path) = path else { return };
    let Ok(path) = path.into_path() else { return };
    let payload = json!({
        "app": DATA_APP_ID,
        "version": 1,
        "exportedAt": iso_now(),
        "tasks": tasks_v,
        "config": config_v,
    });
    match serde_json::to_string_pretty(&payload)
        .map_err(|e| e.to_string())
        .and_then(|s| fs::write(&path, s).map_err(|e| e.to_string()))
    {
        Ok(_) => {
            notify_bubble(app, &format!("✅ 已导出到 {}", path.display()));
        }
        Err(e) => {
            app.dialog()
                .message(format!("导出失败：{}", e))
                .title("导出失败")
                .blocking_show();
        }
    }
}

// ---------------------------------------------------------------------------
// ask 确认窗：应用内 HTML 确认框（替代原生消息框——原生框弹出前主线程无响应反馈，
// Windows 会显示转圈光标几百毫秒；ask 窗预热后即时弹出，样式也与整体 UI 统一）
// ---------------------------------------------------------------------------

fn create_ask_window(app: &AppHandle) -> tauri::Result<()> {
    let w = WebviewWindowBuilder::new(app, "ask", WebviewUrl::App("ask.html".into()))
        .title("折小页")
        .inner_size(340.0, 160.0)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .center()
        .visible(false)
        .build()?;
    // 点 X 关闭 = 取消：回传 false 并隐藏窗口（复用，不销毁）
    let h = app.clone();
    w.on_window_event(move |event| {
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            resolve_ask(&h, false);
            if let Some(win) = h.get_webview_window("ask") {
                let _ = win.hide();
            }
        }
    });
    Ok(())
}

// 挂起一个 ask 确认并阻塞等待答案（必须在后台线程调用）。超时/窗口丢失视为取消
fn ask_confirm(app: &AppHandle, text: &str, hint: &str, yes_label: &str, no_label: &str) -> bool {
    let state: State<AppState> = app.state();
    if app.get_webview_window("ask").is_none() {
        if create_ask_window(app).is_err() {
            return false;
        }
    }
    let id = uid();
    let payload = json!({
        "id": id,
        "text": text,
        "hint": hint,
        "yesLabel": yes_label,
        "noLabel": no_label,
    });
    let (tx, rx) = std::sync::mpsc::channel();
    *state.ask.lock().unwrap() = Some(AskPending {
        id: id.clone(),
        tx,
        payload: payload.clone(),
    });
    // 窗口刚创建时页面可能还没加载完（emit 会丢），ask.js 加载完会调 ask_ready 重发
    let _ = app.emit_to("ask", "ask:show", payload);
    if let Some(w) = app.get_webview_window("ask") {
        let _ = w.show();
        let _ = w.set_focus();
    } else {
        *state.ask.lock().unwrap() = None;
        return false;
    }
    rx.recv_timeout(std::time::Duration::from_secs(300)).unwrap_or(false)
}

// 回传确认结果并清掉挂起项
fn resolve_ask(app: &AppHandle, yes: bool) {
    let state: State<AppState> = app.state();
    let pending = state.ask.lock().unwrap().take();
    if let Some(p) = pending {
        let _ = p.tx.send(yes);
    }
}

#[tauri::command]
async fn ask_answer(
    app: AppHandle,
    state: State<'_, AppState>,
    yes: bool,
    id: Option<String>,
) -> Result<(), String> {
    // id 校验：防止旧窗口的过期答案误答新确认
    let matched = {
        let guard = state.ask.lock().unwrap();
        match guard.as_ref() {
            Some(p) => id.as_deref().map(|i| i == p.id).unwrap_or(true),
            None => false,
        }
    };
    if matched {
        resolve_ask(&app, yes);
    }
    if let Some(w) = app.get_webview_window("ask") {
        let _ = w.hide();
    }
    Ok(())
}

#[tauri::command]
async fn ask_ready(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let payload = state.ask.lock().unwrap().as_ref().map(|p| p.payload.clone());
    if let Some(payload) = payload {
        let _ = app.emit_to("ask", "ask:show", payload);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 数据存储位置（对应 zheye dataDir.js：指针文件 + 事务式切换）
// 指针文件放默认目录——无论数据搬到哪，启动时永远找得到它
// ---------------------------------------------------------------------------
const DATA_FILES: [&str; 2] = ["tasks.json", "config.json"];

fn data_default_dir(app: &AppHandle) -> PathBuf {
    app.path().app_data_dir().unwrap_or_else(|_| {
        PathBuf::from(std::env::var("APPDATA").unwrap_or_default()).join("zhexiaoye")
    })
}

fn data_current_dir(app: &AppHandle) -> PathBuf {
    let def = data_default_dir(app);
    if let Ok(s) = fs::read_to_string(def.join("data-location.txt")) {
        let s = s.trim();
        if !s.is_empty() && Path::new(s).is_absolute() {
            return PathBuf::from(s);
        }
    }
    def
}

fn data_is_custom(app: &AppHandle) -> bool {
    data_current_dir(app) != data_default_dir(app)
}

// 原子写指针：先写临时文件再改名，避免写一半留下半截指针
fn data_write_pointer(app: &AppHandle, dir: &Path) -> Result<(), String> {
    let p = data_default_dir(app).join("data-location.txt");
    let tmp = p.with_extension("tmp");
    fs::write(&tmp, dir.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &p).map_err(|e| e.to_string())?;
    Ok(())
}

// 真实可写性测试（Windows 上 W_OK 对目录不可靠，直接写探针文件）
fn data_assert_writable(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let probe = dir.join(".zhexiaoye-write-test");
    fs::write(&probe, b"ok").map_err(|e| e.to_string())?;
    let _ = fs::remove_file(&probe);
    Ok(())
}

// 复制数据文件并逐个字节级校验，任何失败即中止
fn data_copy_and_verify(from: &Path, to: &Path) -> Result<usize, String> {
    let mut copied = 0usize;
    for f in DATA_FILES {
        let src = from.join(f);
        if !src.exists() {
            continue;
        }
        let dst = to.join(f);
        fs::copy(&src, &dst).map_err(|e| format!("复制 {} 失败：{}", f, e))?;
        let a = fs::read(&src).map_err(|e| e.to_string())?;
        let b = fs::read(&dst).map_err(|e| e.to_string())?;
        if a != b {
            return Err(format!("复制校验失败：{}", f));
        }
        copied += 1;
    }
    Ok(copied)
}

// 事务式切换：落盘 → 复制+校验 → 写指针（提交点）→ 内存切换 → 清理旧文件
// 提交点之前失败 = 继续用旧目录；之后失败 = 新目录已生效，旧目录只是残留副本
fn data_change_to(app: &AppHandle, new_dir: &Path) -> Result<usize, String> {
    let cur = data_current_dir(app);
    if cur == new_dir {
        return Ok(0);
    }
    data_assert_writable(new_dir)?;
    let state: State<AppState> = app.state();
    {
        let tasks = state.tasks.lock().unwrap();
        let config = state.config.lock().unwrap();
        tasks.save();
        config.save();
    }
    let copied = data_copy_and_verify(&cur, new_dir)?;
    data_write_pointer(app, new_dir)?; // 提交点
    {
        let mut tasks = state.tasks.lock().unwrap();
        let keep = tasks.data.clone();
        tasks.path = new_dir.join("tasks.json");
        *tasks = Store::load(&new_dir.to_path_buf(), "tasks.json", keep);
        let mut config = state.config.lock().unwrap();
        let keep = config.data.clone();
        config.path = new_dir.join("config.json");
        *config = Store::load(&new_dir.to_path_buf(), "config.json", keep);
    }
    for f in DATA_FILES {
        let _ = fs::remove_file(cur.join(f));
    }
    Ok(copied)
}

fn data_reset_to_default(app: &AppHandle) -> Result<usize, String> {
    let def = data_default_dir(app);
    data_change_to(app, &def)
}

// 菜单项太长会被系统截断，掐中间保住盘符和末级目录名（zheye shortPath 同款）
fn short_path(p: &str) -> String {
    let n = p.chars().count();
    if n > 46 {
        let head: String = p.chars().take(22).collect();
        let tail: String = p.chars().skip(n - 22).collect();
        format!("{}…{}", head, tail)
    } else {
        p.to_string()
    }
}

// 数据位置变更/恢复结果反馈：系统通知 + 挂件气泡
fn notify_done(app: &AppHandle, title: &str, body: &str) {
    let _ = app.notification().builder().title(title).body(body).show();
    notify_bubble(app, &body.chars().take(24).collect::<String>());
}

fn change_data_location(app: &AppHandle) {
    use tauri_plugin_dialog::DialogExt;
    let app2 = app.clone();
    // pick_folder 是回调式（无阻塞版），对话框不堵调用线程
    app.dialog()
        .file()
        .set_title("选择数据存储位置")
        .pick_folder(move |picked| {
            std::thread::spawn(move || {
                let Some(p) = picked else { return };
                let Ok(dir) = p.into_path() else { return };
                match data_change_to(&app2, &dir) {
                    Ok(n) => notify_done(
                        &app2,
                        "数据位置已更改",
                        &format!("✅ 已迁移 {} 个文件到 {}", n, dir.display()),
                    ),
                    Err(e) => {
                        let _ = app2
                            .dialog()
                            .message(format!("数据仍在原位置，未受影响。\n\n{}", e))
                            .title("更改失败")
                            .blocking_show();
                    }
                }
            });
        });
}

fn reset_data_location_flow(app: &AppHandle) {
    use tauri_plugin_dialog::DialogExt;
    let def = data_default_dir(app);
    match data_reset_to_default(app) {
        Ok(n) => notify_done(
            app,
            "已恢复默认数据位置",
            &format!("✅ 数据已迁回 {}（{} 个文件）", def.display(), n),
        ),
        Err(e) => {
            let _ = app
                .dialog()
                .message(format!("数据仍在原位置，未受影响。\n\n{}", e))
                .title("恢复失败")
                .blocking_show();
        }
    }
}

// ---------------------------------------------------------------------------
// 到期提醒（对应 zheye scanReminders：每 30 秒扫描，remindedAt 打戳防重复）
// 有具体时间（且非默认 18:00）→ 截止前 5 分钟提醒；只有日期（或默认 18:00）→
// 到期日当天 09:30 提醒；错过一次的补发一次
// ---------------------------------------------------------------------------
const DEFAULT_DL_TIME: &str = "18:00";
const EARLY_WARN_MS: i64 = 5 * 60_000;

fn dl_ts_ms(dl: &str) -> Option<i64> {
    use chrono::TimeZone;
    let tz = chrono::Local;
    if dl.len() == 10 {
        let d = chrono::NaiveDate::parse_from_str(dl, "%Y-%m-%d").ok()?;
        let ndt = d.and_hms_opt(23, 59, 59)?;
        tz.from_local_datetime(&ndt).single().map(|t| t.timestamp_millis())
    } else {
        let ndt = chrono::NaiveDateTime::parse_from_str(dl, "%Y-%m-%dT%H:%M:%S")
            .or_else(|_| chrono::NaiveDateTime::parse_from_str(dl, "%Y-%m-%dT%H:%M"))
            .ok()?;
        tz.from_local_datetime(&ndt).single().map(|t| t.timestamp_millis())
    }
}

fn is_due_for_reminder(t: &Value, now_ms_v: i64) -> bool {
    if t["done"].as_bool().unwrap_or(false) {
        return false;
    }
    if t["remindedAt"].as_i64().is_some() {
        return false;
    }
    let Some(dl) = t["deadline"].as_str() else { return false };
    if dl.is_empty() {
        return false;
    }
    let has_time = dl.len() > 10;
    if has_time && dl.get(11..16) != Some(DEFAULT_DL_TIME) {
        return dl_ts_ms(dl).map(|ts| now_ms_v >= ts - EARLY_WARN_MS).unwrap_or(false);
    }
    use chrono::TimeZone;
    let day = if has_time { &dl[..10] } else { dl };
    let Ok(d) = chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d") else {
        return false;
    };
    let Some(ndt) = d.and_hms_opt(9, 30, 0) else { return false };
    chrono::Local
        .from_local_datetime(&ndt)
        .single()
        .map(|t| now_ms_v >= t.timestamp_millis())
        .unwrap_or(false)
}

fn scan_reminders(app: &AppHandle) {
    let state: State<AppState> = app.state();
    let now = now_ms() as i64;
    let due: Vec<(String, String)> = {
        let mut tasks = state.tasks.lock().unwrap();
        let Some(items) = tasks.data["items"].as_array() else { return };
        let mut v: Vec<(String, String)> = Vec::new();
        for t in items {
            if is_due_for_reminder(t, now) {
                v.push((
                    t["text"].as_str().unwrap_or("").to_string(),
                    t["deadline"].as_str().unwrap_or("").to_string(),
                ));
            }
        }
        if !v.is_empty() {
            for t in tasks.data["items"].as_array_mut().unwrap().iter_mut() {
                if is_due_for_reminder(t, now) {
                    t["remindedAt"] = json!(now);
                }
            }
            tasks.save();
        }
        v
    };
    if due.is_empty() {
        return;
    }
    broadcast_tasks(app, &state.tasks.lock().unwrap());
    let upcoming = due.iter().any(|(_, dl)| {
        dl.len() > 10
            && dl.get(11..16) != Some(DEFAULT_DL_TIME)
            && dl_ts_ms(dl).map(|ts| now <= ts).unwrap_or(false)
    });
    let verb = if upcoming { "即将到期" } else { "已到期" };
    let title = if due.len() == 1 {
        format!("⏰ 任务{}：{}", verb, due[0].0.chars().take(20).collect::<String>())
    } else {
        format!("⏰ {} 个任务{}", due.len(), verb)
    };
    let mut body = due.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>().join("；");
    if body.chars().count() > 140 {
        body = body.chars().take(137).collect::<String>() + "…";
    }
    let _ = app.notification().builder().title(&title).body(&body).show();
    let bubble = if due.len() == 1 {
        format!("⏰ {}", due[0].0.chars().take(14).collect::<String>())
    } else {
        format!("⏰ {} 个任务到期", due.len())
    };
    notify_bubble(app, &bubble);
}

fn import_data(app: &AppHandle) {
    use tauri_plugin_dialog::DialogExt;
    let state: State<AppState> = app.state();
    let picked = app
        .dialog()
        .file()
        .add_filter("JSON 备份", &["json"])
        .blocking_pick_file();
    let Some(path) = picked else { return };
    let Ok(path) = path.into_path() else { return };
    let payload: Value = match fs::read_to_string(&path)
        .map_err(|e| e.to_string())
        .and_then(|s| serde_json::from_str(&s).map_err(|e| e.to_string()))
    {
        Ok(v) => v,
        Err(e) => {
            app.dialog()
                .message(format!("文件不是有效的 JSON：\n{}", e))
                .title("导入失败")
                .blocking_show();
            return;
        }
    };
    // 校验：tasks 必须含 items 数组；config 可选（兼容旧版备份，app 字段不校验）
    let ok_tasks = payload["tasks"]["items"].is_array();
    let ok_config = payload["config"].is_null() || payload["config"].is_object();
    if !ok_tasks || !ok_config {
        app.dialog()
            .message("备份文件格式不对：缺少 tasks.items 或 config 段。")
            .title("导入失败")
            .blocking_show();
        return;
    }
    // 应用内 ask 窗确认（预热后即时弹出，无原生消息框的转圈光标延迟）
    let text = "导入将覆盖当前全部任务和配置，确定继续？";
    let hint = format!(
        "备份时间：{} · 任务数：{}",
        payload["exportedAt"].as_str().unwrap_or("未知"),
        payload["tasks"]["items"].as_array().map(|a| a.len()).unwrap_or(0)
    );
    let confirmed = ask_confirm(app, text, &hint, "导入（覆盖）", "取消");
    if !confirmed {
        return;
    }
    // 合并式覆盖：先保留现有数据兜底字段，再整体盖掉；未知字段不丢
    let count = payload["tasks"]["items"].as_array().map(|a| a.len()).unwrap_or(0);
    {
        let mut tasks = state.tasks.lock().unwrap();
        merge_over(&mut tasks.data, payload["tasks"].clone());
        tasks.save();
    }
    if !payload["config"].is_null() {
        let mut config = state.config.lock().unwrap();
        merge_over(&mut config.data, payload["config"].clone());
        config.save();
    }
    // 清单/甘特立即刷新
    {
        let tasks = state.tasks.lock().unwrap();
        broadcast_tasks(app, &tasks);
    }
    notify_bubble(app, &format!("✅ 已从备份恢复 {} 条任务", count));
}

// 合并式覆盖（对应 zheye 的 { ...existing, ...incoming }）
fn merge_over(base: &mut Value, incoming: Value) {
    match (base.as_object_mut(), incoming.as_object()) {
        (Some(b), Some(i)) => {
            for (k, v) in i {
                b.insert(k.clone(), v.clone());
            }
        }
        _ => *base = incoming,
    }
}

// ---------------------------------------------------------------------------
// 停靠：吸附 / 弹出 / 解除 / 尺寸（对应 zheye 的 setPeek / applyDock / undockDock / setPetHeight）
// ---------------------------------------------------------------------------

// 悬停弹出/收回（加速球式）。返回是否执行了状态变更
fn set_peek(app: &AppHandle, on: bool) -> bool {
    let state: State<AppState> = app.state();
    let mut rt = state.dock_rt.lock().unwrap();
    if rt.drag.is_some() {
        return false; // 拖拽中不响应
    }
    let dock = {
        let config = state.config.lock().unwrap();
        parse_dock(&config.data["dock"])
    };
    let Some(dock) = dock else { return false };
    let mode = {
        let config = state.config.lock().unwrap();
        peek_mode(&config)
    };
    if on && mode == "pinned" {
        return false; // 固定收起模式：悬停/点击不弹出
    }
    if on == rt.peeked {
        return false;
    }
    // 冷却只保护"收回"：弹出是边沿触发（事件只在进入瞬间发一次），
    // 被冷却挡掉就永久丢失；收回是电平态，被挡可重试
    if !on && now_ms() < rt.cooldown_until {
        return false;
    }
    rt.peeked = on;
    if on {
        rt.cooldown_until = now_ms() + PEEK_COOLDOWN_MS;
    }
    let Some(w) = app.get_webview_window("widget") else { return false };
    let h_phys = widget_h(&state) * w.scale_factor().unwrap_or(1.0);
    let Some(m) = find_dock_monitor(app, &dock) else { return false };
    let geom = if on {
        dock_expanded_geom(&dock, h_phys, &m)
    } else {
        dock_geom(&dock, h_phys, &m)
    };
    drop(rt);
    set_window_geom(&w, geom);
    send_dock_state(app);
    true
}

// 切换停靠弹出模式（hover / pinned）；切到固定收起时若正处于弹出态立即收回
fn set_peek_mode(app: &AppHandle, mode: &str) {
    let state: State<AppState> = app.state();
    {
        let mut config = state.config.lock().unwrap();
        config.data["dockPeekMode"] = json!(if mode == "pinned" { "pinned" } else { "hover" });
        config.save();
    }
    if mode == "pinned" {
        let peeked = state.dock_rt.lock().unwrap().peeked;
        if peeked {
            set_peek(app, false);
        }
    }
    send_dock_state(app);
}

// 解除停靠（托盘/右键菜单兜底入口）
fn undock(app: &AppHandle) {
    let state: State<AppState> = app.state();
    let Some(w) = app.get_webview_window("widget") else { return };
    {
        let mut rt = state.dock_rt.lock().unwrap();
        rt.peeked = false;
        if let Some(d) = rt.drag.as_mut() {
            d.dock = None;
        }
    }
    let sf = w.scale_factor().unwrap_or(1.0);
    let h = widget_h(&state);
    let h_phys = h * sf;
    // 恢复到记忆位置；无记忆则放屏幕右下角
    let (x, y) = {
        let config = state.config.lock().unwrap();
        let p = &config.data["widgetPos"];
        match (p["x"].as_f64(), p["y"].as_f64()) {
            (Some(x), Some(y)) => (x * sf, y * sf),
            _ => {
                let (wax, way, waw, wah) = work_area_px(app.primary_monitor().ok().flatten());
                (wax + waw - h_phys - 32.0, way + wah - h_phys - 32.0)
            }
        }
    };
    set_window_geom(&w, (x, y, h_phys, h_phys));
    {
        let mut config = state.config.lock().unwrap();
        config.data["dock"] = Value::Null;
        config.data["widgetPos"] = json!({ "x": x / sf, "y": y / sf });
        config.save();
    }
    send_dock_state(app);
}

// 尺寸切换：停靠中按停靠几何重排；自由态底边不动、原地缩放（像站在原地长大/缩小）
fn set_widget_height(app: &AppHandle, h: f64) {
    let state: State<AppState> = app.state();
    let Some(w) = app.get_webview_window("widget") else { return };
    {
        let mut config = state.config.lock().unwrap();
        config.data["widgetHeight"] = json!(h);
        config.save();
    }
    // 拖拽中且有停靠 → 按拖拽停靠几何重排，并把新尺寸下的停靠写回配置
    let drag_dock: Option<DockInfo> = {
        let rt = state.dock_rt.lock().unwrap();
        rt.drag.as_ref().and_then(|d| d.dock.clone())
    };
    let dock = drag_dock.clone().or_else(|| {
        let config = state.config.lock().unwrap();
        parse_dock(&config.data["dock"])
    });
    if let Some(dock) = dock {
        {
            let mut rt = state.dock_rt.lock().unwrap();
            rt.peeked = false;
        }
        if let Some(m) = find_dock_monitor(app, &dock) {
            let geom = dock_geom(&dock, h * m.scale_factor(), &m);
            set_window_geom(&w, geom);
        }
        if drag_dock.is_some() {
            let mut config = state.config.lock().unwrap();
            config.data["dock"] = dock_to_json(&dock);
            config.save();
        }
        send_dock_state(app);
        return;
    }
    // 自由态：底边不动
    if let (Ok(b), Ok(s)) = (w.outer_position(), w.outer_size()) {
        let sf = w.scale_factor().unwrap_or(1.0);
        let h_phys = h * sf;
        let nx = b.x as f64 + (s.width as f64 - h_phys) / 2.0;
        let ny = b.y as f64 + (s.height as f64 - h_phys);
        set_window_geom(&w, (nx, ny, h_phys, h_phys));
        let mut config = state.config.lock().unwrap();
        config.data["widgetPos"] = json!({ "x": nx / sf, "y": ny / sf });
        config.save();
    }
    let memo_visible = app
        .get_webview_window("memo")
        .map(|m| m.is_visible().unwrap_or(false))
        .unwrap_or(false);
    if memo_visible {
        place_memo_near_widget(app);
    }
    send_dock_state(app);
}

// ---------------------------------------------------------------------------
// 拖拽（主进程 16ms 轮询光标——光标跑出窗口也跟手；停靠需顶边停留 500ms）
// 对应 zheye 的 onDragTick / startDragPoll
// ---------------------------------------------------------------------------

fn on_drag_tick(app: &AppHandle) {
    let state: State<AppState> = app.state();
    let Some(w) = app.get_webview_window("widget") else { return };
    let Ok(c) = app.cursor_position() else { return };
    let h = widget_h(&state);
    let now = now_ms();

    let mut rt = state.dock_rt.lock().unwrap();
    let Some(drag) = rt.drag.as_mut() else { return };

    // ---- 停靠中 ----
    if let Some(dock) = drag.dock.clone() {
        let Some(m) = find_dock_monitor(app, &dock) else { return };
        let wa = m.work_area();
        let sf = m.scale_factor();
        let h_phys = h * sf;
        // 拖离判定：光标离停靠边的距离相对拖拽起点的增量（抓在身子哪个位置都不影响）
        let cd = (wa.position.x + wa.size.width as i32) as f64 - c.x;
        let start_dist = *drag.dock_start_dist.get_or_insert(cd);
        if cd - start_dist > SNAP_PX * 3.0 * sf {
            // 向外拖 → 解除停靠；弹出态抓取的直接跟手，收起态抓取的以光标为中心恢复全身
            let was_peek = drag.peek_drag;
            drag.dock = None;
            rt.peeked = false;
            drop(rt);
            {
                let mut config = state.config.lock().unwrap();
                config.data["dock"] = Value::Null;
                config.save();
            }
            if !was_peek {
                let nx = (c.x - h_phys / 2.0).round();
                let ny = (c.y - h_phys * 0.25).round();
                let _ = w.set_size(tauri::PhysicalSize::new(h_phys.round() as u32, h_phys.round() as u32));
                let _ = w.set_position(tauri::PhysicalPosition::new(nx as i32, ny as i32));
                let mut rt = state.dock_rt.lock().unwrap();
                if let Some(d) = rt.drag.as_mut() {
                    d.off_x = c.x - nx;
                    d.off_y = c.y - ny;
                }
                drop(rt);
            }
            send_dock_state(app);
        } else {
            // 沿边缘滑动更新位置（弹出态拖拽保持全身尺寸跟手，不收回）。
            // 1) 位移 <3px 视为纯点击，不动窗口——否则点击瞬间窗口竖直跳到以光标为中心；
            // 2) 实际拖动时保留抓取点相对偏移（startAlong + 增量），抓哪儿哪儿跟手
            let moved = ((c.x - drag.start_x).powi(2) + (c.y - drag.start_y).powi(2)).sqrt();
            if moved > 3.0 * sf {
                if !drag.start_along.map(|v| v.is_finite()).unwrap_or(false) {
                    drag.start_along = Some(dock.along);
                }
                let new_dock = DockInfo {
                    along: drag.start_along.unwrap_or(dock.along) + (c.y - drag.start_y),
                    ..dock
                };
                drag.dock = Some(new_dock.clone());
                let peek_drag = drag.peek_drag;
                if peek_drag {
                    rt.cooldown_until = now + PEEK_COOLDOWN_MS;
                } else {
                    rt.peeked = false;
                }
                drop(rt);
                let geom = if peek_drag {
                    dock_expanded_geom(&new_dock, h_phys, &m)
                } else {
                    dock_geom(&new_dock, h_phys, &m)
                };
                set_window_geom(&w, geom);
                send_dock_state(app);
            }
        }
        return;
    }

    // ---- 未停靠自由移动 ----
    let x = c.x - drag.off_x;
    let y = c.y - drag.off_y;
    drop(rt);
    let _ = w.set_position(tauri::PhysicalPosition::new(x.round() as i32, y.round() as i32));

    // 顶到边且停留 DOCK_DWELL_MS 才吸附（跨屏路过/短暂停放都不触发）。
    // 按挂件窗口边缘判定（光标抓在身子中间时离边还有几十像素，按光标判永远吸不上）。
    // 只支持右停靠（收进右缘、露出左半身）；其他边缘不吸附
    if let (Ok(bp), Ok(bs)) = (w.outer_position(), w.outer_size()) {
        let center_x = bp.x as f64 + bs.width as f64 / 2.0;
        let center_y = bp.y as f64 + bs.height as f64 / 2.0;
        if let Ok(Some(m)) = app.monitor_from_point(center_x, center_y) {
            let wa = m.work_area();
            let sf = m.scale_factor();
            let d_right = (wa.position.x + wa.size.width as i32) as f64 - (bp.x as f64 + bs.width as f64);
            if d_right <= SNAP_PX * sf && is_outer_right_edge(app, &m) {
                let mut rt = state.dock_rt.lock().unwrap();
                if let Some(drag) = rt.drag.as_mut() {
                    let pending = drag.pending_since.get_or_insert(now);
                    if now - *pending >= DOCK_DWELL_MS {
                        // 锁定当前显示器，沿边滑动时不串屏
                        // along 用挂件窗口当前的垂直中心（原地收窄）：不能用光标 y——
                        // dock_geom 把 along 当作收起条中心，抓取点不在正中时收起条会
                        // 向上/向下跳半个身高差（抓上半截上跳、抓下半截下跳）
                        let dock = DockInfo {
                            side: "right".to_string(),
                            along: bp.y as f64 + bs.height as f64 / 2.0,
                            display_name: m.name().cloned().unwrap_or_default(),
                        };
                        drag.start_along = Some(dock.along); // 吸附基准：此后沿边滑动以吸附点为原点
                        // 滑动原点必须重置为吸附时刻的光标位置——滑动公式是
                        // start_along + (c.y - start_y)，若 start_y 还是整个拖拽开始时的值，
                        // 吸附后的下一个 tick moved 必然 >3px（已拖过半个屏幕），
                        // along 会叠加全程拖拽位移，收起条大幅跑偏（从下方拖就往上跳）
                        drag.start_x = c.x;
                        drag.start_y = c.y;
                        drag.dock = Some(dock.clone());
                        rt.peeked = false;
                        drop(rt);
                        let geom = dock_geom(&dock, h * sf, &m);
                        set_window_geom(&w, geom);
                        send_dock_state(app);
                        return;
                    }
                }
            } else {
                let mut rt = state.dock_rt.lock().unwrap();
                if let Some(drag) = rt.drag.as_mut() {
                    drag.pending_since = None;
                }
            }
        }
    }

    // 拖拽时清单窗跟随挂件
    let memo_visible = app
        .get_webview_window("memo")
        .map(|m| m.is_visible().unwrap_or(false))
        .unwrap_or(false);
    if memo_visible {
        place_memo_near_widget(app);
    }
}

fn start_drag_poll(app: AppHandle) {
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_millis(16));
        {
            let state: State<AppState> = app.state();
            let active = state.dock_rt.lock().unwrap().drag.is_some();
            if !active {
                break;
            }
        }
        on_drag_tick(&app);
    });
}

// 拖拽收尾：保存停靠或位置（对应 zheye 的 widget:drag-end）
fn finalize_drag(app: &AppHandle) {
    let state: State<AppState> = app.state();
    let mut rt = state.dock_rt.lock().unwrap();
    let Some(drag) = rt.drag.take() else { return };
    let w = match app.get_webview_window("widget") {
        Some(w) => w,
        None => return,
    };
    if let Some(dock) = drag.dock {
        if dock.along.is_finite() {
            drop(rt);
            let mut config = state.config.lock().unwrap();
            config.data["dock"] = dock_to_json(&dock);
            config.save();
        } else {
            // along 非法：按未停靠收尾——窗口拉回屏内、清停靠，并同步状态
            rt.peeked = false;
            drop(rt);
            let mut config = state.config.lock().unwrap();
            config.data["dock"] = Value::Null;
            if let (Ok(bp), Ok(bs)) = (w.outer_position(), w.outer_size()) {
                let (wax, way, waw, wah) = work_area_px(w.current_monitor().ok().flatten());
                let nx = (bp.x as f64).clamp(wax, wax + waw - bs.width as f64);
                let ny = (bp.y as f64).clamp(way, way + wah - bs.height as f64);
                set_window_geom(&w, (nx, ny, bs.width as f64, bs.height as f64));
                let sf = w.scale_factor().unwrap_or(1.0);
                config.data["widgetPos"] = json!({ "x": nx / sf, "y": ny / sf });
            }
            config.save();
        }
    } else {
        rt.peeked = false;
        drop(rt);
        let mut config = state.config.lock().unwrap();
        config.data["dock"] = Value::Null;
        if let Ok(p) = w.outer_position() {
            let sf = w.scale_factor().unwrap_or(1.0);
            config.data["widgetPos"] = json!({ "x": p.x as f64 / sf, "y": p.y as f64 / sf });
        }
        config.save();
    }
    send_dock_state(app); // 拖拽结束统一同步一次，任何分支都不允许留状态差
}

// 启动时恢复挂件位置（对应 zheye 的 placePetInitially）
fn place_widget_initially(app: &AppHandle) {
    let state: State<AppState> = app.state();
    let Some(w) = app.get_webview_window("widget") else { return };
    let h = widget_h(&state);
    let dock = {
        let config = state.config.lock().unwrap();
        parse_dock(&config.data["dock"])
    };
    // 有停靠记忆且是右停靠 → 直接恢复收起姿态。
    // along 脏数据或停靠边不是真实外缘（如两屏交界）→ 清除停靠走自由位置兜底
    if let Some(dock) = dock {
        if dock.side == "right" {
            if let Some(m) = find_dock_monitor(app, &dock) {
                if dock.along.is_finite() && is_outer_right_edge(app, &m) {
                    set_window_geom(&w, dock_geom(&dock, h * m.scale_factor(), &m));
                    return;
                }
            }
        }
        let mut config = state.config.lock().unwrap();
        config.data["dock"] = Value::Null;
        config.save();
    }
    let pos = {
        let config = state.config.lock().unwrap();
        let p = &config.data["widgetPos"];
        match (p["x"].as_f64(), p["y"].as_f64()) {
            (Some(x), Some(y)) => Some((x, y)),
            _ => None,
        }
    };
    if let Some((x, y)) = pos {
        let _ = w.set_position(tauri::LogicalPosition::new(x, y));
    } else {
        let (wax, way, waw, wah) = work_area_px(app.primary_monitor().ok().flatten());
        let sf = w.scale_factor().unwrap_or(1.0);
        let _ = w.set_position(tauri::LogicalPosition::new(
            (wax + waw) / sf - h - 32.0,
            (way + wah) / sf - h - 32.0,
        ));
    }
}

// ---------------------------------------------------------------------------
// 任务命令（语义与 zheye main.js 的 ipcMain.handle 完全对齐）
// ---------------------------------------------------------------------------

fn broadcast_tasks(app: &AppHandle, tasks: &Store) {
    let payload = json!({ "tasks": tasks.data["items"] });
    let _ = app.emit("memo:state", payload);
}

#[tauri::command]
fn memo_get_state(state: State<'_, AppState>) -> Value {
    let tasks = state.tasks.lock().unwrap();
    json!({ "tasks": tasks.data["items"] })
}

#[tauri::command]
fn memo_add_task(app: AppHandle, state: State<'_, AppState>, payload: Value) -> Value {
    let text = payload["text"]
        .as_str()
        .unwrap_or("")
        .trim()
        .chars()
        .take(500)
        .collect::<String>();
    if text.is_empty() {
        return Value::Null;
    }
    let t = json!({
        "id": uid(),
        "text": text,
        "start": payload["start"].as_str().unwrap_or(""),
        "deadline": payload["deadline"].as_str().unwrap_or(""),
        "desc": payload["desc"].as_str().unwrap_or("").chars().take(2000).collect::<String>(),
        "done": false,
        "createdAt": now_ms(),
        "finishedAt": Value::Null,
        "remindedAt": Value::Null,
    });
    let mut tasks = state.tasks.lock().unwrap();
    if let Some(items) = tasks.data["items"].as_array_mut() {
        items.insert(0, t.clone());
    }
    tasks.save();
    broadcast_tasks(&app, &tasks);
    t
}

#[tauri::command]
fn memo_toggle_done(app: AppHandle, state: State<'_, AppState>, id: String) -> Value {
    let mut tasks = state.tasks.lock().unwrap();
    if let Some(items) = tasks.data["items"].as_array_mut() {
        for t in items {
            if t["id"].as_str() == Some(id.as_str()) {
                let done = !t["done"].as_bool().unwrap_or(false);
                t["done"] = json!(done);
                t["finishedAt"] = if done { json!(now_ms()) } else { Value::Null };
                let ret = t.clone();
                tasks.save();
                broadcast_tasks(&app, &tasks);
                return ret;
            }
        }
    }
    Value::Null
}

#[tauri::command]
fn memo_update_task(app: AppHandle, state: State<'_, AppState>, payload: Value) -> Value {
    let mut tasks = state.tasks.lock().unwrap();
    if let Some(items) = tasks.data["items"].as_array_mut() {
        let id = payload["id"].as_str().unwrap_or("").to_string();
        for t in items {
            if t["id"].as_str() == Some(id.as_str()) {
                if let Some(s) = payload["text"].as_str() {
                    let s = s.trim().chars().take(500).collect::<String>();
                    if !s.is_empty() {
                        t["text"] = json!(s);
                    }
                }
                if !payload["start"].is_null() {
                    t["start"] = json!(payload["start"].as_str().unwrap_or(""));
                }
                if !payload["deadline"].is_null() {
                    t["deadline"] = json!(payload["deadline"].as_str().unwrap_or(""));
                }
                if !payload["desc"].is_null() {
                    t["desc"] = json!(payload["desc"]
                        .as_str()
                        .unwrap_or("")
                        .chars()
                        .take(2000)
                        .collect::<String>());
                }
                let ret = t.clone();
                tasks.save();
                broadcast_tasks(&app, &tasks);
                return ret;
            }
        }
    }
    Value::Null
}

#[tauri::command]
fn memo_delete_task(app: AppHandle, state: State<'_, AppState>, id: String) -> bool {
    let mut tasks = state.tasks.lock().unwrap();
    if let Some(items) = tasks.data["items"].as_array_mut() {
        items.retain(|x| x["id"].as_str() != Some(id.as_str()));
        tasks.save();
        broadcast_tasks(&app, &tasks);
        return true;
    }
    false
}

// ---------------------------------------------------------------------------
// 置顶开关（图钉）
// ---------------------------------------------------------------------------

#[tauri::command]
fn win_get_pinned(state: State<'_, AppState>, which: String) -> bool {
    let config = state.config.lock().unwrap();
    let key = if which == "gantt" { "ganttPinned" } else { "memoPinned" };
    config.data[key].as_bool().unwrap_or(true)
}

#[tauri::command]
async fn win_set_pinned(
    app: AppHandle,
    state: State<'_, AppState>,
    which: String,
    pinned: bool,
) -> Result<bool, String> {
    let label = if which == "gantt" { "gantt" } else { "memo" };
    if let Some(w) = app.get_webview_window(label) {
        let _ = w.set_always_on_top(pinned);
    }
    let mut config = state.config.lock().unwrap();
    let key = if which == "gantt" { "ganttPinned" } else { "memoPinned" };
    config.data[key] = json!(pinned);
    config.save();
    Ok(true)
}

// ---------------------------------------------------------------------------
// 命令层：窗口操作（全部 async，避免占用主线程）
// ---------------------------------------------------------------------------

#[tauri::command]
async fn memo_hide(app: AppHandle) -> Result<(), String> {
    set_memo_visible(&app, false);
    Ok(())
}

#[tauri::command]
async fn widget_toggle_memo(app: AppHandle) -> Result<(), String> {
    toggle_memo(&app);
    Ok(())
}

#[tauri::command]
async fn gantt_toggle(app: AppHandle) -> Result<(), String> {
    toggle_gantt(&app);
    Ok(())
}

// 挂件右键菜单（含尺寸切换 / 停靠弹出模式 / 解除停靠；动作在全局 on_menu_event 处理）
#[tauri::command]
async fn widget_menu(app: AppHandle) -> Result<(), String> {
    let state: State<AppState> = app.state();
    let win = match app.get_webview_window("widget") {
        Some(w) => w,
        None => return Ok(()),
    };
    let (cur_h, docked, mode) = {
        let config = state.config.lock().unwrap();
        (
            config.data["widgetHeight"].as_f64().unwrap_or(100.0),
            !config.data["dock"].is_null(),
            peek_mode(&config),
        )
    };

    let open_memo = MenuItem::with_id(&app, "ctx-open-memo", "打开清单", true, None::<&str>).unwrap();
    let open_gantt = MenuItem::with_id(&app, "ctx-open-gantt", "甘特图", true, None::<&str>).unwrap();

    // 开机启动（checkbox）
    let autostart_item = CheckMenuItem::with_id(
        &app, "ctx-autostart", "开机启动", true, get_autostart(&app), None::<&str>,
    )
    .unwrap();

    // 尺寸子菜单（对应 zheye 的 manifest.sizes 档位）
    let mut size_items = Vec::new();
    for (label, h) in WIDGET_SIZES.iter() {
        size_items.push(
            CheckMenuItem::with_id(
                &app,
                format!("ctx-size-{}", *h as i32),
                format!("{}（{}px）", label, *h as i32),
                true,
                (cur_h - *h).abs() < 0.5,
                None::<&str>,
            )
            .unwrap(),
        );
    }
    let size_refs: Vec<&dyn tauri::menu::IsMenuItem<_>> =
        size_items.iter().map(|i| i as &dyn tauri::menu::IsMenuItem<_>).collect();
    let size_sub = Submenu::with_id_and_items(&app, "ctx-size", "尺寸", true, &size_refs).unwrap();

    // 停靠弹出模式子菜单（悬停弹出 / 固定收起）
    let peek_hover = CheckMenuItem::with_id(
        &app, "ctx-peek-hover", "悬停弹出", true, mode == "hover", None::<&str>,
    )
    .unwrap();
    let peek_pinned = CheckMenuItem::with_id(
        &app, "ctx-peek-pinned", "固定收起", true, mode == "pinned", None::<&str>,
    )
    .unwrap();
    let peek_sub = Submenu::with_id_and_items(
        &app, "ctx-peek", "停靠弹出", true, &[&peek_hover, &peek_pinned],
    )
    .unwrap();

    // 动态收集菜单项（解除停靠仅在停靠中显示——菜单每次重建，条件加入即可）
    let undock_item = MenuItem::with_id(&app, "ctx-undock", "解除停靠", true, None::<&str>).unwrap();
    let export_item = MenuItem::with_id(&app, "ctx-export", "导出数据", true, None::<&str>).unwrap();
    let import_item = MenuItem::with_id(&app, "ctx-import", "导入数据", true, None::<&str>).unwrap();
    let cur_dir = data_current_dir(&app);
    let loc_info = MenuItem::with_id(
        &app,
        "ctx-data-loc",
        format!("存储位置：{}", short_path(&cur_dir.to_string_lossy())),
        false,
        None::<&str>,
    )
    .unwrap();
    let change_loc = MenuItem::with_id(&app, "ctx-change-loc", "更改存储位置...", true, None::<&str>).unwrap();
    let reset_loc = MenuItem::with_id(&app, "ctx-reset-loc", "恢复默认位置", true, None::<&str>).unwrap();
    let loc_sep = PredefinedMenuItem::separator(&app).unwrap();
    let backup_sub = if data_is_custom(&app) {
        Submenu::with_id_and_items(
            &app,
            "ctx-backup",
            "数据备份",
            true,
            &[&export_item, &import_item, &loc_sep, &loc_info, &change_loc, &reset_loc],
        )
        .unwrap()
    } else {
        Submenu::with_id_and_items(
            &app,
            "ctx-backup",
            "数据备份",
            true,
            &[&export_item, &import_item, &loc_sep, &loc_info, &change_loc],
        )
        .unwrap()
    };
    let sep1 = PredefinedMenuItem::separator(&app).unwrap();
    let sep2 = PredefinedMenuItem::separator(&app).unwrap();
    let quit = MenuItem::with_id(&app, "ctx-quit", "退出折小页", true, None::<&str>).unwrap();

    let menu = if docked {
        Menu::with_items(
            &app,
            &[
                &autostart_item,
                &open_memo,
                &open_gantt,
                &undock_item,
                &peek_sub,
                &size_sub,
                &backup_sub,
                &sep1,
                &quit,
            ],
        )
        .unwrap()
    } else {
        Menu::with_items(
            &app,
            &[
                &autostart_item,
                &open_memo,
                &open_gantt,
                &peek_sub,
                &size_sub,
                &backup_sub,
                &sep2,
                &quit,
            ],
        )
        .unwrap()
    };
    let _ = menu.popup(win.as_ref().window());
    Ok(())
}

// 悬停弹出：页面 mouseenter/mouseleave 触发（看门狗兜底）
#[tauri::command]
async fn widget_peek(app: AppHandle, on: bool) -> Result<(), String> {
    set_peek(&app, on);
    Ok(())
}

// 挂件首帧亮出（只生效一次）：页面加载完成、停靠状态已下发后才显示。
// 开机自启时窗口若创建即可见，WebView2 会先画一帧"CSS 还没到"的原始 HTML
// （白底 + 布兜底字 + 贴图撑出的滚动条），这一帧会一直定格在屏幕上。
fn reveal_widget(app: &AppHandle) {
    let state: State<AppState> = app.state();
    if state.widget_shown.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(w) = app.get_webview_window("widget") {
        let _ = w.show();
    }
}

// 页面加载完成后主动拉取当前停靠状态（onDockState 注册后立即调用）
#[tauri::command]
async fn widget_ready(app: AppHandle) -> Result<(), String> {
    send_dock_state(&app);
    // 样式类/贴图尺寸靠事件异步落地，等一帧再显示，避免露出未套 .docked 的过渡帧
    let h = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(80));
        reveal_widget(&h);
    });
    Ok(())
}

// 拖拽开始：记录状态并启动 16ms 轮询（对应 zheye 的 widget:drag-start）
#[tauri::command]
async fn widget_drag_start(app: AppHandle) -> Result<(), String> {
    let state: State<AppState> = app.state();
    let Some(w) = app.get_webview_window("widget") else { return Ok(()) };
    let Ok(c) = app.cursor_position() else { return Ok(()) };
    let (bx, by) = match w.outer_position() {
        Ok(p) => (p.x as f64, p.y as f64),
        Err(_) => (0.0, 0.0),
    };
    let dock_cfg: Option<DockInfo> = {
        let config = state.config.lock().unwrap();
        parse_dock(&config.data["dock"])
    };
    let mut rt = state.dock_rt.lock().unwrap();
    let peek_drag = rt.peeked && dock_cfg.is_some(); // 弹出态按下：沿边滑动保持全身
    rt.drag = Some(DragState {
        off_x: c.x - bx,
        off_y: c.y - by,
        start_x: c.x,
        start_y: c.y,
        dock: dock_cfg.clone(),
        peek_drag,
        pending_since: None,
        dock_start_dist: None,
        start_along: dock_cfg.as_ref().map(|d| d.along),
    });
    drop(rt);
    start_drag_poll(app.clone());
    Ok(())
}

// 拖拽结束：保存停靠或位置（对应 zheye 的 widget:drag-end）
#[tauri::command]
async fn widget_drag_end(app: AppHandle) -> Result<(), String> {
    finalize_drag(&app);
    Ok(())
}

// ---------------------------------------------------------------------------
// 窗口创建
// ---------------------------------------------------------------------------

fn create_memo_window(app: &AppHandle) -> tauri::Result<()> {
    let state: State<AppState> = app.state();
    let (pinned, width, height) = {
        let config = state.config.lock().unwrap();
        (
            config.data["memoPinned"].as_bool().unwrap_or(true),
            config.data["memoSize"]["width"].as_f64().unwrap_or(360.0),
            config.data["memoSize"]["height"].as_f64().unwrap_or(520.0),
        )
    };
    WebviewWindowBuilder::new(app, "memo", WebviewUrl::App("memo.html".into()))
        .title("任务清单 · 折小页")
        .inner_size(width, height)
        .decorations(false)
        .visible(false)
        .resizable(true)
        .maximizable(false)
        .always_on_top(pinned)
        .build()?;
    Ok(())
}

fn create_widget_window(app: &AppHandle) -> tauri::Result<()> {
    let state: State<AppState> = app.state();
    let h = {
        let config = state.config.lock().unwrap();
        config.data["widgetHeight"].as_f64().unwrap_or(100.0)
    };
    let builder =
        WebviewWindowBuilder::new(app, "widget", WebviewUrl::App("widget.html".into()))
            .title("折小页")
            .inner_size(h, h)
            .transparent(true)
            .decorations(false)
            .shadow(false)
            .resizable(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .maximizable(false)
            .minimizable(false)
            // 启动即隐藏，等 widget_ready（CSS/JS/停靠态就绪）再亮出：
            // 否则会定格一帧未套样式的白底（开机自启、登录瞬间尤其明显）
            //
            // 注意：这里不要再加 additional_browser_args。它会让该 webview 用一套
            // 独立的 WebView2 环境参数，而清单/甘特/ask 窗用的是默认参数——同一
            // user-data 目录下参数不一致时，后建的窗口会创建失败（表现为点了没反应、
            // 窗口根本没建出来，且错误被 `let _ =` 吞掉）
            .visible(false);
    builder.build()?;
    place_widget_initially(app);
    Ok(())
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

fn main() {
    let defaults_tasks = json!({ "items": [] });
    let defaults_config = json!({
        "widgetHeight": 100,
        "widgetPos": null,
        "memoSize": { "width": 360, "height": 520 },
        "ganttSize": { "width": 1000, "height": 640 },
        "ganttPos": null,
        "expanded": false,
        "memoPinned": true,
        "ganttPinned": true,
        "dock": null,
        "dockPeekMode": "hover",
        "firstRunDone": false
    });

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            // 重复启动：已有实例把清单带到前台（对应 zheye 的 requestSingleInstanceLock）
            toggle_memo(app);
        }))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .setup(move |app| {
            let dir: PathBuf = app.path().app_data_dir().unwrap_or_else(|_| {
                PathBuf::from(std::env::var("APPDATA").unwrap_or_default()).join("zhexiaoye")
            });
            let _ = fs::create_dir_all(&dir);

            let tasks = Store::load(&dir, "tasks.json", defaults_tasks);
            let config = Store::load(&dir, "config.json", defaults_config);
            // 首次启动：tasks.json 不存在 → 预置示例任务（对齐 zheye）
            let tasks = if !dir.join("tasks.json").exists() {
                let t = Store { path: tasks.path, data: preset_tasks() };
                t.save();
                t
            } else {
                tasks
            };
            app.manage(AppState {
                tasks: Mutex::new(tasks),
                config: Mutex::new(config),
                dock_rt: Mutex::new(DockRuntime {
                    drag: None,
                    peeked: false,
                    cooldown_until: 0,
                }),
                ask: Mutex::new(None),
                gantt_born: Mutex::new(0),
                widget_shown: AtomicBool::new(false),
            });

            create_widget_window(app.handle())?;

            // 启动兜底：挂件窗口初始隐藏，靠页面 widget_ready 亮出。若登录瞬间资源加载
            // 失败（拿到 HTML 却没拿到 CSS/JS），5s 后重载一次；再等最多 6s，期间就绪就由
            // widget_ready 正常亮出，始终不就绪也强制显示——宁可样式不对也不能让挂件"隐身"
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(5000));
                if handle.state::<AppState>().widget_shown.load(Ordering::SeqCst) {
                    return;
                }
                if let Some(w) = handle.get_webview_window("widget") {
                    let _ = w.eval("location.reload()");
                }
                for _ in 0..12 {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    if handle.state::<AppState>().widget_shown.load(Ordering::SeqCst) {
                        return;
                    }
                }
                reveal_widget(&handle);
            });

            // 托盘：显示清单 / 导出导入 / 解除停靠（停靠时兜底）/ 退出（事件统一走全局 on_menu_event）
            let show = MenuItem::with_id(app, "show-memo", "显示清单", true, None::<&str>)?;
            let export_item = MenuItem::with_id(app, "ctx-export", "导出数据", true, None::<&str>)?;
            let import_item = MenuItem::with_id(app, "ctx-import", "导入数据", true, None::<&str>)?;
            let undock_item = MenuItem::with_id(app, "ctx-undock", "解除停靠", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &export_item, &import_item, &undock_item, &quit])?;
            let mut tray = TrayIconBuilder::with_id("main")
                .tooltip("折小页")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_tray_icon_event(|tray, event| {
                    // zheye 同款：左键单击切换清单，右键才弹菜单
                    if let tauri::tray::TrayIconEvent::Click {
                        button: tauri::tray::MouseButton::Left,
                        button_state: tauri::tray::MouseButtonState::Up,
                        ..
                    } = event
                    {
                        toggle_memo(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;

            // 系统通知点击 → 打开清单（对应 zheye 的 n.on('click')）
            let h3 = app.handle().clone();
            let _ = app.notification().on_action(move |res| {
                if res.action_id() == "tap" {
                    toggle_memo(&h3);
                }
            });

            // 到期提醒扫描：每 30 秒
            let h4 = app.handle().clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(30));
                scan_reminders(&h4);
            });

            // 弹出态看门狗：原生菜单/拖拽等场景渲染层收不到 mouseleave，光标离开后
            // 窗口会卡在弹出态。主进程每 120ms 检查光标是否还在窗口内，不在就强制收回
            // （prevInside 与停靠/拖拽状态无关地持续更新，否则停靠完成时会误判一次"进入"）
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let mut prev_inside: Option<bool> = None;
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(120));
                    let state = handle.state::<AppState>();
                    let Some(w) = handle.get_webview_window("widget") else {
                        prev_inside = None;
                        continue;
                    };
                    let (Ok(c), Ok(bp), Ok(bs)) =
                        (handle.cursor_position(), w.outer_position(), w.outer_size())
                    else {
                        continue;
                    };
                    let inside = c.x >= bp.x as f64 - 2.0
                        && c.x < bp.x as f64 + bs.width as f64 + 2.0
                        && c.y >= bp.y as f64 - 2.0
                        && c.y < bp.y as f64 + bs.height as f64 + 2.0;
                    let entered = prev_inside == Some(false) && inside; // 离开→进入
                    let left = prev_inside == Some(true) && !inside; // 进入→离开
                    prev_inside = Some(inside);
                    let docked = !state.config.lock().unwrap().data["dock"].is_null();
                    let dragging = state.dock_rt.lock().unwrap().drag.is_some();
                    if !docked || dragging {
                        continue;
                    }
                    let mode = {
                        let config = state.config.lock().unwrap();
                        peek_mode(&config)
                    };
                    let peeked = state.dock_rt.lock().unwrap().peeked;
                    if !peeked && entered && mode == "hover" {
                        set_peek(&handle, true); // 悬停弹出：主进程检测，不依赖渲染层事件
                    } else if peeked && left {
                        set_peek(&handle, false); // 移开收回（冷却期内可能被挡，下个 tick 自动重试）
                    }
                }
            });

            // 预热清单窗：1.5s 后台提前创建并加载（保持隐藏），首次点击零延迟直接显示
            // 预热 ask 确认窗：同上，导入确认时即时弹出（原生消息框会有转圈光标延迟）
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(1500));
                if handle.get_webview_window("memo").is_none() {
                    let _ = create_memo_window(&handle);
                }
                std::thread::sleep(std::time::Duration::from_millis(150));
                if handle.get_webview_window("ask").is_none() {
                    let _ = create_ask_window(&handle);
                }
            });
            Ok(())
        })
            .on_menu_event(|app, event| {
                let id = event.id.as_ref().to_string();
                if id == "quit" || id == "ctx-quit" {
                    app.exit(0);
                    return;
                }
                // 菜单回调运行在 TrackPopupMenu 模态循环内，同步调用窗口 API
                // （set_size / set_position / show 等）会与 WebView2 死锁——Windows 上
                // 的已知问题（Tauri 文档明确警告 set_size "deadlocks when used in a
                // synchronous command or event handlers"，tauri#3110）。统一转后台
                // 线程执行，阻塞式对话框（导入）也一并隔离在外
                let h = app.clone();
                std::thread::spawn(move || match id.as_str() {
                    "show-memo" | "ctx-open-memo" => toggle_memo(&h),
                    "ctx-open-gantt" => toggle_gantt(&h),
                    "ctx-peek-hover" => set_peek_mode(&h, "hover"),
                    "ctx-peek-pinned" => set_peek_mode(&h, "pinned"),
                    "ctx-undock" => undock(&h),
                    // checkbox 点击后系统已翻转视觉态，读实际状态取反写回
                    "ctx-autostart" => set_autostart(&h, !get_autostart(&h)),
                    "ctx-export" => export_data(&h),
                    "ctx-import" => import_data(&h),
                    "ctx-change-loc" => change_data_location(&h),
                    "ctx-reset-loc" => reset_data_location_flow(&h),
                    _ => {
                        if let Some(size) = id
                            .strip_prefix("ctx-size-")
                            .and_then(|s| s.parse::<f64>().ok())
                        {
                            set_widget_height(&h, size);
                        }
                    }
                });
            })
        .invoke_handler(tauri::generate_handler![
            memo_get_state,
            memo_add_task,
            memo_toggle_done,
            memo_update_task,
            memo_delete_task,
            win_get_pinned,
            win_set_pinned,
            memo_hide,
            widget_toggle_memo,
            widget_menu,
            widget_peek,
            widget_ready,
            widget_drag_start,
            widget_drag_end,
            gantt_toggle,
            gantt_ready,
            ask_answer,
            ask_ready
        ])
        .run(tauri::generate_context!())
        .expect("error while running zhexiaoye");
}
