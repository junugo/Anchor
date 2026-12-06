//! 退出流程：结算最后一个窗口焦点（尽力上报）后退出

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::tracking::FocusTracker;

static TRACKER: OnceLock<std::sync::Arc<Mutex<FocusTracker>>> = OnceLock::new();
static TO_WS: RwLock<Option<mpsc::Sender<String>>> = RwLock::new(None);
static CONNECTED: AtomicBool = AtomicBool::new(false);

/// 结算阶段总预算：安装器/系统关机只给约 30s 宽限，这里必须远小于它。
/// 到期无论 flush 是否完成都直接退出——丢一个窗口焦点段，远好过被强杀。
const FLUSH_BUDGET: Duration = Duration::from_secs(3);

/// 退出是否已在进行（托盘「退出」与 WM_ENDSESSION 可能同时触发）
static QUITTING: AtomicBool = AtomicBool::new(false);

pub fn register(tracker: std::sync::Arc<Mutex<FocusTracker>>, to_ws: mpsc::Sender<String>) {
    let _ = TRACKER.set(tracker);
    set_to_ws(to_ws);
}

/// server_url 变更重连后更新发送端
pub fn set_to_ws(to_ws: mpsc::Sender<String>) {
    if let Ok(mut guard) = TO_WS.write() {
        *guard = Some(to_ws);
    }
}

pub fn set_connected(connected: bool) {
    CONNECTED.store(connected, Ordering::Relaxed);
}

/// 托盘「退出」/ 系统关机入口：flush 最后窗口 → 尽力发送 → 清理托盘图标 → 退出
///
/// 必须**有界且不阻塞调用方**：安装器（Restart Manager）和系统关机都只给约 30s
/// 宽限，超过就 RmShutdown 返回 ERROR_FAIL_SHUTDOWN(351) / 弹「无法自动关闭」。
/// 因此：结算走带预算的 try_lock 轮询，另起看门狗兜底，任何一环卡住都能退出。
pub fn request_quit() -> ! {
    // 并发入口（托盘退出 + WM_ENDSESSION 同时到达）：后来者干脆等死，主路径退出即可
    if QUITTING.swap(true, Ordering::SeqCst) {
        std::thread::sleep(Duration::from_secs(10));
        std::process::exit(0);
    }

    log::info!("退出：结算最后窗口焦点");
    let started = Instant::now();

    // 看门狗：无论下面哪一步卡住（tracker 锁、Shell_NotifyIcon 等），3+2 秒后强制退出。
    // 与被阻塞的调用方解耦——这是安装器能「顺利关掉本进程」的关键保证。
    std::thread::spawn(|| {
        std::thread::sleep(FLUSH_BUDGET + Duration::from_secs(2));
        log::warn!("退出：结算超时，强制退出");
        std::process::exit(0);
    });

    if CONNECTED.load(Ordering::Relaxed) {
        if let Some(payload) = flush_within_budget(started) {
            if let Some(tx) = TO_WS.read().ok().and_then(|g| g.clone()) {
                let msg = serde_json::json!({
                    "type": "ingest",
                    "source": "desktop",
                    "event_type": "window_focus",
                    "payload": payload,
                    "logged_at": std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0),
                });
                let _ = tx.try_send(msg.to_string());
                std::thread::sleep(Duration::from_millis(400));
            }
        }
    }

    crate::tray::remove_icon();
    log::info!("退出：完成，{}ms", started.elapsed().as_millis());
    std::process::exit(0)
}

/// 在 FLUSH_BUDGET 内尝试取 tracker 锁并结算；超时返回 None。
fn flush_within_budget(started: Instant) -> Option<serde_json::Value> {
    let tracker = TRACKER.get()?;
    let remaining = FLUSH_BUDGET.saturating_sub(started.elapsed());
    if remaining.is_zero() {
        log::warn!("退出：结算预算已耗尽，跳过最后窗口结算");
        return None;
    }
    // with_budget 外层 None = 取锁超时；内层 None = 没有可结算的窗口
    match with_budget(tracker, remaining, |t| t.flush()) {
        Some(payload) => payload,
        None => {
            log::warn!("退出：等待 tracker 锁超时，跳过最后窗口结算");
            None
        }
    }
}

/// 带超时的取锁执行：在 `budget` 内轮询 `try_lock`，超时返回 None。
///
/// 为什么不用阻塞 `lock()`：daemon 线程每 5s 会持锁跑一次 tick，
/// 退出路径若与之竞争就可能被无限期挂住——而安装器只等约 30s。
/// 用 try_lock 轮询把等待变成有界的，代价只是可能少结算一个窗口段。
fn with_budget<T, R>(
    mutex: &Mutex<T>,
    budget: Duration,
    f: impl FnOnce(&mut T) -> R,
) -> Option<R> {
    let deadline = Instant::now() + budget;
    loop {
        match mutex.try_lock() {
            Ok(mut guard) => return Some(f(&mut guard)),
            // 持锁线程 panic 过：锁已毒化，但数据仍可用，取出来照常结算
            Err(std::sync::TryLockError::Poisoned(e)) => {
                return Some(f(&mut e.into_inner()))
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_budget_gets_lock_when_free() {
        let m = Mutex::new(41);
        assert_eq!(with_budget(&m, Duration::from_millis(200), |v| *v + 1), Some(42));
    }

    #[test]
    fn with_budget_times_out_when_lock_held() {
        // 模拟 daemon 长持锁：预算内必须放弃，而不是永久阻塞退出路径
        let m = std::sync::Arc::new(Mutex::new(0));
        let held = std::sync::Arc::clone(&m);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _guard = held.lock().unwrap();
            tx.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(600));
        });
        rx.recv().unwrap();

        let started = Instant::now();
        let out = with_budget(&m, Duration::from_millis(150), |v| *v);
        let elapsed = started.elapsed();
        assert!(out.is_none(), "持锁超预算时应放弃");
        assert!(elapsed < Duration::from_millis(500), "不应等到持锁方释放");
    }

    #[test]
    fn with_budget_recovers_poisoned_lock() {
        let m = std::sync::Arc::new(Mutex::new(7));
        let p = std::sync::Arc::clone(&m);
        let _ = std::thread::spawn(move || {
            let _guard = p.lock().unwrap();
            panic!("模拟持锁线程崩溃");
        })
        .join();
        assert!(m.is_poisoned());
        assert_eq!(with_budget(&m, Duration::from_millis(100), |v| *v), Some(7));
    }
}
