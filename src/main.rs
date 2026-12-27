//! CWA 托盘助手
//!
//! 开机自启动后负责拉起 Docker 里的 Calibre-Web-Automated 服务，
//! 服务就绪后驻留系统托盘：绿色 = 服务可访问，黄色 = 启动中，红色 = 已停止。
//!
//! 托盘菜单：打开 CWA 网页 / 启动服务 / 停止服务 / 重启服务 / 开机自启（勾选）/ 退出。
//! 纯 Rust + Win32 原生 API，无 bat/ps 脚本；默认管理目录 D:\图书工具集\cwa，
//! 可用 `cwa-tray.exe --dir "D:\其他目录"` 覆盖。

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::io::Write;
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering as AOrdering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

const APP_NAME: &str = "CWA Tray";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const CWA_URL: &str = "http://localhost:8083";
const DEFAULT_CWA_DIR: &str = r"D:\图书工具集\cwa";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Status {
    Starting,
    Running,
    Stopped,
}

impl Status {
    fn rgb(self) -> (u8, u8, u8) {
        match self {
            Status::Running => (34, 197, 94),   // 绿
            Status::Starting => (245, 180, 36), // 黄
            Status::Stopped => (239, 68, 68),   // 红
        }
    }
    fn text(self) -> &'static str {
        match self {
            Status::Running => "服务运行中",
            Status::Starting => "服务启动中…",
            Status::Stopped => "服务已停止",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuAction {
    Open,
    Start,
    Stop,
    Restart,
    Autostart,
    Quit,
}

fn log(msg: &str) {
    let line = format!("[{}] {}\r\n", chrono_now(), msg);
    if let Some(mut f) = log_file() {
        let _ = f.write_all(line.as_bytes());
    }
}

fn log_file() -> Option<std::fs::File> {
    let dir = cwa_dir();
    std::fs::create_dir_all(dir.join("tray-logs")).ok()?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("tray-logs").join("cwa-tray.log"))
        .ok()
}

fn chrono_now() -> String {
    // 轻量本地时间（不引 chrono，避免多余依赖）
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() + 8 * 3600;
    let days = secs / 86400;
    let rem = secs % 86400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // 1970-01-01 起的天数转日期（民用算法）
    let (y, mo, d) = civil_from_days(days as i64);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}:{s:02}")
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn cwa_dir() -> PathBuf {
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--dir") {
        if let Some(d) = args.get(i + 1) {
            return PathBuf::from(d);
        }
    }
    PathBuf::from(DEFAULT_CWA_DIR)
}

