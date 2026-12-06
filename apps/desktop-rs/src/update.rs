//! 桌面端自动更新：GitHub Releases 检查 → 下载 → SHA256 校验 → 自替换
//!
//! 自替换方案：**Rust 自身充当更新器**，不生成 .bat。
//! 1. 新版 exe 下载到同目录 `Anchor.new.exe` 并做 SHA256 校验
//! 2. 以 `--anchor-update-apply <pid> <new_exe>` 重新拉起**本 exe**（同一文件、不同进程）
//! 3. 该进程只做三件事：等旧进程退出 → 把新 exe 换到当前 exe 路径 → 拉起新版 → 自退
//! 4. 旧进程走正常退出流程（`shutdown::request_quit`）
//!
//! 为什么不用 .bat：cmd 的双引号转义、无控制台时 `timeout` 直接失败、控制台窗口闪现
//! 三者叠加会让「等待旧进程退出」这段静默失效，导致新版启动时撞单实例互斥、进程消失。
//!
//! 环境变量 `ANCHOR_DESKTOP_NO_UPDATE` 存在时整个模块禁用（开发/打包场景）。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// GitHub latest release 端点（四端统一发布于 junugo/Anchor）
const LATEST_API: &str = "https://api.github.com/repos/junugo/Anchor/releases/latest";
const RELEASES_PAGE: &str = "https://github.com/junugo/Anchor/releases";
const USER_AGENT: &str = "Anchor-Desktop";
/// 发布资产命名约定：单一 v* tag 流（如 v2.0.0），桌面资产 = anchor-desktop-{version}-windows-x64.exe
/// tag 兼容旧 desktop-vX.Y.Z 命名，统一剥前缀后取版本号
const ASSET_SUFFIX: &str = "-windows-x64.exe";
const CHECKSUMS_ASSET: &str = "SHA256SUMS";
/// 更新器模式命令行标记
pub const UPDATER_FLAG: &str = "--anchor-update-apply";
/// 等待旧进程退出的上限
const WAIT_EXIT_TIMEOUT: Duration = Duration::from_secs(60);
/// 替换文件的重试窗口（旧进程刚退出时文件句柄可能尚未完全释放）
const REPLACE_RETRY_WINDOW: Duration = Duration::from_secs(10);

/// 一次可用的更新信息
#[derive(Clone, Debug, PartialEq)]
pub struct UpdateInfo {
    /// 新版本号（不含 v 前缀，如 1.2.3）
    pub version: String,
    /// exe 资产下载地址
    pub exe_url: String,
    /// SHA256SUMS 资产下载地址
    pub sums_url: String,
}

/// 一次更新检查的结果（daemon 据此决定下次检查间隔）
#[derive(Debug, PartialEq)]
pub enum CheckOutcome {
    /// 模块被禁用（开发/打包场景）
    Disabled,
    /// 请求或解析失败（网络/DNS/代理/TLS），应较短间隔重试
    Failed,
    /// 已是最新
    UpToDate,
    /// 有新版本
    Available(UpdateInfo),
}

/// 更新模块是否被禁用（环境变量存在即禁用）
pub fn update_disabled() -> bool {
    std::env::var_os("ANCHOR_DESKTOP_NO_UPDATE").is_some()
}

