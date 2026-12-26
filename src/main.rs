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
    fs,
    io::{Read, Write},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
use tiny_http::Request;
const HIDDEN: u32 = 0x08000000;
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
    quit: AtomicBool,
    refresh: AtomicBool,
    scanning: Mutex<()>,
}
fn save(dir: &std::path::Path, config: &Config) -> Result<()> {
    fs::write(dir.join("settings.tmp"), serde_json::to_vec_pretty(config)?)?;
    fs::rename(dir.join("settings.tmp"), dir.join("settings.json"))?;
    Ok(())
}
impl App {
    fn location(&self, ip: std::net::Ipv4Addr) -> String {
        format!(
            "LOCATION: http://{ip}:{}/Description.xml\r\nCACHE-CONTROL: max-age=1800\r\nSERVER: Windows/10 UPnP/1.0 Macast/1.0\r\n",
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
                return Ok(
                    json!({"version":"1.0","config":config,"player":resolved,"media":media,"floe":*self.floe.lock().unwrap(),"history":*self.history.lock().unwrap(),"devices":*self.devices.lock().unwrap(),"network":*self.network.lock().unwrap(),"error":*self.error.lock().unwrap()}),
                );
            }
            "/api/floe/status" => return Ok(self.floe.lock().unwrap().clone()),
            "/api/floe/history" => return Ok(json!(*self.history.lock().unwrap())),
            "/api/floe/clear" => self.history.lock().unwrap().clear(),
            "/api/cast/devices" => return Ok(json!(network::discover(self)?)),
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
                let mut player = self.player.lock().unwrap();
                if param("action") == "Cast" {
                    player.load(self, param("url"), param("title"), "")?;
                } else {
                    player.control(self, param("action"), input["value"].as_u64().unwrap_or(0))?;
                }
            }
            "/api/config" => {
                let mut config: Config = serde_json::from_value(input)?;
                config.id = self.id.clone();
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
                }
                if !config.path.is_empty() {
                    let path = PathBuf::from(&config.path);
                    ensure!(
                        path.is_absolute()
                            && path.is_file()
                            && config.path.to_lowercase().ends_with(".exe"),
                        "请填写播放器 exe 完整路径"
                    );
                }
                let mut current = self.config.lock().unwrap();
                save(&self.dir, &config)?;
                *current = config;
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
        let local = peer.is_loopback() && header(req, "Host") == format!("127.0.0.1:{}", self.port);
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
                "/api/state" | "/api/floe/status" | "/api/floe/history"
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
        println!("Macast 1.0");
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
    let host = if test { "127.0.0.1" } else { "0.0.0.0" };
    let server = Arc::new(
        tiny_http::Server::http((host, if test { 0 } else { 17680 }))
            .or_else(|_| tiny_http::Server::http((host, 0)))
            .map_err(|e| anyhow!("{e}"))?,
    );
    let port = server.server_addr().to_ip().unwrap().port();
    fs::write(dir.join("port"), port.to_string())?;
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
        quit: Default::default(),
        refresh: Default::default(),
        scanning: Default::default(),
    });
    for _ in 0..4 {
        let app = app.clone();
        let server = server.clone();
        thread::spawn(move || {
            for mut req in server.incoming_requests() {
                let response = app.handle(&mut req).unwrap_or_else(|e| {
                    reply(
                        400,
                        "application/json",
                        json!({"error":e.to_string()}).to_string(),
                    )
                });
                let _ = req.respond(response);
            }
        });
    }
    let shared = app.clone();
    thread::spawn(move || protocol::events(shared));
    let mut listener = None;
    if !test {
        let shared = app.clone();
        listener = Some(thread::spawn(move || {
            if let Err(e) = network::advertise(shared.clone()) {
                *shared.network.lock().unwrap() = format!("发现服务异常 · {e}")
            }
        }));
        let shared = app.clone();
        thread::spawn(move || floe::watch(shared));
    }
    if has("--cli") || test {
        println!("{}", app.home());
        loop {
            thread::park();
        }
    }
    windows::tray(app.clone(), has("--background"))?;
    app.quit.store(true, Ordering::Relaxed);
    if let Some(job) = listener {
        let _ = job.join();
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
