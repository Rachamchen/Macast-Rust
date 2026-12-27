#![windows_subsystem = "windows"]
mod floe;
mod network;
mod player;
mod protocol;
mod windows;
use anyhow::{Context, Result, anyhow, bail, ensure};
use protocol::{Reply, header, reply};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs,
    io::{Read, Write},
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::PathBuf,
    process::Command,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tiny_http::Request;
const HIDDEN: u32 = 0x08000000;
pub const VERSION: &str = "1.1.0";
fn base() -> PathBuf {
    std::env::current_exe().unwrap().parent().unwrap().into()
}
fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
fn media_url(raw: &str) -> Result<url::Url> {
    let url = url::Url::parse(raw)?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && !raw.contains(['\r', '\n', '\0'])
            && (raw.starts_with("http://") || raw.starts_with("https://")),
        "请使用 HTTP 或 HTTPS 媒体链接"
    );
    Ok(url)
}
fn copy(text: &str) -> Result<()> {
    use std::process::Stdio;
    let mut child = Command::new("clip.exe")
        .creation_flags(HIDDEN)
        .stdin(Stdio::piped())
        .spawn()?;
    let data: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    child.stdin.take().unwrap().write_all(&data)?;
    ensure!(child.wait()?.success(), "复制失败");
    Ok(())
}
#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
struct Config {
    name: String,
    player: String,
    path: String,
    watch: bool,
    auto_copy: bool,
    interval: u64,
    id: String,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            name: format!(
                "Macast · {}",
                std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into())
            ),
            player: "auto".into(),
            path: String::new(),
            watch: true,
            auto_copy: false,
            interval: 1500,
            id: format!("uuid:{}", uuid()),
        }
    }
}
struct App {
    port: u16,
    id: String,
    dir: PathBuf,
    config: Mutex<Config>,
    player: Mutex<player::Player>,
    devices: Mutex<Vec<network::Device>>,
    subs: Mutex<Vec<protocol::Subscription>>,
    history: Mutex<Vec<Value>>,
    floe: Mutex<Value>,
    network: Mutex<String>,
    error: Mutex<String>,
    logs: Mutex<Vec<String>>,
    log_file_lock: Mutex<()>,
    log_path: PathBuf,
    wake_lock: Mutex<()>,
    wake: Condvar,
    quit: AtomicBool,
    refresh: AtomicBool,
    scanning: Mutex<()>,
}
fn save(dir: &std::path::Path, config: &Config) -> Result<()> {
    let path = dir.join("settings.json");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = dir.join(format!(".settings-{stamp}-{}.tmp", std::process::id()));
    let result = (|| -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(&serde_json::to_vec_pretty(config)?)?;
        file.sync_all()?;
        drop(file);
        let from = OsStr::new(&temporary)
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>();
        let to = OsStr::new(&path)
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>();
        ensure!(
            unsafe {
                windows_sys::Win32::Storage::FileSystem::MoveFileExW(
                    from.as_ptr(),
                    to.as_ptr(),
                    windows_sys::Win32::Storage::FileSystem::MOVEFILE_REPLACE_EXISTING
                        | windows_sys::Win32::Storage::FileSystem::MOVEFILE_WRITE_THROUGH,
                )
            } != 0,
            "配置文件替换失败: {}",
            std::io::Error::last_os_error()
        );
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn validate_config(mut config: Config, id: &str) -> Result<Config> {
    config.id = id.to_owned();
    ensure!(
        !config.name.trim().is_empty()
            && config.name.len() <= 150
            && !config.name.chars().any(char::is_control),
        "设备名称无效"
    );
    ensure!(
        matches!(config.player.as_str(), "auto" | "mpv" | "pot" | "floe"),
        "播放器无效"
    );
    ensure!(
        (300..=10000).contains(&config.interval),
        "读取间隔应为 300 到 10000 毫秒"
    );
    if config.player == "auto" {
        config.path.clear();
    } else if !config.path.is_empty() {
        let path = PathBuf::from(&config.path);
        ensure!(
            path.is_absolute()
                && path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("exe")),
            "请填写播放器 exe 完整路径"
        );
    }
    Ok(config)
}
impl App {
    fn log(&self, level: &str, message: impl AsRef<str>) {
        let message = message.as_ref().replace(['\r', '\n'], " ");
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let line = format!("[{now}] [{level}] {message}");
        if let Ok(mut logs) = self.logs.lock() {
            logs.push(line.clone());
            if logs.len() > 200 {
                let excess = logs.len() - 200;
                logs.drain(..excess);
            }
        }
        if let Ok(_guard) = self.log_file_lock.lock() {
            if let Ok(metadata) = fs::metadata(&self.log_path) {
                if metadata.len() > 512 * 1024 {
                    if let Ok(mut data) = fs::read(&self.log_path) {
                        data = data.split_off(data.len().saturating_sub(256 * 1024));
                        let _ = fs::write(&self.log_path, data);
                    }
                }
            }
            if let Ok(mut file) = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.log_path)
            {
                let _ = writeln!(file, "{line}");
            }
        }
    }

    fn set_error(&self, message: impl Into<String>) {
        let message = message.into();
        self.log("ERROR", &message);
        *self.error.lock().unwrap() = message;
    }

    fn log_lines(&self) -> Vec<String> {
        self.logs.lock().unwrap().clone()
    }

    fn wait_or_quit(&self, duration: Duration) -> bool {
        if self.quit.load(Ordering::Relaxed) {
            return true;
        }
        let guard = self.wake_lock.lock().unwrap();
        if self.quit.load(Ordering::Relaxed) {
            return true;
        }
        let _ = self.wake.wait_timeout(guard, duration).unwrap();
        self.quit.load(Ordering::Relaxed)
    }

    fn shutdown(&self) {
        self.quit.store(true, Ordering::Relaxed);
        self.wake.notify_all();
    }

    fn location(&self, ip: std::net::Ipv4Addr) -> String {
        format!(
            "LOCATION: http://{ip}:{}/Description.xml\r\nCACHE-CONTROL: max-age=1800\r\nSERVER: Windows/10 UPnP/1.0 Macast/1.1\r\n",
            self.port
        )
    }
    fn home(&self) -> String {
        format!("http://127.0.0.1:{}/", self.port)
    }
    fn api(self: &Arc<Self>, path: &str, body: &str) -> Result<Value> {
        let input: Value = if body.is_empty() {
            json!({})
        } else {
            serde_json::from_str(body)?
        };
        let param = |key: &str| input[key].as_str().unwrap_or("");
        match path {
            "/api/state" => {
                let config = self.config.lock().unwrap().clone();
                let resolved = player::resolve(&config).ok();
                let media = self.player.lock().unwrap().media.clone();
                let floe = self.floe.lock().unwrap().clone();
                let history = self.history.lock().unwrap().clone();
                let devices = self.devices.lock().unwrap().clone();
                let network = self.network.lock().unwrap().clone();
                let error = self.error.lock().unwrap().clone();
                return Ok(
                    json!({"version":VERSION,"config":config,"player":resolved,"media":media,"floe":floe,"history":history,"devices":devices,"network":network,"error":error}),
                );
            }
            "/api/floe/status" => return Ok(self.floe.lock().unwrap().clone()),
            "/api/floe/history" => return Ok(json!(*self.history.lock().unwrap())),
            "/api/log" => {
                return Ok(json!({
                    "lines": self.log_lines(),
                    "path": self.log_path.to_string_lossy(),
                }));
            }
            "/api/diagnostics" => {
                let config = self.config.lock().unwrap().clone();
                let network = self.network.lock().unwrap().clone();
                let floe_state = self
                    .floe
                    .lock()
                    .unwrap()
                    .get("state")
                    .cloned()
                    .unwrap_or(Value::Null);
                return Ok(json!({
                    "version": VERSION,
                    "port": self.port,
                    "network": network,
                    "player": player::resolve(&config).ok(),
                    "floe": floe_state,
                    "log_path": self.log_path.to_string_lossy(),
                    "recent_logs": self.log_lines(),
                }));
            }
            "/api/floe/clear" => self.history.lock().unwrap().clear(),
            "/api/cast/devices" => {
                let devices = network::discover(self).map_err(|error| {
                    self.set_error(format!("设备搜索失败: {error}"));
                    error
                })?;
                return Ok(json!(devices));
            }
            "/api/cast/control" => {
                let device = self
                    .devices
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|d| d.id == param("id"))
                    .cloned()
                    .context("请先搜索并选择设备")?;
                device.control(param("action"), param("url"), param("title"))?;
            }
            "/api/local" => {
                let config = self.config.lock().unwrap().clone();
                let mut player = self.player.lock().unwrap();
                if param("action") == "Cast" {
                    player.load(self, &config, param("url"), param("title"), "")?;
                } else {
                    player.control(
                        self,
                        &config,
                        param("action"),
                        input["value"].as_u64().unwrap_or(0),
                    )?;
                }
            }
            "/api/config" => {
                let config = validate_config(serde_json::from_value(input.clone())?, &self.id)?;
                save(&self.dir, &config).map_err(|error| {
                    self.set_error(format!("设置保存失败: {error}"));
                    error
                })?;
                *self.config.lock().unwrap() = config;
                self.refresh.store(true, Ordering::Relaxed);
            }
            "/api/system" => windows::integration(param("action"))?,
            "/api/dismiss" => self.error.lock().unwrap().clear(),
            _ => bail!("接口不存在"),
        }
        Ok(json!({"ok":true}))
    }
    fn handle(self: &Arc<Self>, req: &mut Request) -> Result<Reply> {
        let peer = req.remote_addr().context("未知客户端")?.ip();
        let path = req.url().split('?').next().unwrap().to_string();
        let local = peer.is_loopback();
        if path == "/" || path.starts_with("/api/") {
            ensure!(local, "仅允许本机访问");
            if path == "/" {
                return Ok(reply(
                    200,
                    "text/html; charset=utf-8",
                    include_str!("../assets/index.html"),
                ));
            }
            let method = req.method().as_str();
            let read = matches!(
                path.as_str(),
                "/api/state"
                    | "/api/floe/status"
                    | "/api/floe/history"
                    | "/api/log"
                    | "/api/diagnostics"
            );
            ensure!(
                (read && method == "GET") || (method == "POST" && header(req, "X-Macast") == "1"),
                "请求无效"
            );
        } else {
            ensure!(
                peer.is_loopback() || matches!(peer,std::net::IpAddr::V4(ip) if ip.is_private()),
                "仅限局域网"
            );
        }
        let mut body = String::new();
        req.as_reader().take(524289).read_to_string(&mut body)?;
        ensure!(body.len() <= 524288, "数据过大");
        if path.starts_with("/api/") {
            return Ok(reply(
                200,
                "application/json",
                self.api(&path, &body)?.to_string(),
            ));
        }
        Ok(protocol::route(self, req, &path, &body))
    }
}
fn run(args: &[String]) -> Result<()> {
    let has = |key: &str| args.iter().any(|s| s == key);
    if has("--version") {
        println!("Macast {VERSION}");
        return Ok(());
    }
    if has("--install-start-menu") {
        return windows::integration("install");
    }
    if has("--remove-start-menu") {
        return windows::integration("remove");
    }
    if has("--floe-cli") {
        let data = floe::snapshot()?;
        if has("--json") || has("--all") {
            println!("{data}")
        } else {
            println!("{}", data["url"].as_str().unwrap_or(""))
        }
        return Ok(());
    }
    let test = has("--loopback");
    let dir = if test {
        base().join("test-profile")
    } else {
        PathBuf::from(std::env::var_os("LOCALAPPDATA").context("未找到用户目录")?)
            .join("MacastRust")
    };
    fs::create_dir_all(&dir)?;
    if !test && !windows::instance()? {
        let port = fs::read_to_string(dir.join("port"))?.parse::<u16>()?;
        windows::open(&format!("http://127.0.0.1:{port}/"));
        return Ok(());
    }
    let config = match fs::read(dir.join("settings.json")) {
        Ok(bytes) => serde_json::from_slice::<Config>(&bytes)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let c = Config::default();
            save(&dir, &c)?;
            c
        }
        Err(e) => return Err(e.into()),
    };
    let config_id = config.id.clone();
    let config = validate_config(config, &config_id)?;
    let host = if test { "127.0.0.1" } else { "0.0.0.0" };
    let server = Arc::new(
        tiny_http::Server::http((host, if test { 0 } else { 17680 }))
            .or_else(|_| tiny_http::Server::http((host, 0)))
            .map_err(|e| anyhow!("{e}"))?,
    );
    let port = server.server_addr().to_ip().unwrap().port();
    fs::write(dir.join("port"), port.to_string())?;
    let log_path = dir.join("macast.log");
    let app = Arc::new(App {
        port,
        id: config.id.clone(),
        dir,
        config: Mutex::new(config),
        player: Default::default(),
        devices: Default::default(),
        subs: Default::default(),
        history: Default::default(),
        floe: Default::default(),
        network: Mutex::new(if test {
            "本机测试".into()
        } else {
            "正在监听".into()
        }),
        error: Default::default(),
        logs: Mutex::new(Vec::new()),
        log_file_lock: Mutex::new(()),
        log_path,
        wake_lock: Mutex::new(()),
        wake: Condvar::new(),
        quit: Default::default(),
        refresh: Default::default(),
        scanning: Default::default(),
    });
    app.log("INFO", format!("Macast {VERSION} started on port {port}"));
    let mut workers = Vec::new();
    for _ in 0..4 {
        let app = app.clone();
        let server = server.clone();
        workers.push(thread::spawn(move || {
            while !app.quit.load(Ordering::Relaxed) {
                let Ok(Some(mut req)) = server.recv_timeout(Duration::from_millis(250)) else {
                    continue;
                };
                let request_path = req.url().split('?').next().unwrap_or("/").to_owned();
                let method = req.method().as_str().to_owned();
                let response = app.handle(&mut req).unwrap_or_else(|e| {
                    app.log("WARN", format!("HTTP {method} {request_path}: {e}"));
                    reply(
                        400,
                        "application/json",
                        json!({"error":e.to_string()}).to_string(),
                    )
                });
                let _ = req.respond(response);
            }
        }));
    }
    let shared = app.clone();
    let events_job = thread::spawn(move || protocol::events(shared));
    let mut background_jobs = vec![events_job];
    let mut listener = None;
    if !test {
        let shared = app.clone();
        listener = Some(thread::spawn(move || {
            if let Err(e) = network::advertise(shared.clone()) {
                *shared.network.lock().unwrap() = format!("发现服务异常 · {e}");
                shared.set_error(format!("SSDP 服务异常: {e}"));
            }
        }));
        let shared = app.clone();
        background_jobs.push(thread::spawn(move || floe::watch(shared)));
    }
    if has("--cli") || test {
        println!("{}", app.home());
        loop {
            if app.wait_or_quit(Duration::from_secs(3600)) {
                break;
            }
        }
    } else {
        let tray_result = windows::tray(app.clone(), has("--background"));
        app.shutdown();
        if let Ok(mut player) = app.player.lock() {
            player.stop();
        }
        if let Some(job) = listener {
            let _ = job.join();
        }
        for job in background_jobs {
            let _ = job.join();
        }
        for worker in workers {
            let _ = worker.join();
        }
        return tray_result;
    }
    app.shutdown();
    if let Ok(mut player) = app.player.lock() {
        player.stop();
    }
    if let Some(job) = listener {
        let _ = job.join();
    }
    for job in background_jobs {
        let _ = job.join();
    }
    for worker in workers {
        let _ = worker.join();
    }
    Ok(())
}
fn main() {
    let args = std::env::args().collect::<Vec<_>>();
    let cli = args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--cli" | "--loopback" | "--version" | "--floe-cli"
        )
    });
    if cli {
        unsafe {
            windows_sys::Win32::System::Console::AttachConsole(u32::MAX);
        }
    }
    if let Err(e) = run(&args) {
        if cli {
            eprintln!("{e:#}")
        } else {
            windows::message(&format!("{e:#}"))
        }
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_validation_keeps_identity_and_normalizes_auto_path() -> Result<()> {
        let mut config = Config::default();
        config.name = "测试设备".into();
        config.path = "C:\\does-not-need-to-exist.exe".into();
        let validated = validate_config(config, "uuid:stable")?;
        assert_eq!(validated.id, "uuid:stable");
        assert!(validated.path.is_empty());
        Ok(())
    }

    #[test]
    fn save_replaces_an_existing_settings_file() -> Result<()> {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("work")
            .join(format!("macast-v11-{}", uuid()));
        fs::create_dir_all(&directory)?;
        fs::write(directory.join("settings.json"), b"{\"old\":true}")?;
        let config = Config::default();
        save(&directory, &config)?;
        let loaded: Config = serde_json::from_slice(&fs::read(directory.join("settings.json"))?)?;
        let _ = fs::remove_dir_all(&directory);
        assert_eq!(loaded.name, config.name);
        Ok(())
    }

    #[test]
    fn media_url_rejects_non_http_schemes() {
        assert!(media_url("file:///C:/video.mp4").is_err());
        assert!(media_url("javascript:alert(1)").is_err());
        assert!(media_url("https://example.test/video.mp4").is_ok());
    }
}