/// 纯函数：latest 是否比 current 新（semver x.y.z 比较，忽略 pre-release/build 后缀）
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_semver(latest), parse_semver(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

/// 解析 x.y.z（容忍 v 前缀与多余的 .0 段）；失败返回 None
fn parse_semver(s: &str) -> Option<(u64, u64, u64)> {
    let s = s.trim().trim_start_matches('v');
    let core = s.split(['-', '+']).next().unwrap_or(s);
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

/// 从 release JSON 中解析桌面端资产（纯逻辑，供测试）
/// 返回 (version, exe_asset_name, exe_url, sums_url)
pub fn parse_latest_release(json: &serde_json::Value) -> Option<UpdateInfo> {
    let tag = json.get("tag_name")?.as_str()?.trim();
    let version = tag
        .strip_prefix("desktop-v")
        .or_else(|| tag.strip_prefix('v'))?
        .to_owned();
    let assets = json.get("assets")?.as_array()?;
    let exe_name = format!("anchor-desktop-{version}{ASSET_SUFFIX}");
    let mut exe_url = None;
    let mut sums_url = None;
    for a in assets {
        let name = a.get("name")?.as_str()?;
        let url = a.get("browser_download_url")?.as_str()?.to_owned();
        if name == exe_name {
            exe_url = Some(url);
        } else if name == CHECKSUMS_ASSET {
            sums_url = Some(url);
        }
    }
    Some(UpdateInfo {
        version,
        exe_url: exe_url?,
        sums_url: sums_url?,
    })
}

/// 检查更新：GitHub API 直连（未认证限额 60/h，启动 + 每 24h 一次远低于上限）。
/// 结果区分「失败」与「无新版」，调用方据此决定重试间隔。
pub fn check_update() -> CheckOutcome {
    if update_disabled() {
        log::info!("[update] ANCHOR_DESKTOP_NO_UPDATE 已设置，跳过更新检查");
        return CheckOutcome::Disabled;
    }
    let resp = ureq::get(LATEST_API)
        .set("User-Agent", USER_AGENT)
        .timeout(Duration::from_secs(10))
        .call();
    let resp = match resp {
        Ok(r) => r,
        Err(e) => {
            // 网络受限环境（首次开机网络未就绪、代理未起）属常见情况，交给重试退避
            log::warn!("[update] 检查更新失败（稍后重试）: {e}");
            return CheckOutcome::Failed;
        }
    };
    let json: serde_json::Value = match serde_json::from_reader(resp.into_reader()) {
        Ok(v) => v,
        Err(e) => {
            log::warn!("[update] 解析 release 信息失败（稍后重试）: {e}");
            return CheckOutcome::Failed;
        }
    };
    let info = match parse_latest_release(&json) {
        Some(i) => i,
        None => {
            log::debug!("[update] 最新 release 无桌面端资产，跳过");
            return CheckOutcome::UpToDate;
        }
    };
    if is_newer(&info.version, env!("CARGO_PKG_VERSION")) {
        log::info!(
            "[update] 发现新版本 {}（当前 {}）",
            info.version,
            env!("CARGO_PKG_VERSION")
        );
        CheckOutcome::Available(info)
    } else {
        log::debug!("[update] 已是最新版本");
        CheckOutcome::UpToDate
    }
}

/// 从 SHA256SUMS 文本中查找目标文件名的哈希（纯逻辑，供测试）
/// 行格式：`<64位hex>  <文件名>`（两空格分隔，`*` 二进制模式标记也认）
pub fn find_sha256<'a>(sums: &'a str, file_name: &str) -> Option<&'a str> {
    for line in sums.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?;
        if name == file_name || name.trim_start_matches('*') == file_name {
            return Some(hash);
        }
    }
    None
}

/// 解析更新器模式的命令行参数
pub fn parse_updater_args(args: &[String]) -> Option<UpdaterArgs> {
    let pos = args.iter().position(|a| a == UPDATER_FLAG)?;
    let old_pid = args.get(pos + 1)?.parse().ok()?;
    let new_exe = args.get(pos + 2)?.clone();
    if new_exe.is_empty() {
        return None;
    }
    Some(UpdaterArgs {
        old_pid,
        new_exe: PathBuf::from(new_exe),
    })
}

/// 更新器模式参数
#[derive(Clone, Debug, PartialEq)]
pub struct UpdaterArgs {
    /// 等待退出的旧进程 PID
    pub old_pid: u32,
    /// 已下载并校验通过的新 exe 路径
    pub new_exe: PathBuf,
}

/// 显式安装进程级 rustls CryptoProvider（幂等，可重复调用）。
///
/// 不装的话 rustls 会走 `from_crate_features()` 隐式探测，探测失败时**panic** 而非返回错误。
/// tungstenite 的 rustls 依赖是 `default-features = false`（自身不带 provider），
/// 所以必须由本 crate 兜底装好，否则 wss 在运行时崩进程。
pub fn install_crypto_provider() {
    // 已装过则返回 Err(已有值)，属正常情况，忽略
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// 当前 exe 所在目录
fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
}

