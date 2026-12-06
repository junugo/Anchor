//! 自研 Win32 托盘：图标、动态菜单、气泡通知（Shell_NotifyIconW 全家桶）
//!
//! 为什么不用 tray-icon crate：它不暴露气泡通知（NIF_INFO）能力，
//! 自研可同时掌控图标/菜单/气泡，零额外依赖。
//!
//! 结构：隐藏消息窗口（与 Slint 事件循环同在主线程，由其消息泵顺带 Dispatch）
//! - 左键 → TrayCommand::LeftClick
//! - 右键 → WndProc 内直接构建并弹出菜单（TPM_RETURNCMD），选中项转为命令
//! 命令通过 thread_local 回调直接派发（wnd_proc 本就跑在主线程）

use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, GetDC, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_NOSOUND, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, GetCursorPos, RegisterClassExW, SetForegroundWindow,
    TrackPopupMenu, CW_USEDEFAULT, ENDSESSION_CLOSEAPP, HMENU, ICONINFO, MF_GRAYED, MF_SEPARATOR,
    MF_STRING, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_ENDSESSION,
    WM_LBUTTONUP, WM_QUERYENDSESSION, WM_RBUTTONUP, WNDCLASSEXW, WS_EX_TOOLWINDOW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;

use crate::shared::{SharedState, SunsetPhase, UpdateStatus};

const WM_TRAYICON: u32 = WM_APP + 1;
const TRAY_UID: u32 = 1;

const ID_SETTINGS: usize = 1003;
const ID_QUIT: usize = 1004;
const ID_INTENT: usize = 1005;
const ID_UPDATE: usize = 1006;
const ID_UPDATE_FAILED: usize = 1007;

// 气球通知被点击（Shell_NotifyIconW 回调 lparam 低位）
const NIN_BALLOONUSERACTION: u32 = 0x0405;

const WND_CLASS: PCWSTR = w!("AnchorTrayMsgWnd");

static TRAY_STATE: OnceLock<Arc<RwLock<SharedState>>> = OnceLock::new();
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    static CMD_HANDLER: RefCell<Option<Rc<dyn Fn(TrayCommand)>>> = const { RefCell::new(None) };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    OpenSettings,
    Quit,
    /// 重开睡前意图弹窗（托盘菜单 / 气球点击）
    ReopenIntent,
    /// 点击托盘菜单「发现新版本 · 点击更新」：执行自替换更新
    ApplyUpdate,
    /// 更新失败：打开 GitHub releases 页手动下载
    OpenReleases,
}

/// 注册命令处理器（主线程调用；wnd_proc 跑在主线程，直接同步派发）
pub fn set_command_handler(handler: Rc<dyn Fn(TrayCommand)>) {
    CMD_HANDLER.with(|c| *c.borrow_mut() = Some(handler));
}

pub struct Tray {
    hwnd: HWND,
    icon: windows::Win32::UI::WindowsAndMessaging::HICON,
    phase: SunsetPhase,
    user_state: Option<String>,
    /// 是否与服务器保持有效连接（WS 已认证）。false 时图标整体灰化、不画状态点
    online: bool,
    /// 配置类故障（未配对 / 配对失效 / 密钥错误）：灰底右上角画红色感叹号。
    /// 与「断网」区分——断网用户无需操作，画红标会误导他去翻设置
    config_fault: bool,
}

/// 在主线程初始化托盘。
pub fn init(shared: Arc<RwLock<SharedState>>) -> windows::core::Result<Tray> {
    let _ = TRAY_STATE.set(shared);

    unsafe {
        let hinstance = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: WND_CLASS,
            ..Default::default()
        };
        let atom = RegisterClassExW(&wc);
        if atom == 0 {
            log::error!("注册托盘消息窗口类失败");
        }

        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            WND_CLASS,
            w!("AnchorTray"),
            Default::default(),
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            None,
            None,
            Some(hinstance.into()),
            None,
        )?;

        // 初始态未连接：图标直接以灰化态创建，与 online=false 的字段保持一致。
        // 否则 set_status(false, false) 会因「无变化」跳过重绘，留下彩色图标与状态不符
        let icon = gen_hicon(phase_color(SunsetPhase::Off), None, true, false);
        add_icon(hwnd, icon, "Anchor")?;
        TRAY_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
        log::info!("托盘已创建");

        Ok(Tray {
            hwnd,
            icon,
            phase: SunsetPhase::Off,
            user_state: None,
            online: false,
            config_fault: false,
        })
    }
}

