use super::*;
use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;
struct Reader {
    child: Child,
    input: ChildStdin,
    output: Receiver<String>,
    output_thread: Option<JoinHandle<()>>,
}
impl Reader {
    fn new() -> Result<Self> {
        let dir = base().join("Floe");
        let mut child = Command::new(dir.join("python.exe"))
            .arg("-B")
            .arg(dir.join("floe_reader.py"))
            .creation_flags(HIDDEN)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("缺少 Floe 兼容组件")?;
        let input = child.stdin.take().context("Floe 读取器没有标准输入")?;
        let stdout = child.stdout.take().context("Floe 读取器没有标准输出")?;
        let (sender, output) = mpsc::channel();
        let output_thread = std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) if sender.send(line).is_err() => break,
                    Ok(_) => (),
                }
            }
        });
        Ok(Self {
            child,
            input,
            output,
            output_thread: Some(output_thread),
        })
    }
    fn poll(&mut self) -> Result<Value> {
        ensure!(
            self.child.try_wait()?.is_none(),
            "Floe 兼容组件已退出"
        );
        writeln!(self.input, "poll")?;
        self.input.flush()?;
        let line = self
            .output
            .recv_timeout(Duration::from_secs(3))
            .context("Floe 兼容组件读取超时或已关闭")?;
        Ok(serde_json::from_str(&line)?)
    }
}
impl Drop for Reader {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(thread) = self.output_thread.take() {
            let _ = thread.join();
        }
    }
}
pub fn snapshot() -> Result<Value> {
    Reader::new()?.poll()
}
pub fn watch(app: Arc<App>) {
    let mut reader = None;
    let mut previous = String::new();
    let mut last_error = String::new();
    while !app.quit.load(Ordering::Relaxed) {
        let config = app.config.lock().unwrap().clone();
        let data = if !config.watch || !windows::floe_running() {
            reader = None;
            json!({"state":if config.watch{"not_running"}else{"disabled"}})
        } else {
            let result = (|| -> Result<Value> {
                if reader.is_none() {
                    reader = Some(Reader::new()?);
                }
                reader.as_mut().unwrap().poll()
            })();
            result.unwrap_or_else(|e| {
                reader = None;
                let message = e.to_string();
                if message != last_error {
                    last_error = message.clone();
                    app.log("WARN", format!("Floe 读取失败: {message}"));
                }
                json!({"state":"error","error":message})
            })
        };
        if data["state"] != "error" {
            last_error.clear();
        }
        let url = data["url"].as_str().unwrap_or_default();
        if data["state"] == "playing" && !url.is_empty() && previous != url {
            previous = url.to_owned();
            if let Some(stream) = data
                .get("streams")
                .and_then(Value::as_array)
                .and_then(|streams| streams.first())
                .cloned()
            {
                let mut list = app.history.lock().unwrap();
                list.retain(|m| m["url"] != url);
                list.insert(0, stream);
                list.truncate(50);
            } else {
                app.log("WARN", "Floe 返回播放状态但没有可用流信息");
            }
            if config.auto_copy
                && let Err(e) = copy(url)
            {
                app.set_error(format!("复制 Floe 链接失败: {e}"));
            }
        }
        if reader.is_none() {
            previous.clear();
        }
        *app.floe.lock().unwrap() = data;
        if app.wait_or_quit(Duration::from_millis(if reader.is_some() {
            config.interval
        } else {
            3000
        })) {
            break;
        }
    }
}