/// 计算文件 SHA256 hex（sha2 为现有依赖）
fn sha256_hex(path: &Path) -> Result<String, String> {
    use sha2::Digest;
    let mut f = std::fs::File::open(path).map_err(|e| format!("打开文件失败: {e}"))?;
    let mut hasher = sha2::Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("读取文件失败: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// 下载 URL 到本地文件（5 分钟超时上限，防止大包卡死）
fn download(url: &str, dest: &Path) -> Result<(), String> {
    let resp = ureq::get(url)
        .set("User-Agent", USER_AGENT)
        .timeout(Duration::from_secs(300))
        .call()
        .map_err(|e| format!("下载失败: {e}"))?;
    let mut reader = resp.into_reader();
    let mut f = std::fs::File::create(dest).map_err(|e| {
        format!("无法写入安装目录（{e}）。若 Anchor 装在 Program Files 下，请用安装器升级或手动下载")
    })?;
    std::io::copy(&mut reader, &mut f).map_err(|e| format!("写入失败: {e}"))?;
    Ok(())
}

/// 等待指定进程退出。
/// 返回 true 表示已退出（含「进程不存在」），false 表示超时仍在运行。
pub fn wait_for_process_exit(pid: u32, timeout: Duration) -> bool {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};

    // SAFETY: 仅申请同步权限用于等待，不读写目标进程；句柄在返回前关闭
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) };
    let handle = match handle {
        Ok(h) => h,
        // 打不开通常意味着进程已不存在（或权限不足，交由后续替换步骤报错）
        Err(_) => return true,
    };
    let waited = unsafe { WaitForSingleObject(handle, timeout.as_millis() as u32) };
    unsafe {
        let _ = CloseHandle(handle);
    }
    waited == WAIT_OBJECT_0
}

/// 旧版本 exe 的旁路文件名（替换后残留，下次启动清理）
const OLD_EXE_SUFFIX: &str = ".old.exe";