impl Tray {
    /// 阶段变化时更新图标
    pub fn set_phase(&mut self, phase: SunsetPhase) {
        if phase == self.phase {
            return;
        }
        self.phase = phase;
        self.refresh_icon();
    }

    /// 用户状态变化时更新图标（右上角状态色点）
    pub fn set_state(&mut self, user_state: Option<&str>) {
        let next = user_state.map(|s| s.to_owned());
        if next == self.user_state {
            return;
        }
        self.user_state = next;
        self.refresh_icon();
    }

    /// 连接/配置故障态变化时更新图标（决定灰化与红色感叹号）
    pub fn set_status(&mut self, online: bool, config_fault: bool) {
        if online == self.online && config_fault == self.config_fault {
            return;
        }
        self.online = online;
        self.config_fault = config_fault;
        self.refresh_icon();
    }

    /// 按当前相位 + 状态 + 连接态重绘图标
    fn refresh_icon(&mut self) {
        unsafe {
            let new_icon = gen_hicon(
                phase_color(self.phase),
                // 未连接时服务器不下发状态，状态点无从画起（避免灰底配彩点的假信息）
                if self.online {
                    state_color(self.user_state.as_deref())
                } else {
                    None
                },
                !self.online,
                self.config_fault,
            );
            let mut nid = base_nid(self.hwnd);
            nid.uFlags = NIF_ICON;
            nid.hIcon = new_icon;
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
            let old = std::mem::replace(&mut self.icon, new_icon);
            let _ = DestroyIcon(old);
        }
    }

