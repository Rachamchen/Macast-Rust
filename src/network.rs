use super::*;
use socket2::{Domain, Socket, Type};
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::time::Instant;
use url::Url;
const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const TARGET: &str = "239.255.255.250:1900";
const RENDERER: &str = "urn:schemas-upnp-org:device:MediaRenderer:1";
pub const SERVICES: [&str; 3] = ["AVTransport", "RenderingControl", "ConnectionManager"];
pub fn service(name: &str) -> String {
    format!("urn:schemas-upnp-org:service:{name}:1")
}
pub fn interfaces() -> Vec<Ipv4Addr> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|a| match a.ip() {
            IpAddr::V4(ip) if ip.is_private() => Some(ip),
            _ => None,
        })
        .collect()
}
fn header<'a>(raw: &'a str, name: &str) -> Option<&'a str> {
    raw.lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
}
fn endpoint(addr: &str, peer: IpAddr) -> Result<Url> {
    let url = Url::parse(addr)?;
    ensure!(
        url.scheme() == "http" && url.host_str() == Some(peer.to_string().as_str()),
        "设备地址与来源不匹配"
    );
    Ok(url)
}
pub fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(4))
        .build()
}
fn identities(id: &str) -> Vec<(String, String)> {
    let mut names = vec!["upnp:rootdevice".into(), RENDERER.into()];
    names.extend(SERVICES.map(service));
    let mut pairs = vec![(id.to_owned(), id.to_owned())];
    for name in names {
        pairs.push((name.clone(), format!("{id}::{name}")));
    }
    pairs
}
pub fn advertise(app: Arc<App>) -> Result<()> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, None)?;
    socket.set_reuse_address(true)?;
    socket.bind(&"0.0.0.0:1900".parse::<std::net::SocketAddr>()?.into())?;
    let socket: UdpSocket = socket.into();
    socket.set_read_timeout(Some(Duration::from_secs(1)))?;
    let ids = identities(&app.id);
    let mut next = Instant::now();
    let mut buf = [0; 8192];
    let mut joined = HashSet::new();
    loop {
        let exiting = app.quit.load(Ordering::Relaxed);
        if Instant::now() >= next || exiting || app.refresh.swap(false, Ordering::Relaxed) {
            let ips = interfaces();
            joined.retain(|ip| ips.contains(ip));
            for ip in ips {
                if !joined.contains(&ip) && socket.join_multicast_v4(&GROUP, &ip).is_ok() {
                    joined.insert(ip);
                }
                let Ok(sender) = UdpSocket::bind((ip, 0)) else {
                    continue;
                };
                let status = if exiting { "byebye" } else { "alive" };
                for (name, usn) in &ids {
                    let msg = format!(
                        "NOTIFY * HTTP/1.1\r\nHOST: {TARGET}\r\nNT: {name}\r\nNTS: ssdp:{status}\r\nUSN: {usn}\r\n{}\r\n",
                        app.location(ip)
                    );
                    let _ = sender.send_to(msg.as_bytes(), TARGET);
                }
            }
            if exiting {
                return Ok(());
            }
            *app.network.lock().unwrap() = if joined.is_empty() {
                "未发现可用局域网接口".into()
            } else {
                format!("已监听 {} 个网络接口", joined.len())
            };
            next = Instant::now() + Duration::from_secs(30);
        }
        let (n, peer) = match socket.recv_from(&mut buf) {
            Ok(data) => data,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) =>
            {
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        let raw = String::from_utf8_lossy(&buf[..n]);
        if !raw.starts_with("M-SEARCH ") || !matches!(peer.ip(),IpAddr::V4(ip) if ip.is_private()) {
            continue;
        }
        let Some(st) = header(&raw, "ST") else {
            continue;
        };
        let sender = UdpSocket::bind("0.0.0.0:0")?;
        if sender.connect(peer).is_err() {
            continue;
        }
        let IpAddr::V4(ip) = sender.local_addr()?.ip() else {
            continue;
        };
        for (name, usn) in &ids {
            if st == "ssdp:all" || st.eq_ignore_ascii_case(name) {
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nEXT:\r\nST: {name}\r\nUSN: {usn}\r\n{}\r\n",
                    app.location(ip)
                );
                let _ = sender.send(reply.as_bytes());
            }
        }
    }
}
#[derive(Clone, Serialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    control: String,
    kind: String,
}
fn describe(location: &Url, peer: IpAddr, xml: &str) -> Result<Device> {
    let doc = roxmltree::Document::parse(xml)?;
    let value = |tag: &str| {
        doc.descendants()
            .find(|n| n.has_tag_name(tag))
            .and_then(|n| n.text())
            .unwrap_or("")
            .trim()
    };
    let base = if value("URLBase").is_empty() {
        location.clone()
    } else {
        endpoint(value("URLBase"), peer)?
    };
    for node in doc.descendants().filter(|n| n.has_tag_name("service")) {
        let field = |tag: &str| {
            node.children()
                .find(|n| n.has_tag_name(tag))
                .and_then(|n| n.text())
                .unwrap_or("")
                .trim()
        };
        let kind = field("serviceType");
        if kind.starts_with("urn:schemas-upnp-org:service:AVTransport:")
            && !field("controlURL").is_empty()
        {
            let control = endpoint(base.join(field("controlURL"))?.as_str(), peer)?.to_string();
            let id = if value("UDN").is_empty() {
                control.clone()
            } else {
                value("UDN").into()
            };
            return Ok(Device {
                id,
                name: value("friendlyName").into(),
                control,
                kind: kind.into(),
            });
        }
    }
    bail!("设备缺少 AVTransport")
}
fn search(ip: Ipv4Addr) -> Result<Vec<Url>> {
    let sock = UdpSocket::bind((ip, 0))?;
    sock.set_read_timeout(Some(Duration::from_millis(150)))?;
    for st in [RENDERER, "ssdp:all"] {
        sock.send_to(format!("M-SEARCH * HTTP/1.1\r\nHOST: {TARGET}\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: {st}\r\n\r\n").as_bytes(),TARGET)?;
    }
    let mut urls = vec![];
    let start = Instant::now();
    let mut buf = [0; 8192];
    while start.elapsed() < Duration::from_millis(1700) {
        if let Ok((n, peer)) = sock.recv_from(&mut buf) {
            if let Some(loc) = header(&String::from_utf8_lossy(&buf[..n]), "LOCATION") {
                if let Ok(url) = endpoint(loc, peer.ip()) {
                    urls.push(url);
                }
            }
        }
    }
    Ok(urls)
}
pub fn discover(app: &App) -> Result<Vec<Device>> {
    let _scan = app.scanning.try_lock().map_err(|_| anyhow!("正在扫描"))?;
    let jobs: Vec<_> = interfaces()
        .into_iter()
        .map(|ip| thread::spawn(move || search(ip)))
        .collect();
    let urls: HashSet<_> = jobs
        .into_iter()
        .filter_map(|job| job.join().ok()?.ok())
        .flatten()
        .collect();
    let mut found = vec![];
    for chunk in urls.into_iter().take(48).collect::<Vec<_>>().chunks(8) {
        let jobs: Vec<_> = chunk
            .iter()
            .cloned()
            .map(|url| {
                thread::spawn(move || -> Result<Device> {
                    let mut body = String::new();
                    agent()
                        .get(url.as_str())
                        .call()?
                        .into_reader()
                        .take(512 * 1024)
                        .read_to_string(&mut body)?;
                    describe(&url, url.host_str().unwrap().parse()?, &body)
                })
            })
            .collect();
        for job in jobs {
            if let Ok(Ok(d)) = job.join() {
                if d.id != app.id && !found.iter().any(|x: &Device| x.id == d.id) {
                    found.push(d);
                }
            }
        }
    }
    *app.devices.lock().unwrap() = found.clone();
    Ok(found)
}
pub fn envelope(kind: &str, action: &str, args: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/"><s:Body><u:{action} xmlns:u="{kind}">{args}</u:{action}></s:Body></s:Envelope>"#
    )
}
impl Device {
    fn send(&self, action: &str, args: &str) -> Result<()> {
        let body = envelope(
            &self.kind,
            action,
            &format!("<InstanceID>0</InstanceID>{args}"),
        );
        let resp = agent()
            .post(&self.control)
            .set("Content-Type", "text/xml; charset=utf-8")
            .set("SOAPAction", &format!("\"{}#{action}\"", self.kind))
            .send_string(&body)?;
        ensure!(resp.status() == 200, "设备响应 {}", resp.status());
        Ok(())
    }
    pub fn control(&self, action: &str, url: &str, title: &str) -> Result<()> {
        match action {
            "Cast" => {
                let path = media_url(url)?.path().to_ascii_lowercase();
                let (class, mime) = match path.rsplit('.').next().unwrap_or("") {
                    "mp3" => ("audioItem", "audio/mpeg"),
                    "flac" => ("audioItem", "audio/flac"),
                    "jpg" | "jpeg" => ("imageItem", "image/jpeg"),
                    "png" => ("imageItem", "image/png"),
                    "m3u8" => ("videoItem", "application/vnd.apple.mpegurl"),
                    "mkv" => ("videoItem", "video/x-matroska"),
                    _ => ("videoItem", "video/mp4"),
                };
                let uri = escape(url);
                let meta = format!(
                    r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:upnp="urn:schemas-upnp-org:metadata-1-0/upnp/"><item id="0" parentID="-1" restricted="1"><dc:title>{}</dc:title><upnp:class>object.item.{class}</upnp:class><res protocolInfo="http-get:*:{mime}:*">{uri}</res></item></DIDL-Lite>"#,
                    escape(title)
                );
                self.send(
                    "SetAVTransportURI",
                    &format!(
                        "<CurrentURI>{uri}</CurrentURI><CurrentURIMetaData>{}</CurrentURIMetaData>",
                        escape(&meta)
                    ),
                )?;
                self.send("Play", "<Speed>1</Speed>")
            }
            "Play" => self.send(action, "<Speed>1</Speed>"),
            "Pause" | "Stop" => self.send(action, ""),
            _ => bail!("未知操作"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cast_sequence_and_xml() -> Result<()> {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let location = Url::parse(&format!("http://{}/device/info.xml", server.server_addr()))?;
        let peer = "127.0.0.1".parse()?;
        let xml = r#"<root><device><friendlyName>电视 &amp; 音响</friendlyName><UDN>uuid:tv</UDN>
        <serviceList><service><serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType>
        <controlURL>../control</controlURL></service></serviceList></device></root>"#;
        let tv = describe(&location, peer, xml)?;
        assert_eq!(tv.name, "电视 & 音响");
        assert!(
            describe(
                &location,
                peer,
                &xml.replace("../control", "http://192.168.1.2/control")
            )
            .is_err()
        );
        let url = "https://example.test/video.mp4?a=1&b=2";
        let receiver = thread::spawn(move || {
            for action in ["SetAVTransportURI", "Play", "Pause", "Stop"] {
                let mut req = server
                    .recv_timeout(Duration::from_secs(4))
                    .unwrap()
                    .unwrap();
                assert_eq!(req.url(), "/control");
                let mut data = String::new();
                req.as_reader().read_to_string(&mut data).unwrap();
                let doc = roxmltree::Document::parse(&data).unwrap();
                assert!(doc.descendants().any(|n| n.has_tag_name(action)));
                if action == "SetAVTransportURI" {
                    let metadata = doc
                        .descendants()
                        .find(|n| n.has_tag_name("CurrentURIMetaData"))
                        .unwrap()
                        .text()
                        .unwrap();
                    let didl = roxmltree::Document::parse(metadata).unwrap();
                    assert_eq!(
                        didl.descendants()
                            .find(|n| n.has_tag_name("res"))
                            .unwrap()
                            .text(),
                        Some(url)
                    );
                }
                req.respond(tiny_http::Response::from_string("OK")).unwrap();
            }
        });
        for action in ["Cast", "Pause", "Stop"] {
            tv.control(action, url, "A & B <1>")?;
        }
        receiver.join().unwrap();
        Ok(())
    }
}