/// 把新 exe 换到当前 exe 路径。
///
/// 关键约束：**更新器进程自己正在运行 current_exe**，Windows 禁止覆盖正在运行的映像
/// （`os error 5 拒绝访问`），但**允许改名**正在运行的映像。故分两步：
/// 1. `current_exe` → `current_exe.old.exe`（本进程映像句柄仍有效，继续运行）
/// 2. `new_exe` → `current_exe`
///
/// 残留的 `.old.exe` 仍被本进程占用、此处删不掉，由下次启动的
/// [`cleanup_stale_old_exe`] 清理。
pub fn replace_exe(new_exe: &Path, current_exe: &Path) -> Result<(), String> {
    let name = current_exe
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Anchor.exe");
    let old_exe = current_exe.with_file_name(format!("{name}{OLD_EXE_SUFFIX}"));
    // 上次更新可能留下同名残留（那时已不被占用），先清掉
    let _ = std::fs::remove_file(&old_exe);

    let deadline = Instant::now() + REPLACE_RETRY_WINDOW;
    loop {
        let last_err = match std::fs::rename(current_exe, &old_exe) {
            Ok(()) => {
                // 第二步：新文件就位；失败要回滚，避免原名位置空着
                match std::fs::rename(new_exe, current_exe) {
                    Ok(()) => return Ok(()),
                    Err(e) => {
                        let _ = std::fs::rename(&old_exe, current_exe);
                        e.to_string()
                    }
                }
            }
            Err(e) => e.to_string(),
        };
        if Instant::now() >= deadline {
            return Err(format!(
                "替换 exe 失败（重试 {}s）: {last_err}",
                REPLACE_RETRY_WINDOW.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// 清理上次更新留下的 `<exe>.old.exe`。
///
/// 更新完成时旧映像仍被更新器进程占用、删不掉；用户下次启动新版时该进程已退出，
/// 这里顺手删除。失败无妨（可能被杀毒软件短暂占用），下次启动再试。
pub fn cleanup_stale_old_exe() {
    let Ok(current) = std::env::current_exe() else {
        return;
    };
    let Some(name) = current.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    let old = current.with_file_name(format!("{name}{OLD_EXE_SUFFIX}"));
    if old.exists() {
        match std::fs::remove_file(&old) {
            Ok(()) => log::info!("[update] 已清理上次更新残留 {}", old.display()),
            Err(e) => log::debug!("[update] 清理旧 exe 残留失败（忽略）: {e}"),
        }
    }
}

/// 拉起指定 exe（脱离当前进程，不继承标准输入输出）
fn launch_detached(exe: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new(exe)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("启动新版失败: {e}"))
}

/// 更新失败时写一行提示到临时目录，便于无控制台环境排查
fn write_fail_hint(msg: &str) {
    let path = std::env::temp_dir().join("anchor-update-fail.txt");
    let _ = std::fs::write(path, msg);
}

/// 更新器主流程（在带 `--anchor-update-apply` 参数的进程里执行）：永不返回。
///
/// 顺序：等旧进程退出 → 替换 exe → 拉起新版。任一步失败都写提示文件并退出非零。
pub fn run_updater(args: &UpdaterArgs) -> ! {
    let current_exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            write_fail_hint(&format!("无法定位当前 exe: {e}，请手动下载新版本"));
            std::process::exit(1);
        }
    };
    log::info!(
        "[updater] 等待旧进程 {} 退出（上限 {}s）",
        args.old_pid,
        WAIT_EXIT_TIMEOUT.as_secs()
    );
    if !wait_for_process_exit(args.old_pid, WAIT_EXIT_TIMEOUT) {
        // 旧进程还在（可能是卡死或用户又启动了一份），不替换以免产生双实例竞争
        let msg = format!(
            "旧进程 {} 在 {}s 内未退出，已取消自动替换；请手动关闭 Anchor 后重试，或手动下载新版本",
            args.old_pid,
            WAIT_EXIT_TIMEOUT.as_secs()
        );
        log::error!("[updater] {msg}");
        write_fail_hint(&msg);
        std::process::exit(2);
    }

    log::info!("[updater] 旧进程已退出，替换 {}", current_exe.display());
    if let Err(e) = replace_exe(&args.new_exe, &current_exe) {
        log::error!("[updater] {e}");
        write_fail_hint(&format!("{e}；新版本留在 {}，可手动改名替换", args.new_exe.display()));
        std::process::exit(3);
    }

    log::info!("[updater] 启动新版");
    if let Err(e) = launch_detached(&current_exe) {
        log::error!("[updater] {e}");
        write_fail_hint(&e);
        std::process::exit(4);
    }
    // 本进程映像已改名为 .old.exe，退出后文件句柄释放，
    // 由新版启动时 cleanup_stale_old_exe 清理（此处删自己会失败，故不尝试）
    std::process::exit(0);
}

/// 执行更新：下载 → 校验 → 拉起更新器 → 走正常退出流程。
/// 调用方（托盘菜单点击）在后台线程调用；成功后本进程退出，失败返回 Err 文案。
pub fn perform_update(info: &UpdateInfo) -> Result<(), String> {
    let dir = exe_dir().ok_or_else(|| "无法定位当前 exe 目录".to_owned())?;
    let current_exe = std::env::current_exe().map_err(|e| format!("定位当前 exe 失败: {e}"))?;

    let new_exe = dir.join("Anchor.new.exe");
    let _ = std::fs::remove_file(&new_exe); // 清掉上次失败残留

    log::info!("[update] 开始下载 v{}: {}", info.version, info.exe_url);
    download(&info.exe_url, &new_exe)?;

    // SHA256 校验
    let sums_text = {
        let resp = ureq::get(&info.sums_url)
            .set("User-Agent", USER_AGENT)
            .timeout(Duration::from_secs(30))
            .call()
            .map_err(|e| format!("下载校验和失败: {e}"))?;
        let mut s = String::new();
        resp.into_reader()
            .read_to_string(&mut s)
            .map_err(|e| format!("读取校验和失败: {e}"))?;
        s
    };
    let expect = find_sha256(&sums_text, &format!("anchor-desktop-{}{ASSET_SUFFIX}", info.version))
        .ok_or_else(|| "校验和文件中未找到对应条目".to_owned())?
        .to_lowercase();
    let actual = sha256_hex(&new_exe)?.to_lowercase();
    if actual != expect {
        let _ = std::fs::remove_file(&new_exe);
        return Err(format!("SHA256 校验失败（期望 {expect}，实际 {actual}）"));
    }
    log::info!("[update] 校验通过，拉起更新器");

    // 以更新器模式重新拉起本 exe：该进程等本进程退出后替换并启动新版
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let spawned = std::process::Command::new(&current_exe)
        .arg(UPDATER_FLAG)
        .arg(std::process::id().to_string())
        .arg(&new_exe)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    if let Err(e) = spawned {
        let _ = std::fs::remove_file(&new_exe);
        return Err(format!("拉起更新器失败: {e}"));
    }

    log::info!("[update] 更新器已启动，进入正常退出流程");
    // 与托盘「退出」同路径：结算最后窗口焦点、尽力上报、清理托盘图标后退出
    crate::shutdown::request_quit();
}

/// 打开 releases 发布页（更新失败时引导手动下载）
pub fn open_releases_page() {
    let _ = std::process::Command::new("cmd")
        .args(["/c", "start", "", RELEASES_PAGE])
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_newer_semver_compare() {
        assert!(is_newer("1.2.3", "1.2.2"));
        assert!(is_newer("2.0.0", "1.9.9"));
        assert!(is_newer("1.3.0", "1.2.9"));
        assert!(is_newer("v1.0.1", "1.0.0"));
        assert!(is_newer("1.0.0", "0.9"));
        assert!(!is_newer("1.2.2", "1.2.3"));
        assert!(!is_newer("1.2.3", "1.2.3"));
        assert!(!is_newer("1.2.3", "2.0.0"));
        assert!(!is_newer("abc", "1.0.0"));
        assert!(!is_newer("1.0.0", "abc"));
        // pre-release 后缀忽略，仍按核心版本
        assert!(!is_newer("1.2.3-beta", "1.2.3"));
    }

    #[test]
    fn parse_latest_release_finds_desktop_assets() {
        let json = serde_json::json!({
            "tag_name": "v1.2.3",
            "assets": [
                { "name": "anchor-mobile-1.2.3-debug.apk", "browser_download_url": "https://x/m.apk" },
                { "name": "SHA256SUMS", "browser_download_url": "https://x/sums" },
                { "name": "anchor-desktop-1.2.3-windows-x64.exe", "browser_download_url": "https://x/d.exe" },
            ],
        });
        let info = parse_latest_release(&json).expect("应解析到桌面端资产");
        assert_eq!(info.version, "1.2.3");
        assert_eq!(info.exe_url, "https://x/d.exe");
        assert_eq!(info.sums_url, "https://x/sums");
    }

    #[test]
    fn parse_latest_release_accepts_legacy_desktop_tag() {
        // 向后兼容旧 desktop-vX.Y.Z tag 命名
        let json = serde_json::json!({
            "tag_name": "desktop-v1.2.3",
            "assets": [
                { "name": "SHA256SUMS", "browser_download_url": "https://x/sums" },
                { "name": "anchor-desktop-1.2.3-windows-x64.exe", "browser_download_url": "https://x/d.exe" },
            ],
        });
        let info = parse_latest_release(&json).expect("应兼容 desktop-v 旧 tag");
        assert_eq!(info.version, "1.2.3");
    }

    #[test]
    fn parse_latest_release_rejects_non_release_tag() {
        let json = serde_json::json!({
            "tag_name": "mobile-v1.2.3",
            "assets": [{ "name": "SHA256SUMS", "browser_download_url": "https://x/sums" }],
        });
        assert!(parse_latest_release(&json).is_none());
    }

    #[test]
    fn parse_latest_release_requires_both_assets() {
        let json = serde_json::json!({
            "tag_name": "v1.2.3",
            "assets": [{ "name": "SHA256SUMS", "browser_download_url": "https://x/sums" }],
        });
        assert!(parse_latest_release(&json).is_none());
    }

    #[test]
    fn find_sha256_parses_sums_line() {
        let sums = "aabbccdd00112233aabbccdd00112233aabbccdd00112233aabbccdd00112233  anchor-desktop-1.2.3-windows-x64.exe\n";
        let h = find_sha256(sums, "anchor-desktop-1.2.3-windows-x64.exe");
        assert_eq!(h, Some("aabbccdd00112233aabbccdd00112233aabbccdd00112233aabbccdd00112233"));
        // *前缀（二进制模式标记）也认
        let sums_star = "aabbccdd00112233aabbccdd00112233aabbccdd00112233aabbccdd00112233 *anchor-desktop-1.2.3-windows-x64.exe\n";
        assert_eq!(
            find_sha256(sums_star, "anchor-desktop-1.2.3-windows-x64.exe"),
            Some("aabbccdd00112233aabbccdd00112233aabbccdd00112233aabbccdd00112233")
        );
        assert_eq!(find_sha256(sums, "other.exe"), None);
        assert_eq!(find_sha256("", "x"), None);
    }

    #[test]
    fn parse_updater_args_extracts_pid_and_path() {
        let args: Vec<String> = ["anchor-desktop.exe", UPDATER_FLAG, "4321", r"C:\App\Anchor.new.exe"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let parsed = parse_updater_args(&args).expect("应解析出更新器参数");
        assert_eq!(parsed.old_pid, 4321);
        assert_eq!(parsed.new_exe, PathBuf::from(r"C:\App\Anchor.new.exe"));

        // 无标记 / 参数不全 / pid 非法 → 均不进入更新器模式
        assert!(parse_updater_args(&["a.exe".to_owned()]).is_none());
        assert!(parse_updater_args(&[UPDATER_FLAG.to_owned(), "1".to_owned()]).is_none());
        assert!(parse_updater_args(&[
            UPDATER_FLAG.to_owned(),
            "not-a-pid".to_owned(),
            "x.exe".to_owned()
        ])
        .is_none());
    }

    /// 真实文件系统验证替换：新内容必须落到目标路径，旧内容改名为 `.old.exe` 保留
    #[test]
    fn replace_exe_actually_replaces_file_and_keeps_old() {
        let dir = std::env::temp_dir().join(format!("anchor-update-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let current = dir.join("Anchor.exe");
        let new = dir.join("Anchor.new.exe");
        std::fs::write(&current, b"OLD").unwrap();
        std::fs::write(&new, b"NEW-CONTENT").unwrap();

        replace_exe(&new, &current).expect("替换应成功");
        assert_eq!(std::fs::read(&current).unwrap(), b"NEW-CONTENT");
        assert!(!new.exists(), "新文件应已移动到目标位置");
        // 旧映像被改名为 .old.exe（真机上仍被更新器占用，故保留待下次清理）
        let old = dir.join("Anchor.exe.old.exe");
        assert_eq!(std::fs::read(&old).unwrap(), b"OLD");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 上次残留的 .old.exe 不应阻挡本次替换
    #[test]
    fn replace_exe_overwrites_previous_old_residue() {
        let dir = std::env::temp_dir().join(format!("anchor-update-residue-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let current = dir.join("Anchor.exe");
        let new = dir.join("Anchor.new.exe");
        std::fs::write(&current, b"CURRENT").unwrap();
        std::fs::write(&new, b"NEW").unwrap();
        std::fs::write(dir.join("Anchor.exe.old.exe"), b"STALE-FROM-LAST-TIME").unwrap();

        replace_exe(&new, &current).expect("残留不应阻挡替换");
        assert_eq!(std::fs::read(&current).unwrap(), b"NEW");
        // 残留被覆盖成本次的旧内容
        assert_eq!(std::fs::read(dir.join("Anchor.exe.old.exe")).unwrap(), b"CURRENT");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 等待已退出/不存在的进程应立即返回 true
    #[test]
    fn wait_for_process_exit_returns_true_for_dead_pid() {
        // 一个几乎不可能存在的 PID（Windows PID 远小于此值）
        assert!(wait_for_process_exit(0xFFFF_FF00, Duration::from_millis(100)));
    }

    /// 等待仍在运行的进程应在超时后返回 false
    #[test]
    fn wait_for_process_exit_times_out_for_live_pid() {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // ping 作为「活若干秒」的子进程，避免引入额外依赖
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "ping -n 6 127.0.0.1 >NUL"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("应能启动子进程");
        let alive = wait_for_process_exit(child.id(), Duration::from_millis(150));
        let _ = child.kill();
        let _ = child.wait();
        assert!(!alive, "仍在运行的进程不应被判定为已退出");
    }

    /// TLS 后端必须编译进来。
    ///
    /// `default-features = false` 曾把 ureq 的 TLS 关掉，导致所有 https 请求静默失败
    /// （自更新永远发现不了新版本）。本测试在 feature 被关掉时**无法编译**，
    /// 因此 `cargo test` 会直接失败——这是当初最缺的那道闸门。
    #[test]
    fn tls_backend_is_compiled_in() {
        let provider = ureq::rustls::crypto::ring::default_provider();
        let cfg = ureq::rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(provider))
            .with_safe_default_protocol_versions()
            .expect("协议版本应可用")
            .with_root_certificates(ureq::rustls::RootCertStore::empty())
            .with_no_client_auth();
        // 只验证能构造出客户端配置，不发起网络请求
        let _ = cfg;
    }

    /// https 请求失败的原因不能是「没有 TLS 后端」。
    ///
    /// 用一个本地监听端口（接受连接后立即关闭）制造真实握手失败：
    /// TLS 正常时错误是握手/IO 类；TLS 被关掉时错误固定是 `Unknown Scheme: no TLS backend`。
    #[test]
    fn https_request_fails_for_tls_reasons_not_missing_backend() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("应能绑定本地端口");
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((_, _)) = listener.accept() {
                // 立刻关闭：对端在 TLS 握手前收到 EOF
            }
        });
        let err = ureq::get(&format!("https://127.0.0.1:{port}/"))
            .timeout(Duration::from_secs(5))
            .call()
            .expect_err("本地无 TLS 服务，必然失败");
        let msg = err.to_string();
        assert!(
            !msg.contains("no TLS backend"),
            "https 失败原因应为握手/网络错误，而非缺少 TLS 后端: {msg}"
        );
    }

    /// wss 连接失败的原因不能是 `TlsFeatureNotEnabled`
    /// （tokio-tungstenite 未开 rustls feature 时的固定错误），也不能是 provider panic。
    #[test]
    fn wss_connect_fails_not_due_to_missing_tls_feature() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("应能绑定本地端口");
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((_, _)) = listener.accept() {}
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let err = rt
            .block_on(tokio_tungstenite::connect_async(format!("wss://127.0.0.1:{port}/ws")))
            .expect_err("本地无 wss 服务，必然失败");
        let msg = err.to_string();
        assert!(
            !msg.contains("TLS support not compiled in"),
            "wss 失败原因应为握手/网络错误，而非未编译 TLS 支持: {msg}"
        );
    }

    /// 进程级 rustls CryptoProvider 必须可用。
    ///
    /// tungstenite 的 rustls 依赖是 `default-features = false`，自身不带 provider；
    /// 若无人启用 `ring`/`aws-lc-rs`，rustls 会在**运行时 panic**
    /// （`Could not automatically determine the process-level CryptoProvider`），
    /// 而不是返回可处理的错误——wss 断线重连会直接把进程带崩。
    #[test]
    fn rustls_crypto_provider_is_available() {
        install_crypto_provider();
        let provider = rustls::crypto::CryptoProvider::get_default();
        assert!(
            provider.is_some(),
            "进程级 CryptoProvider 缺失：wss 会在运行时 panic，检查 Cargo.toml 的 rustls features"
        );
        assert!(
            !rustls::crypto::ring::default_provider().cipher_suites.is_empty(),
            "ring provider 应提供密码套件（确认 Cargo.toml 中 rustls 启用了 ring）"
        );
    }
}