    pub fn set_tooltip(&self, text: &str) {
        unsafe {
            let mut nid = base_nid(self.hwnd);
            nid.uFlags = NIF_TIP;
            write_wide(&mut nid.szTip, text);
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    /// 气泡通知（Win10 自动转为 Toast）
    pub fn balloon(&self, title: &str, body: &str, silent: bool) {
        unsafe {
            let mut nid = base_nid(self.hwnd);
            nid.uFlags = NIF_INFO;
            write_wide(&mut nid.szInfoTitle, title);
            write_wide(&mut nid.szInfo, body);
            nid.dwInfoFlags = if silent { NIIF_NOSOUND } else { Default::default() };
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }
}

/// 退出时移除托盘图标
pub fn remove_icon() {
    let hwnd = HWND(TRAY_HWND.load(Ordering::Relaxed) as *mut c_void);
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let nid = base_nid(hwnd);
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

/// 消费 SharedState 里积压的通知
pub fn drain_notifications(tray: &Tray, shared: &mut SharedState, enabled: bool) {
    if shared.pending_notifications.is_empty() {
        return;
    }
    if !enabled {
        shared.pending_notifications.clear();
        return;
    }
    for n in shared.pending_notifications.drain(..) {
        tray.balloon(&n.title, &n.body, n.silent);
    }
}

fn base_nid(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        uCallbackMessage: WM_TRAYICON,
        ..Default::default()
    }
}

fn add_icon(hwnd: HWND, icon: windows::Win32::UI::WindowsAndMessaging::HICON, tip: &str) -> windows::core::Result<()> {
    let mut nid = base_nid(hwnd);
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.hIcon = icon;
    write_wide(&mut nid.szTip, tip);
    unsafe {
        Shell_NotifyIconW(NIM_ADD, &nid).ok()?;
    }
    Ok(())
}

fn write_wide(dst: &mut [u16], text: &str) {
    let wide: Vec<u16> = text.encode_utf16().collect();
    let n = wide.len().min(dst.len() - 1);
    dst[..n].copy_from_slice(&wide[..n]);
    dst[n] = 0;
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // 系统关机 / 安装器（Restart Manager RmShutdown）第一轮询问。
        // 这里只表态、不能退出：任一应用返回 FALSE 都会取消整次关机，
        // 真正的退出要等 WM_ENDSESSION。
        WM_QUERYENDSESSION => {
            let close_app = (lparam.0 as u32) & ENDSESSION_CLOSEAPP != 0;
            log::info!(
                "收到 WM_QUERYENDSESSION（lParam={:#x}，安装器更新={close_app}），应答可退出",
                lparam.0
            );
            return LRESULT(1);
        }
        // 第二轮确认：wParam != 0 表示关机/更新确定发生，必须自己走完退出流程。
        // 关键：**不能在本函数里同步退出**。这条消息是 Restart Manager 在
        // RmShutdown 中通过跨进程 SendMessage 发来的，它正阻塞等本窗口过程返回；
        // 在过程内 flush/写日志/Shell_NotifyIcon/exit 会把调用方一起拖住，
        // 超过 30s 宽限后 RmShutdown 返回 ERROR_FAIL_SHUTDOWN(351)，
        // Setup 就会弹「无法自动关闭所有应用」。此处只起线程、立刻返回。
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                log::info!("收到 WM_ENDSESSION，异步执行退出流程");
                std::thread::spawn(|| crate::shutdown::request_quit());
            }
            // wParam == 0：关机被取消，继续驻留
            return LRESULT(0);
        }
        // Restart Manager 对没有响应 WM_ENDSESSION 的 GUI 应用会补一条 WM_CLOSE
        // （本窗口是隐藏消息窗，平时不会被关）；同时兼作系统关机的最后兜底。
        // 同样异步退出，避免卡住发消息的调用方。
        WM_CLOSE => {
            log::info!("收到 WM_CLOSE（系统/安装器关闭请求），异步执行退出流程");
            std::thread::spawn(|| crate::shutdown::request_quit());
            return LRESULT(0);
        }
        WM_TRAYICON => {
            let mouse = lparam.0 as u32 & 0xFFFF;
            // 气球点击：重开睡前意图弹窗（无活跃重开入口时 wm 侧空操作）
            if mouse == NIN_BALLOONUSERACTION {
                send_cmd(TrayCommand::ReopenIntent);
                return LRESULT(0);
            }
            // 左右键均弹出菜单（Steam 式：菜单随鼠标位置出现）
            if mouse == WM_LBUTTONUP || mouse == WM_RBUTTONUP {
                show_context_menu(hwnd);
            }
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn send_cmd(cmd: TrayCommand) {
    CMD_HANDLER.with(|c| {
        if let Some(h) = c.borrow().as_ref() {
            h(cmd);
        }
    });
}

/// 右键菜单：即时读取共享状态构建
unsafe fn show_context_menu(hwnd: HWND) {
    let snapshot = TRAY_STATE.get().and_then(|s| s.read().ok().map(|g| {
        (
            g.connected,
            g.config_error.clone(),
            g.user_state.clone(),
            g.sunset_phase,
            g.target_bedtime_minutes,
            g.paired,
            g.update.clone(),
        )
    }));

    let menu = match CreatePopupMenu() {
        Ok(m) => m,
        Err(_) => return,
    };

    let status_line = match &snapshot {
        Some((connected, config_error, user_state, _, _, paired, _)) => {
            if let Some(err) = config_error {
                format!("配置错误 · {err}")
            } else if !*paired {
                "未配对 · 请在设置中配对".to_owned()
            } else {
                let conn = if *connected { "已连接" } else { "未连接" };
                let state = user_state
                    .as_deref()
                    .map(state_label)
                    .unwrap_or("未知");
                format!("{state} · {conn}")
            }
        }
        None => "Anchor 运行中".to_owned(),
    };
    append_text(menu, &format!("Anchor · {status_line}"), false);

    if let Some((_, _, _, phase, target, _, _)) = &snapshot {
        if *phase != SunsetPhase::Off {
            let remaining = remaining_minutes(*target);
            append_text(menu, &format!("距就寝 {remaining} 分钟 · {}", phase.label()), false);
        }
    }

    // 睡前意图：常驻菜单入口，点击后 fetch 当日意图并打开编辑弹窗
    append_item(menu, ID_INTENT, "写睡前意图");

    // 自动更新：发现新版 → 可点击更新；失败 → 引导手动下载
    if let Some((_, _, _, _, _, _, update)) = &snapshot {
        match update {
            UpdateStatus::Available(v) => {
                append_item(menu, ID_UPDATE, &format!("发现新版本 v{v} · 点击更新"));
            }
            UpdateStatus::Updating => {
                append_text(menu, "正在更新…", false);
            }
            UpdateStatus::Failed => {
                append_item(menu, ID_UPDATE_FAILED, "更新失败 · 点击手动下载");
            }
            UpdateStatus::Idle => {}
        }
    }

    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    append_item(menu, ID_SETTINGS, "设置");
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    append_item(menu, ID_QUIT, "退出");

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    // TrackPopupMenu 需要前台窗口，否则点击菜单外不收起
    let _ = SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
        pt.x,
        pt.y,
        Some(0),
        hwnd,
        None,
    );
    let _ = DestroyMenu(menu);

    match cmd.0 as usize {
        ID_SETTINGS => send_cmd(TrayCommand::OpenSettings),
        ID_INTENT => send_cmd(TrayCommand::ReopenIntent),
        ID_UPDATE => send_cmd(TrayCommand::ApplyUpdate),
        ID_UPDATE_FAILED => send_cmd(TrayCommand::OpenReleases),
        ID_QUIT => send_cmd(TrayCommand::Quit),
        _ => {}
    }
}

fn append_text(menu: HMENU, text: &str, enabled: bool) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let flags = if enabled { MF_STRING } else { MF_STRING | MF_GRAYED };
    let _ = unsafe { AppendMenuW(menu, flags, 0, PCWSTR(wide.as_ptr())) };
}

fn append_item(menu: HMENU, id: usize, text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let _ = unsafe { AppendMenuW(menu, MF_STRING, id, PCWSTR(wide.as_ptr())) };
}

pub fn state_label(state: &str) -> &'static str {
    match state {
        "working" => "专注工作",
        "entertaining" => "娱乐中",
        "dissociating" => "解离中",
        "resting" => "休息中",
        "sleeping" => "睡眠中",
        "transitioning" => "过渡中",
        "away" => "在校",
        _ => "未知",
    }
}

