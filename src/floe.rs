use super::*;
use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStdout, Stdio};
struct Reader {
    child: Child,
    output: BufReader<ChildStdout>,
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
        let output = BufReader::new(child.stdout.take().unwrap());
        Ok(Self { child, output })
    }
    fn poll(&mut self) -> Result<Value> {
        writeln!(self.child.stdin.as_mut().unwrap(), "poll")?;
        let mut line = String::new();
        self.output.read_line(&mut line)?;
        Ok(serde_json::from_str(&line)?)
    }
}
impl Drop for Reader {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
pub fn snapshot() -> Result<Value> {
    Reader::new()?.poll()
}
pub fn watch(app: Arc<App>) {
    let mut reader = None;
    let mut previous = String::new();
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
                json!({"state":"error","error":e.to_string()})
            })
        };
        let url = data["url"].as_str().unwrap_or_default();
        if data["state"] == "playing" && !url.is_empty() && previous != url {
            previous = url.to_owned();
            {
                let mut list = app.history.lock().unwrap();
                list.retain(|m| m["url"] != url);
                list.insert(0, data["streams"][0].clone());
                list.truncate(50);
            }
            if config.auto_copy
                && let Err(e) = copy(url)
            {
                *app.error.lock().unwrap() = e.to_string();
            }
        }
        if reader.is_none() {
            previous.clear();
        }
        *app.floe.lock().unwrap() = data;
        thread::sleep(Duration::from_millis(if reader.is_some() {
            config.interval
        } else {
            3000
        }));
    }
}
