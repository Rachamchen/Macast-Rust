use super::*;
use network::{SERVICES, service};
use player::Media;
use std::{net::IpAddr, time::Instant};
use tiny_http::{Header, Request, Response};
pub type Reply = Response<std::io::Cursor<Vec<u8>>>;
pub fn reply(status: u16, mime: &str, body: impl Into<String>) -> Reply {
    Response::from_string(body.into())
        .with_status_code(status)
        .with_header(Header::from_bytes("Content-Type", mime).unwrap())
        .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
        .with_header(Header::from_bytes("X-Frame-Options", "DENY").unwrap())
}
pub fn header<'a>(req: &'a Request, name: &str) -> &'a str {
    req.headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
        .unwrap_or("")
}
pub fn description(app: &App) -> String {
    include_str!("../assets/Description.xml")
        .replace("{uuid}", app.id.trim_start_matches("uuid:"))
        .replace("{manufacturer}", "Macast")
        .replace(
            "{manufacturer_url}",
            "https://github.com/Rachamchen/Macast-Rust",
        )
        .replace("{model_name}", "Macast")
        .replace("{model_number}", VERSION)
        .replace("{serial_num}", "1")
        .replace("{model_description}", "Windows DLNA Renderer")
        .replace("{model_url}", "")
        .replace("{header_extra}", "")
        .replace("{service_extra}", "")
        .replace("{friendly_name}", &escape(&app.config.lock().unwrap().name))
}
const SINK: &str = include_str!("../assets/SinkProtocolInfo.csv");
fn clock(t: u64) -> String {
    format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
}
fn parse_time(time: &str) -> Result<u64> {
    let parts = time
        .split('.')
        .next()
        .unwrap()
        .split(':')
        .map(str::parse::<u32>)
        .collect::<Result<Vec<_>, _>>()?;
    ensure!(
        parts.len() == 3 && parts[1] < 60 && parts[2] < 60,
        "无效时间"
    );
    Ok(parts[0] as u64 * 3600 + parts[1] as u64 * 60 + parts[2] as u64)
}
fn soap(app: &Arc<App>, kind: &str, body: &str) -> Result<String> {
    let doc = roxmltree::Document::parse(body)?;
    let node = doc
        .descendants()
        .find(|n| n.has_tag_name("Body"))
        .and_then(|b| b.first_element_child())
        .ok_or_else(|| anyhow!("没有命令"))?;
    let arg = |key: &str| {
        node.children()
            .find(|n| n.has_tag_name(key))
            .and_then(|n| n.text())
            .unwrap_or("")
    };
    let action = node.tag_name().name();
    let config = app.config.lock().unwrap().clone();
    let mut player = app.player.lock().unwrap();
    let media = player.media.clone();
    let m = &media;
    let duration = clock(m.duration);
    let pos = clock(m.position);
    let uri = escape(&m.url);
    let meta = escape(&m.meta);
    let args = match (kind, action) {
        ("AVTransport", "SetAVTransportURI") => {
            let metadata = arg("CurrentURIMetaData");
            let title = roxmltree::Document::parse(metadata)
                .ok()
                .and_then(|d| {
                    d.descendants()
                        .find(|n| n.has_tag_name("title"))
                        .and_then(|n| n.text())
                        .map(String::from)
                })
                .unwrap_or_default();
            player.load(app, &config, arg("CurrentURI"), &title, metadata)?;
            String::new()
        }
        ("AVTransport", "Play" | "Pause" | "Stop" | "Seek")
        | ("RenderingControl", "SetVolume" | "SetMute") => {
            let value = match action {
                "Seek" => parse_time(arg("Target"))?,
                "SetVolume" => arg("DesiredVolume").parse()?,
                "SetMute" => u64::from(matches!(arg("DesiredMute"), "1" | "true" | "yes")),
                _ => 0,
            };
            player.control(app, &config, action, value)?;
            String::new()
        }
        ("AVTransport", "GetTransportInfo") => format!("<CurrentTransportState>{}</CurrentTransportState><CurrentTransportStatus>OK</CurrentTransportStatus><CurrentSpeed>1</CurrentSpeed>",m.state),
        ("AVTransport", "GetPositionInfo") => format!("<Track>1</Track><TrackDuration>{duration}</TrackDuration><TrackMetaData>{meta}</TrackMetaData><TrackURI>{uri}</TrackURI><RelTime>{pos}</RelTime><AbsTime>{pos}</AbsTime><RelCount>0</RelCount><AbsCount>0</AbsCount>"),
        ("AVTransport", "GetMediaInfo") => format!("<NrTracks>1</NrTracks><MediaDuration>{duration}</MediaDuration><CurrentURI>{uri}</CurrentURI><CurrentURIMetaData>{meta}</CurrentURIMetaData><NextURI/><NextURIMetaData/><PlayMedium>NETWORK</PlayMedium><RecordMedium>NOT_IMPLEMENTED</RecordMedium><WriteStatus>NOT_IMPLEMENTED</WriteStatus>"),
        ("AVTransport", "GetCurrentTransportActions") => "<Actions>Play,Pause,Stop,Seek</Actions>".into(),
        ("AVTransport", "GetTransportSettings") => "<PlayMode>NORMAL</PlayMode><RecQualityMode>NOT_IMPLEMENTED</RecQualityMode>".into(),
        ("AVTransport", "GetDeviceCapabilities") => "<PlayMedia>NETWORK</PlayMedia><RecMedia>NOT_IMPLEMENTED</RecMedia><RecQualityModes>NOT_IMPLEMENTED</RecQualityModes>".into(),
        ("RenderingControl", "GetVolume") => format!("<CurrentVolume>{}</CurrentVolume>",m.volume),
        ("RenderingControl", "GetMute") => format!("<CurrentMute>{}</CurrentMute>",m.mute as u8),
        ("ConnectionManager", "GetProtocolInfo") => format!("<Source/><Sink>{SINK}</Sink>"),
        ("ConnectionManager", "GetCurrentConnectionIDs") => "<ConnectionIDs>0</ConnectionIDs>".into(),
        ("ConnectionManager", "GetCurrentConnectionInfo") => "<RcsID>0</RcsID><AVTransportID>0</AVTransportID><ProtocolInfo>http-get:*:*:*</ProtocolInfo><PeerConnectionManager/><PeerConnectionID>-1</PeerConnectionID><Direction>Input</Direction><Status>OK</Status>".into(),
        _ => bail!("不支持的操作"),
    };
    Ok(network::envelope(
        &service(kind),
        &format!("{action}Response"),
        &args,
    ))
}
pub struct Subscription {
    sid: String,
    peer: IpAddr,
    endpoint: String,
    kind: String,
    expires: Instant,
    sequence: u32,
    last: String,
    errors: u8,
}
fn subscribe(app: &App, req: &Request, kind: &str) -> Result<Reply> {
    let peer = req.remote_addr().context("未知订阅客户端")?.ip();
    let mut list = app.subs.lock().unwrap();
    let mut sid = header(req, "SID").to_string();
    let expires = Instant::now() + Duration::from_secs(1800);
    if sid.is_empty() && req.method().as_str() == "SUBSCRIBE" {
        let endpoint = header(req, "CALLBACK").trim_matches(['<', '>']);
        let url = url::Url::parse(endpoint)?;
        ensure!(
            list.len() < 64
                && url.scheme() == "http"
                && url.host_str() == Some(peer.to_string().as_str()),
            "回调无效"
        );
        sid = format!("uuid:{}", uuid());
        list.push(Subscription {
            sid: sid.clone(),
            peer,
            endpoint: endpoint.into(),
            kind: kind.into(),
            expires,
            sequence: 0,
            last: String::new(),
            errors: 0,
        });
    } else {
        let Some(index) = list
            .iter()
            .position(|s| s.sid == sid && s.peer == peer && s.kind == kind)
        else {
            bail!("订阅已过期")
        };
        if req.method().as_str() == "UNSUBSCRIBE" {
            list.remove(index);
            return Ok(reply(200, "text/plain", ""));
        }
        list[index].expires = expires;
    }
    Ok(reply(200, "text/plain", "")
        .with_header(Header::from_bytes("SID", sid).unwrap())
        .with_header(Header::from_bytes("TIMEOUT", "Second-1800").unwrap()))
}
fn event(kind: &str, m: &Media) -> String {
    if kind == "ConnectionManager" {
        return format!("<SinkProtocolInfo>{SINK}</SinkProtocolInfo>");
    }
    let (ns, data) = if kind == "RenderingControl" {
        (
            "RCS",
            format!(
                r#"<Volume channel="Master" val="{}"/><Mute channel="Master" val="{}"/>"#,
                m.volume, m.mute as u8
            ),
        )
    } else {
        (
            "AVT",
            format!(
                r#"<TransportState val="{}"/><TransportStatus val="OK"/><AVTransportURI val="{}"/><CurrentTrackURI val="{}"/><CurrentTrackDuration val="{}"/><CurrentTrackMetaData val="{}"/>"#,
                m.state,
                escape(&m.url),
                escape(&m.url),
                clock(m.duration),
                escape(&m.meta)
            ),
        )
    };
    let change = format!(
        r#"<Event xmlns="urn:schemas-upnp-org:metadata-1-0/{ns}/"><InstanceID val="0">{data}</InstanceID></Event>"#
    );
    format!("<LastChange>{}</LastChange>", escape(&change))
}
pub fn events(app: Arc<App>) {
    let client = network::agent();
    while !app.wait_or_quit(Duration::from_millis(400)) {
        let mut player = app.player.lock().unwrap();
        player.check(&app);
        let mut list = app.subs.lock().unwrap();
        list.retain(|s| s.expires > Instant::now());
        let mut jobs = vec![];
        for s in list.iter_mut() {
            let content = event(&s.kind, &player.media);
            if s.last == content {
                continue;
            }
            s.last = content;
            let body = format!(
                r#"<?xml version="1.0"?><e:propertyset xmlns:e="urn:schemas-upnp-org:event-1-0"><e:property>{}</e:property></e:propertyset>"#,
                s.last
            );
            jobs.push((s.endpoint.clone(), s.sid.clone(), s.sequence, body));
            s.sequence = s.sequence.wrapping_add(1).max(1);
        }
        drop(list);
        drop(player);
        for (url, sid, seq, body) in jobs {
            let result = client
                .request("NOTIFY", &url)
                .set("Content-Type", "text/xml; charset=utf-8")
                .set("NT", "upnp:event")
                .set("NTS", "upnp:propchange")
                .set("SID", &sid)
                .set("SEQ", &seq.to_string())
                .send_string(&body);
            let mut list = app.subs.lock().unwrap();
            if let Some(subscription) = list.iter_mut().find(|item| item.sid == sid) {
                match result {
                    Ok(_) => subscription.errors = 0,
                    Err(error) => {
                        subscription.errors = subscription.errors.saturating_add(1);
                        app.log("WARN", format!("NOTIFY {sid} failed: {error}"));
                    }
                }
            }
            list.retain(|subscription| subscription.errors < 3);
        }
    }
}
pub fn route(app: &Arc<App>, req: &Request, path: &str, body: &str) -> Reply {
    let xml = "text/xml; charset=utf-8";
    let (kind, op) = path
        .trim_start_matches('/')
        .split_once('/')
        .unwrap_or(("", ""));
    match (req.method().as_str(), path) {
        ("GET", "/Description.xml" | "/description.xml") => reply(200, xml, description(app)),
        ("GET", "/dlna/AVTransport.xml") => {
            reply(200, xml, include_str!("../assets/AVTransport.xml"))
        }
        ("GET", "/dlna/RenderingControl.xml") => {
            reply(200, xml, include_str!("../assets/RenderingControl.xml"))
        }
        ("GET", "/dlna/ConnectionManager.xml") => {
            reply(200, xml, include_str!("../assets/ConnectionManager.xml"))
        }
        ("SUBSCRIBE" | "UNSUBSCRIBE", _) if SERVICES.contains(&kind) && op == "event" => {
            subscribe(app, req, kind).unwrap_or_else(|_| reply(412, xml, ""))
        }
        ("POST", _) if SERVICES.contains(&kind) && op == "action" => match soap(app, kind, body) {
            Ok(data) => reply(200, xml, data),
            Err(e) => {
                app.set_error(e.to_string());
                reply(
                    500,
                    xml,
                    format!(
                        r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><s:Fault><faultcode>s:Client</faultcode><faultstring>UPnPError</faultstring><detail><UPnPError xmlns="urn:schemas-upnp-org:control-1-0"><errorCode>501</errorCode><errorDescription>{}</errorDescription></UPnPError></detail></s:Fault></s:Body></s:Envelope>"#,
                        escape(&e.to_string())
                    ),
                )
            }
        },
        _ => reply(404, "text/plain", "404"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_time_accepts_fractional_seconds_and_rejects_invalid_minutes() {
        assert_eq!(parse_time("01:02:03.500").unwrap(), 3723);
        assert!(parse_time("01:60:00").is_err());
        assert!(parse_time("01:02").is_err());
    }

    #[test]
    fn clock_is_always_three_component() {
        assert_eq!(clock(3723), "01:02:03");
        assert_eq!(clock(0), "00:00:00");
    }
}