/// 距目标就寝时间的剩余分钟。
/// live 倒计时的语义是「到点即 0」：归零后继续走说明宵禁已到，
/// 不做跨天回绕（回绕会显示「距就寝还有 1439 分钟」这类诡异文案）。
pub fn remaining_minutes(target: i64) -> i64 {
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let now = st.wHour as i64 * 60 + st.wMinute as i64;
    let diff = target - now;
    if diff < 0 {
        0
    } else {
        diff
    }
}

fn phase_color(phase: SunsetPhase) -> Option<[u8; 3]> {
    match phase {
        SunsetPhase::T60 => Some([0xc0, 0x62, 0x2a]), // 橙褐
        SunsetPhase::T30 => Some([0xcf, 0x22, 0x2e]), // 红
        SunsetPhase::T15 => Some([0xcf, 0x22, 0x2e]), // 红（与 T30 同桶，临近就寝）
        _ => None,                                    // Off：纯锚图标，无相位点
    }
}

/// 状态 → 图标状态色点（右上角，浅色 token 色值）。
/// 映射单一来源：packages/utils/src/state.ts `STATE_COLOR_TOKENS`（手动同步，勿改）：
/// working=passive / resting=soft / entertaining=hard / dissociating=curfew / sleeping=sleep / away=away / transitioning=无点
fn state_color(state: Option<&str>) -> Option<[u8; 3]> {
    match state? {
        "working" => Some([0x22, 0x86, 0x3a]), // #22863a 绿
        "resting" => Some([0xb0, 0x88, 0x00]), // #b08800 黄
        "entertaining" => Some([0xc0, 0x62, 0x2a]), // #c0622a 橙
        "dissociating" => Some([0xcf, 0x22, 0x2e]), // #cf222e 红
        "sleeping" => Some([0x1e, 0x3a, 0x8a]), // #1e3a8a 深蓝
        "away" => Some([0x6e, 0x76, 0x81]), // #6e7681 灰蓝
        _ => None, // transitioning / 未知：无点
    }
}

/// 统一 Anchor 图标的 32x32 RGBA 底图（scripts/rasterize-icon.mjs 生成）
static BASE_ICON: &[u8] = include_bytes!("../assets/tray-icon.rgba");

