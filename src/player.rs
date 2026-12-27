use super::*;
use std::os::windows::io::AsRawHandle;
use std::process::Child;

pub fn find(name: &str, custom: &str) -> Option<PathBuf> {
    if !custom.is_empty() {
        let path = PathBuf::from(custom);
        return path.is_file().then_some(path);
    }
    let files: &[&str] = match name {
        "mpv" => &["mpv.exe", "mpv/mpv.exe"],
        "pot" => &[
            "PotPlayerMini64.exe",
            "PotPlayerMini.exe",
            "DAUM/PotPlayer/PotPlayerMini64.exe",
            "DAUM/PotPlayer/PotPlayerMini.exe",
        ],
        "floe" => &[
            "floe-player.exe",
            "floe.exe",
            "Microsoft/WindowsApps/floe-player.exe",
        ],
        _ => return None,
    };
    let mut dirs = vec![base()];
    for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Some(dir) = std::env::var_os(var) {
            dirs.push(dir.into());
        }
    }
    dirs.extend(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .filter(|p| p.is_absolute()),
    );
    dirs.into_iter()
        .find_map(|p| files.iter().map(|f| p.join(f)).find(|f| f.is_file()))
}
pub fn resolve(config: &Config) -> Result<(String, PathBuf)> {
    if config.player == "auto" {
        for name in ["mpv", "floe", "pot"] {
            if let Some(path) = find(name, "") {
                return Ok((name.into(), path));
            }
        }
    } else if let Some(path) = find(&config.player, &config.path) {
        return Ok((config.player.clone(), path));
    }
    bail!("找不到播放器，请在设置中指定播放器路径")
}
#[derive(Serialize, Clone)]
pub struct Media {
    pub url: String,
    pub title: String,
    pub meta: String,
    pub state: String,
    pub position: u64,
    pub duration: u64,
    pub volume: u32,
    pub mute: bool,
    pub backend: String,
}
impl Default for Media {
    fn default() -> Self {
        Self {
            url: String::new(),
            title: String::new(),
            meta: String::new(),
            state: "STOPPED".into(),
            position: 0,
            duration: 0,
            volume: 100,
            mute: false,
            backend: String::new(),
        }
    }
}
#[derive(Default)]
pub struct Player {
    pub media: Media,
    child: Option<Child>,
    pipe: Option<std::sync::mpsc::SyncSender<Value>>,
    session: String,
}
impl Player {
    pub fn stop(&mut self) {
        self.session.clear();
        self.pipe = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.media.state = "STOPPED".into();
        self.media.position = 0;
    }
    fn send(&mut self, cmd: Value) -> Result<()> {
        let file = self
            .pipe
            .as_mut()
            .ok_or_else(|| anyhow!("当前播放器不支持此控制，请使用 MPV"))?;
        file.try_send(cmd)
            .map_err(|_| anyhow!("播放器连接繁忙或已关闭"))?;
        Ok(())
    }
    pub fn load(
        &mut self,
        app: &Arc<App>,
        config: &Config,
        url: &str,
        title: &str,
        meta: &str,
    ) -> Result<()> {
        media_url(url)?;
        let (name, path) = resolve(config)?;
        self.stop();
        let session = uuid();
        let pipe = format!(r"\\.\pipe\macast-{session}");
        let mut cmd = Command::new(path);
        if name == "mpv" {
            cmd.arg(format!("--input-ipc-server={pipe}")).args([
                "--no-terminal",
                "--no-ytdl",
                "--no-config",
                "--",
            ]);
        }
        let child = cmd.arg(url).spawn()?;
        self.child = Some(child);
        self.session = session.clone();
        self.media = Media {
            url: url.into(),
            title: title.into(),
            meta: meta.into(),
            backend: name.clone(),
            state: "PLAYING".into(),
            volume: self.media.volume,
            mute: self.media.mute,
            ..Default::default()
        };
        app.error.lock().unwrap().clear();
        if name == "mpv" {
            let shared = app.clone();
            thread::spawn(move || {
                for _ in 0..100 {
                    if shared.quit.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Ok(file) = fs::OpenOptions::new().read(true).write(true).open(&pipe) {
                        let (writer, commands) = std::sync::mpsc::sync_channel(128);
                        {
                            let mut player = shared.player.lock().unwrap();
                            if player.session != session {
                                return;
                            }
                            player.pipe = Some(writer);
                            for (i, key) in [
                                "time-pos",
                                "duration",
                                "pause",
                                "volume",
                                "mute",
                                "media-title",
                            ]
                            .iter()
                            .enumerate()
                            {
                                let _ = player.send(json!(["observe_property", i, key]));
                            }
                            let media = player.media.clone();
                            for (key, val) in [
                                ("volume", json!(media.volume)),
                                ("mute", json!(media.mute)),
                                ("pause", json!(media.state == "PAUSED_PLAYBACK")),
                            ] {
                                let _ = player.send(json!(["set_property", key, val]));
                            }
                            if media.position > 0 {
                                let _ =
                                    player.send(json!(["seek", media.position, "absolute+exact"]));
                            }
                        }
                        if let Err(e) = pump(&shared, &session, file, commands) {
                            let mut player = shared.player.lock().unwrap();
                            if player.session == session {
                                player.pipe = None;
                                let message = format!("MPV 通信中断 · {e}");
                                drop(player);
                                shared.set_error(message);
                            }
                        }
                        return;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                let mut player = shared.player.lock().unwrap();
                if player.session == session {
                    player.stop();
                    drop(player);
                    shared.set_error("MPV IPC 在启动后未连接，请检查播放器版本或管道权限");
                }
            });
        }
        Ok(())
    }
    fn update(&mut self, event: &Value) {
        let data = &event["data"];
        if data.is_null() {
            return;
        }
        let number = data.as_f64().unwrap_or_default();
        match event["name"].as_str().unwrap_or_default() {
            "time-pos" => self.media.position = number.max(0.).round() as u64,
            "duration" => self.media.duration = number.max(0.).round() as u64,
            "volume" => self.media.volume = number.clamp(0., 100.).round() as u32,
            "mute" => self.media.mute = data == true,
            "pause" => {
                self.media.state = if data == true {
                    "PAUSED_PLAYBACK"
                } else {
                    "PLAYING"
                }
                .into()
            }
            "media-title" => self.media.title = data.as_str().unwrap_or("").into(),
            _ => (),
        }
    }
    pub fn check(&mut self, app: &App) {
        if let Some(status) = self
            .child
            .as_mut()
            .and_then(|c| c.try_wait().ok().flatten())
        {
            if !status.success() {
                app.set_error(format!(
                    "播放器退出（{}），请检查链接、网络或媒体格式",
                    status
                ));
            }
            self.child = None;
            self.stop();
        }
    }
    pub fn control(
        &mut self,
        app: &Arc<App>,
        config: &Config,
        action: &str,
        value: u64,
    ) -> Result<()> {
        if action == "Stop" {
            self.stop();
            return Ok(());
        }
        if self.media.state == "STOPPED" && matches!(action, "Pause" | "Seek") {
            bail!("请先开始播放")
        }
        if action == "Play" && self.media.state == "STOPPED" {
            let m = self.media.clone();
            return self.load(app, config, &m.url, &m.title, &m.meta);
        }
        if action == "Play" && self.media.state == "PLAYING" {
            return Ok(());
        }
        ensure!(
            self.media.backend == "mpv" || self.media.state == "STOPPED",
            "仅 MPV 支持此操作"
        );
        let cmd = match action {
            "Play" | "Pause" => json!(["set_property", "pause", action == "Pause"]),
            "Seek" => json!(["seek", value, "absolute+exact"]),
            "SetVolume" => json!(["set_property", "volume", value.min(100)]),
            "SetMute" => json!(["set_property", "mute", value != 0]),
            _ => bail!("未知操作"),
        };
        if self.pipe.is_some() {
            self.send(cmd)?;
        }
        match action {
            "Play" => self.media.state = "PLAYING".into(),
            "Pause" => self.media.state = "PAUSED_PLAYBACK".into(),
            "Seek" => self.media.position = value,
            "SetVolume" => self.media.volume = value.min(100) as u32,
            "SetMute" => self.media.mute = value != 0,
            _ => (),
        }
        Ok(())
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop();
    }
}

// Windows serializes synchronous I/O on duplicated pipe handles. Keep both
// directions on one worker, and never hold the state lock during pipe I/O.
fn pump(
    app: &App,
    session: &str,
    mut file: fs::File,
    commands: std::sync::mpsc::Receiver<Value>,
) -> Result<()> {
    use std::ptr::null_mut;
    use std::sync::mpsc::RecvTimeoutError;
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;
    let mut pending = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match commands.recv_timeout(Duration::from_millis(75)) {
            Ok(cmd) => writeln!(file, "{}", json!({"command":cmd}))?,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Err(RecvTimeoutError::Timeout) => (),
        }
        let mut available = 0;
        if unsafe {
            PeekNamedPipe(
                file.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                &mut available,
                null_mut(),
            )
        } == 0
        {
            return Ok(());
        }
        if available == 0 {
            continue;
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        pending.extend_from_slice(&buf[..n]);
        ensure!(pending.len() < 1024 * 1024, "MPV 消息过长");
        while let Some(end) = pending.iter().position(|&x| x == b'\n') {
            let record = serde_json::from_slice::<Value>(&pending[..end]);
            pending.drain(..=end);
            if let Ok(event) = record {
                let mut player = app.player.lock().unwrap();
                if player.session != session {
                    return Ok(());
                }
                player.update(&event);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observed_numbers_are_clamped_to_safe_ranges() {
        let mut player = Player::default();
        player.update(&json!({"name":"volume","data":-20}));
        player.update(&json!({"name":"duration","data":-2}));
        assert_eq!(player.media.volume, 0);
        assert_eq!(player.media.duration, 0);
        player.update(&json!({"name":"volume","data":140}));
        assert_eq!(player.media.volume, 100);
    }

    #[test]
    fn custom_player_path_must_exist() {
        assert!(find("mpv", "C:\\missing\\mpv.exe").is_none());
    }
}