fn compose(args: &[&str]) -> Result<String, String> {
    let dir = cwa_dir();
    let out = Command::new("docker")
        .arg("compose")
        .args(args)
        .current_dir(&dir)
        .output()
        .map_err(|e| format!("无法执行 docker compose：{e}（请确认 Docker 已安装）"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        Err(format!(
            "docker compose {} 失败：{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

fn docker_daemon_ready() -> bool {
    static LOGGED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    match Command::new("docker").arg("info").output() {
        Ok(o) => {
            if o.status.success() {
                LOGGED.store(0, AOrdering::Relaxed);
                true
            } else {
                // 仅记录首次失败原因，避免轮询刷屏
                if LOGGED.swap(1, AOrdering::Relaxed) == 0 && !o.stderr.is_empty() {
                    log(&format!(
                        "docker info 失败：{}",
                        String::from_utf8_lossy(&o.stderr).trim()
                    ));
                }
                false
            }
        }
        Err(e) => {
            if LOGGED.swap(1, AOrdering::Relaxed) == 0 {
                log(&format!("无法启动 docker CLI：{e}"));
            }
            false
        }
    }
}

fn docker_desktop_exe() -> Option<PathBuf> {
    for p in [
        r"C:\Program Files\Docker\Docker\Docker Desktop.exe",
        r"C:\Program Files\Docker\Docker\frontend\Docker Desktop.exe",
        // 按用户安装（本机实际路径）
        r"C:\Users\dayinji\AppData\Local\Programs\DockerDesktop\Docker Desktop.exe",
    ] {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return Some(pb);
        }
    }
    None
}

/// 确保 Docker 守护进程可用：不可用则尝试拉起 Docker Desktop 并等待。
fn ensure_docker(status_tx: &Sender<Status>) -> Result<(), String> {
    if docker_daemon_ready() {
        return Ok(());
    }
    status_tx.send(Status::Starting).ok();
    if let Some(dd) = docker_desktop_exe() {
        log("Docker 守护进程未就绪，启动 Docker Desktop");
        let _ = Command::new(&dd).spawn();
    } else {
        log("未找到 Docker Desktop 安装路径，仅等待守护进程");
    }
    let mut logged = false;
    for _ in 0..60 {
        std::thread::sleep(Duration::from_secs(2));
        if docker_daemon_ready() {
            log("Docker 守护进程已就绪");
            return Ok(());
        }
        if !logged {
            logged = true; // 首次失败原因已在 docker_daemon_ready 内记录，后续降噪
        }
    }
    Err("等待 Docker 守护进程超时（120 秒）。请手动启动 Docker Desktop 后重试。".into())
}

fn service_up() -> bool {
    TcpStream::connect_timeout(
        &"127.0.0.1:8083".parse().expect("valid addr"),
        Duration::from_secs(2),
    )
    .is_ok()
}

fn start_service(status_tx: &Sender<Status>) {
    let tx = status_tx.clone();
    std::thread::spawn(move || {
        tx.send(Status::Starting).ok();
        match ensure_docker(&tx).and_then(|()| compose(&["up", "-d"])) {
            Ok(_) => {
                log("docker compose up -d 成功");
                // 等端口就绪
                for _ in 0..15 {
                    if service_up() {
                        break;
                    }
                    std::thread::sleep(Duration::from_secs(2));
                }
                if service_up() {
                    log("CWA 服务已就绪 http://localhost:8083");
                    tx.send(Status::Running).ok();
                } else {
                    log("容器已启动但 8083 端口尚未就绪");
                    tx.send(Status::Starting).ok();
                }
            }
            Err(e) => {
                log(&format!("启动失败：{e}"));
                tx.send(Status::Stopped).ok();
            }
        }
    });
}

fn stop_service(status_tx: &Sender<Status>) {
    let tx = status_tx.clone();
    std::thread::spawn(move || {
        tx.send(Status::Starting).ok();
        match compose(&["stop"]) {
            Ok(_) => {
                log("docker compose stop 成功");
                tx.send(Status::Stopped).ok();
            }
            Err(e) => {
                log(&format!("停止失败：{e}"));
                tx.send(Status::Stopped).ok();
            }
        }
    });
}

// ---------- 开机自启（HKCU Run 键） ----------

fn autostart_enabled() -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(RUN_KEY)
        .and_then(|k| k.get_value::<String, _>(APP_NAME))
        .map(|v| !v.is_empty())
        .unwrap_or(false)
}

fn set_autostart(enable: bool) -> Result<(), String> {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = hkcu
        .open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE)
        .map_err(|e| format!("打开注册表失败：{e}"))?;
    if enable {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        key.set_value(APP_NAME, &format!("\"{}\"", exe.display()))
            .map_err(|e| format!("写入注册表失败：{e}"))?;
        log("已开启开机自启");
    } else {
        key.delete_value(APP_NAME).map_err(|e| format!("删除注册表值失败：{e}"))?;
        log("已关闭开机自启");
    }
    Ok(())
}

// ---------- 托盘图标 ----------

fn status_icon(s: Status) -> Icon {
    // 32x32 RGBA：圆角色块 + 白色横杠，直观区分状态
    let (r, g, b) = s.rgb();
    let size = 32.0f32;
    let mut rgba = vec![0u8; size as usize * size as usize * 4];
    let radius = 8.0f32;
    for y in 0..size as usize {
        for x in 0..size as usize {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            // 圆角矩形判定
            let cx = px.clamp(radius, size - radius);
            let cy = py.clamp(radius, size - radius);
            let dist = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
            let inside = dist <= radius;
            let i = (y * size as usize + x) * 4;
            if inside {
                // 中间白色横杠（服务活动示意）
                let band = py > 14.0 && py < 18.0 && px > 8.0 && px < 24.0;
                let (cr, cg, cb) = if band { (255, 255, 255) } else { (r, g, b) };
                rgba[i] = cr;
                rgba[i + 1] = cg;
                rgba[i + 2] = cb;
                rgba[i + 3] = 255;
            }
        }
    }
    Icon::from_rgba(rgba, size as u32, size as u32).expect("icon")
}
fn main() {
    // 单实例锁
    let lock = std::net::TcpListener::bind("127.0.0.1:17330");
    if lock.is_err() {
        log("已有 CWA 托盘实例在运行，退出");
        return;
    }
    drop(lock); // 锁仅作竞态检测，占用即释放（端口不对外提供服务）

    let cwa = cwa_dir();
    log("CWA 托盘助手启动");
    std::fs::create_dir_all(&cwa).ok();

    let (status_tx, status_rx) = channel::<Status>();
    let (action_tx, action_rx) = channel::<MenuAction>();
    let autostart = Arc::new(AtomicBool::new(autostart_enabled()));
    let current_status = Arc::new(Mutex::new(Status::Starting));

    // 菜单
    let menu = Menu::new();
    let item_open = MenuItem::with_id("open", "打开 CWA 网页", true, None);
    let item_start = MenuItem::with_id("start", "启动服务", true, None);
    let item_stop = MenuItem::with_id("stop", "停止服务", true, None);
    let item_restart = MenuItem::with_id("restart", "重启服务", true, None);
    let item_auto = CheckMenuItem::with_id(
        "auto",
        "开机自启",
        true,
        autostart.load(AOrdering::Relaxed),
        None,
    );
    let item_quit = MenuItem::with_id("quit", "退出助手", true, None);
    let sep = || PredefinedMenuItem::separator();
    let _ = menu.append(&item_open);
    let _ = menu.append(&sep());
    let _ = menu.append(&item_start);
    let _ = menu.append(&item_stop);
    let _ = menu.append(&item_restart);
    let _ = menu.append(&sep());
    let _ = menu.append(&item_auto);
    let _ = menu.append(&sep());
    let _ = menu.append(&item_quit);

    let mut tray: Option<TrayIcon> = None;
    match TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip(format!("CWA 托盘助手 — {}", Status::Starting.text()))
        .with_icon(status_icon(Status::Starting))
        .build()
    {
        Ok(t) => tray = Some(t),
        Err(e) => {
            log(&format!("创建托盘图标失败：{e}"));
        }
    }
    if tray.is_none() {
        return;
    }
    let tray = tray.unwrap();

    // 开机即拉起服务
    start_service(&status_tx);

    // 菜单点击 -> 动作队列
    let action_tx_menu = action_tx.clone();
    std::thread::spawn(move || {
        for ev in MenuEvent::receiver().iter() {
            let action = match ev.id().as_ref() {
                "open" => Some(MenuAction::Open),
                "start" => Some(MenuAction::Start),
                "stop" => Some(MenuAction::Stop),
                "restart" => Some(MenuAction::Restart),
                "auto" => Some(MenuAction::Autostart),
                "quit" => Some(MenuAction::Quit),
                _ => None,
            };
            if let Some(a) = action {
                action_tx_menu.send(a).ok();
            }
        }
    });

    // 状态轮询（服务可访问性），仅当当前是 Running 时低频巡检
    {
        let tx = status_tx.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(20));
            if !service_up() {
                // 可能被外部停止；仅报告，不自动改写 Starting 状态
                tx.send(Status::Stopped).ok();
            }
        });
    }

    // 主循环：Win32 消息泵 + 状态/动作处理
    use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, MSG, TranslateMessage};
    let mut last_status = Status::Starting;
    unsafe {
        let mut msg = std::mem::zeroed::<MSG>();
        loop {
            // 处理状态更新
            while let Ok(s) = status_rx.try_recv() {
                let mut cur = current_status.lock().unwrap();
                // Running 后的低频巡检若报告 Stopped，且最近有 Starting 任务，忽略
                if *cur == Status::Starting && s == Status::Stopped {
                    continue;
                }
                *cur = s;
            }
            let now = *current_status.lock().unwrap();
            if now != last_status {
                last_status = now;
                let _ = tray.set_icon(Some(status_icon(now)));
                let _ = tray.set_tooltip(Some(format!("CWA 托盘助手 — {}", now.text())));
            }
            // 处理菜单动作
            while let Ok(a) = action_rx.try_recv() {
                match a {
                    MenuAction::Open => {
                        let _ = Command::new("explorer").arg(CWA_URL).spawn();
                    }
                    MenuAction::Start => start_service(&status_tx),
                    MenuAction::Stop => stop_service(&status_tx),
                    MenuAction::Restart => {
                        stop_service(&status_tx);
                        std::thread::sleep(Duration::from_secs(2));
                        start_service(&status_tx);
                    }
                    MenuAction::Autostart => {
                        let enable = !autostart_enabled();
                        match set_autostart(enable) {
                            Ok(()) => {
                                autostart.store(enable, AOrdering::Relaxed);
                                item_auto.set_checked(enable);
                            }
                            Err(e) => log(&e),
                        }
                    }
                    MenuAction::Quit => {
                        log("托盘助手退出（CWA 服务保持运行）");
                        return;
                    }
                }
            }
            // 消息泵（非阻塞 + 短暂等待）
            let r = GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0);
            if r <= 0 {
                return;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