/// 灰化底图：未连接时读作「未配对 / 未连接」的禁用态。
///
/// 底图是不透明的纯黑轮廓（rgb 0,0,0），**去饱和对黑色无效**（黑色饱和度恒为 0，
/// 去饱和后仍是黑），所以必须显式替换成中性灰并降低不透明度：
/// - 浅色任务栏：淡灰轮廓，明显弱于正常态的黑色
/// - 深色任务栏：中灰轮廓，仍可辨识
///
/// 这是「灰化无效果」的回归修复点——视觉信号必须真的能被眼睛分辨出来。
fn desaturate(rgba: &mut [u8]) {
    const GRAY: u8 = 0x8c; // 中灰，与纯黑有明显亮度差
    const ALPHA_NUM: u32 = 3; // 不透明度 × 3/4：进一步弱化为禁用感
    const ALPHA_DEN: u32 = 4;
    for px in rgba.chunks_exact_mut(4) {
        if px[3] > 0 {
            px[0] = GRAY;
            px[1] = GRAY;
            px[2] = GRAY;
            px[3] = ((px[3] as u32 * ALPHA_NUM) / ALPHA_DEN) as u8;
        }
    }
}

/// 底图 + 左下角相位色点（Off 阶段无点）+ 右上角状态色点（transitioning/未知无点）
///
/// - `gray`：未与服务器建立有效连接时整体灰化——图标只反映真实连接状态
/// - `alert`：配置类故障（未配对 / 配对失效 / 密钥错误）时右上角改画红色感叹号，
///   提示「需要用户动手」。断网不算故障（用户无需操作），只灰不标红
fn gen_hicon(
    accent: Option<[u8; 3]>,
    state: Option<[u8; 3]>,
    gray: bool,
    alert: bool,
) -> windows::Win32::UI::WindowsAndMessaging::HICON {
    let rgba = gen_icon_rgba(accent, state, gray, alert);
    unsafe { rgba_to_hicon(&rgba, ICON_SIZE as u32) }
}

/// 图标边长（像素）
const ICON_SIZE: usize = 32;

/// 生成图标 RGBA 像素（与 Win32 解耦，便于单测验证灰化/感叹号等视觉分支）
fn gen_icon_rgba(
    accent: Option<[u8; 3]>,
    state: Option<[u8; 3]>,
    gray: bool,
    alert: bool,
) -> Vec<u8> {
    const SIZE: usize = ICON_SIZE;
    let mut rgba = BASE_ICON.to_vec();

    if gray {
        desaturate(&mut rgba);
    }

    // 绘制圆点：圆心 + 半径
    let mut paint = |center: (f32, f32), color: [u8; 3]| {
        let r = 5.0f32;
        for y in 0..SIZE {
            for x in 0..SIZE {
                let dx = x as f32 + 0.5 - center.0;
                let dy = y as f32 + 0.5 - center.1;
                if dx * dx + dy * dy <= r * r {
                    let i = (y * SIZE + x) * 4;
                    rgba[i] = color[0];
                    rgba[i + 1] = color[1];
                    rgba[i + 2] = color[2];
                    rgba[i + 3] = 0xff;
                }
            }
        }
    };

    if let Some(accent) = accent {
        paint((8.0, 24.0), accent); // 左下：相位点（断线兜底升级的宵禁仍需可见）
    }
    if alert {
        // 右上角红色感叹号：竖条 + 圆点（约 8x12 逻辑像素）
        let red = [0xcfu8, 0x22, 0x2e];
        for y in 0..SIZE {
            for x in 0..SIZE {
                let px = x as f32 + 0.5;
                let py = y as f32 + 0.5;
                let in_bar = (px - 24.0).abs() <= 2.0 && (6.0..=15.0).contains(&py);
                let in_dot = {
                    let dx = px - 24.0;
                    let dy = py - 19.5;
                    dx * dx + dy * dy <= 4.0
                };
                if in_bar || in_dot {
                    let i = (y * SIZE + x) * 4;
                    rgba[i] = red[0];
                    rgba[i + 1] = red[1];
                    rgba[i + 2] = red[2];
                    rgba[i + 3] = 0xff;
                }
            }
        }
    } else if let Some(state) = state {
        paint((24.0, 8.0), state); // 右上：状态点
    }

    rgba
}

/// RGBA 像素 → HICON（BGRA 预乘 + DIB + CreateIconIndirect）
unsafe fn rgba_to_hicon(rgba: &[u8], size: u32) -> windows::Win32::UI::WindowsAndMessaging::HICON {
    let hdc: HDC = GetDC(None);

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32,
            biHeight: -(size as i32), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits: *mut c_void = std::ptr::null_mut();
    let hbmp: HBITMAP = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
        .expect("CreateDIBSection");

    let count = (size * size * 4) as usize;
    let dst = std::slice::from_raw_parts_mut(bits as *mut u8, count);
    for (i, px) in rgba.chunks_exact(4).enumerate() {
        let (r, g, b, a) = (px[0] as u32, px[1] as u32, px[2] as u32, px[3] as u32);
        dst[i * 4] = ((b * a) / 255) as u8;
        dst[i * 4 + 1] = ((g * a) / 255) as u8;
        dst[i * 4 + 2] = ((r * a) / 255) as u8;
        dst[i * 4 + 3] = a as u8;
    }

    let mask = CreateBitmap(size as i32, size as i32, 1, 1, None);
    let ii = ICONINFO {
        fIcon: BOOL(1),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask,
        hbmColor: hbmp,
    };
    let hicon = CreateIconIndirect(&ii).expect("CreateIconIndirect");

    let _ = DeleteObject(hbmp.into());
    let _ = DeleteObject(mask.into());
    ReleaseDC(None, hdc);
    hicon
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 底图是不透明纯黑轮廓：去饱和对黑色无效，必须显式改成中性灰并降低不透明度，
    /// 否则未连接态与正常态在视觉上完全一样（回归：此前用 luma 去饱和导致「灰化无效果」）
    #[test]
    fn desaturate_turns_black_outline_into_faint_gray() {
        let mut px = BASE_ICON.to_vec();
        // 前置断言：底图确实是纯黑（若底图改了，本测试需重新评估灰化策略）
        let opaque: Vec<_> = px.chunks_exact(4).filter(|p| p[3] > 32).collect();
        assert!(!opaque.is_empty(), "底图应含不透明像素");
        assert!(
            opaque.iter().all(|p| p[0] == 0 && p[1] == 0 && p[2] == 0),
            "底图应为纯黑轮廓（灰化策略依赖此前提）"
        );

        desaturate(&mut px);

        // 只校验原本可见的像素（底图透明区同样是 rgb(0,0,0)，不参与视觉）
        for (i, p) in px.chunks_exact(4).enumerate() {
            if BASE_ICON[i * 4 + 3] == 0 {
                continue;
            }
            assert!(p[0] == p[1] && p[1] == p[2], "灰化后必须是中性色");
            assert_eq!(p[0], 0x8c, "灰化后应替换为中灰而非保留纯黑");
        }
        // 原本不透明的像素，灰化后 alpha 必须下降（读作禁用态）
        let max_alpha_before = BASE_ICON.chunks_exact(4).map(|p| p[3]).max().unwrap();
        let max_alpha_after = px.chunks_exact(4).map(|p| p[3]).max().unwrap();
        assert!(
            max_alpha_after < max_alpha_before,
            "灰化必须降低不透明度：before={max_alpha_before} after={max_alpha_after}"
        );
    }

    /// 未连接时不画状态色点（服务器不下发状态，画点即假信息）；
    /// 配置故障时右上角画红感叹号。这里用像素统计验证两个分支互斥且各有效果。
    #[test]
    fn gray_and_alert_are_independent_visual_signals() {
        let gray_only = gen_icon_rgba(None, Some([0x22, 0x86, 0x3a]), true, false);
        let alert_only = gen_icon_rgba(None, None, true, true);

        // gray_only：底图灰化 + 无状态点（调用方在未连接时传 state=None，
        // 这里显式传 state 验证灰化后仍会画点——由 refresh_icon 保证不传）
        let red = |px: &[u8]| px[0] == 0xcf && px[1] == 0x22 && px[2] == 0x2e;
        assert!(
            alert_only.chunks_exact(4).any(|p| red(p)),
            "alert 分支应在右上角画红色感叹号"
        );
        assert!(
            !gray_only.chunks_exact(4).any(|p| red(p)),
            "非 alert 分支不应出现红色"
        );
    }

    /// 灰化后仍保留左下相位点（断线兜底升级的宵禁需要可见）
    #[test]
    fn gray_keeps_phase_dot() {
        let phase = [0xc0u8, 0x62, 0x2a];
        let px = gen_icon_rgba(Some(phase), None, true, false);
        // 相位点圆心 (8, 24)，半径 5
        let i = ((24 * 32) + 8) * 4;
        assert_eq!(&px[i..i + 3], &phase, "灰化后相位点颜色应保持不变");
        assert_eq!(px[i + 3], 0xff, "相位点应完全不透明");
    }
}
