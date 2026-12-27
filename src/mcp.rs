use crate::{
    server::{canonical, file},
    store::{array, strv},
    thumbnails,
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::blocking::Client;
use serde_json::{Value, json};
use std::io::{BufRead, Write};
const URI: &str = "ui://findstill/gallery.html";
const MIME: &str = "text/html;profile=mcp-app";
pub struct Service {
    client: Client,
    url: String,
    port: u16,
    auto_start: bool,
}
impl Service {
    pub fn new(url: &str) -> Result<Self> {
        let u = reqwest::Url::parse(url)?;
        ensure!(
            matches!(u.host_str(), Some("localhost" | "127.0.0.1"))
                && u.scheme() == "http"
                && u.path() == "/"
                && u.query().is_none()
                && u.fragment().is_none()
                && u.username().is_empty(),
            "Loopback service URL required"
        );
        let port = u.port_or_known_default().context("Port required")?;
        Ok(Self {
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(180))
                .build()?,
            url: url.trim_end_matches('/').into(),
            port,
            auto_start: false,
        })
    }
    pub fn with_auto_start(mut self) -> Self {
        self.auto_start = true;
        self
    }
    fn ensure_running(&self) -> bool {
        if !self.auto_start {
            return false;
        }
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let mut command = std::process::Command::new(exe);
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let spawned = command
            .args([
                "serve",
                "--port",
                &self.port.to_string(),
                "--idle-exit-seconds",
                "300",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        let Ok(mut child) = spawned else {
            return false;
        };
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, self.port)).is_ok() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }
    fn send(
        &self,
        retry_transport: bool,
        send: impl Fn() -> reqwest::Result<reqwest::blocking::Response>,
    ) -> Result<reqwest::blocking::Response> {
        let r = match send() {
            Ok(resp) => resp,
            Err(e) if e.is_connect() && self.ensure_running() => {
                send().map_err(|_| anyhow::anyhow!("Findstill service unavailable"))?
            }
            Err(e) if retry_transport && (e.is_request() || e.is_body()) => {
                let _ = self.ensure_running();
                send().map_err(|_| anyhow::anyhow!("Findstill service unavailable"))?
            }
            Err(_) => anyhow::bail!("Findstill service unavailable"),
        };
        Ok(r)
    }
    pub fn request(&self, path: &str, p: &Value) -> Result<Value> {
        let url = format!("{}/api/{path}", self.url);
        let is_open = path.ends_with("/open");
        let send = || {
            let req = if is_open {
                self.client
                    .post(&url)
                    .header("x-media-search-client", "cli")
            } else {
                self.client.get(&url)
            };
            req.query(p).send()
        };
        let r = self.send(!is_open, send)?;
        ensure!(
            r.status().is_success(),
            "Local request failed ({})",
            r.status()
        );
        Ok(r.json()?)
    }
    fn image(&self, id: &str, frame: Option<i64>, edge: u32) -> Result<String> {
        let id = canonical(id)?;
        let part = match frame {
            Some(i) => format!("frames/{i}"),
            None if edge > 512 => "preview".into(),
            _ => "thumbnail".into(),
        };
        let url = format!("{}/api/assets/{id}/{part}", self.url);
        let b = self
            .send(true, || self.client.get(&url).send())?
            .error_for_status()?
            .bytes()?;
        Ok(STANDARD.encode(thumbnails::jpeg(image::load_from_memory(&b)?, edge)?))
    }
    fn call(&self, name: &str, a: &Value) -> Result<Value> {
        let id = || canonical(strv(a, "uuid"));
        let mut images = vec![];
        let mut data = match name {
            "photo_filters" => self.request("options", &json!({}))?,
            "photo_status" => self.request("status", &json!({}))?,
            "get_transcript" => {
                self.request(&format!("assets/{}/transcript", id()?), &json!({}))?
            }
            "get_photo" => {
                let u = id()?;
                let d = self.request(&format!("assets/{u}"), &json!({}))?;
                if let Ok(i) = self.image(&u, None, 1024) {
                    images.push(i)
                }
                d
            }
            "open_in_photos" => self.request(
                &format!("assets/{}/open", id()?),
                &a["time"].as_f64().map_or(json!({}), |t| json!({"t":t})),
            )?,
            "photo_thumbnails" => {
                let ids = a["uuids"].as_array().context("UUIDs")?;
                ensure!(ids.len() <= 60);
                let mut map = json!({});
                for s in ids {
                    let u = canonical(s.as_str().context("UUID")?)?;
                    map[&u] = json!(
                        self.image(&u, a["frames"][&u].as_i64(), 320)
                            .ok()
                            .map(|b| format!("data:image/jpeg;base64,{b}"))
                    )
                }
                json!({"thumbnails":map})
            }
            "search_photos" | "find_similar_photos" => {
                let limit = a["limit"].as_u64().unwrap_or(12);
                let count = a["preview_images"].as_u64().unwrap_or(4);
                ensure!((1..=60).contains(&limit) && count <= 12);
                let mut p = json!({"q":strv(a,"query"),"limit":limit});
                if name == "find_similar_photos" {
                    p = json!({"similar":id()?,"limit":limit});
                }
                for k in ["person", "place", "date_from", "date_to", "media_type"] {
                    p[k] = json!(strv(a, k))
                }
                if a["has_text"].as_bool() == Some(true) {
                    p["has_text"] = json!("1")
                }
                let mut d = self.request("search", &p)?;
                if name == "find_similar_photos" {
                    d["similar"] = p["similar"].clone();
                } else {
                    d["query"] = p["q"].clone();
                }
                for row in array(&d["results"]).iter().take(count as usize) {
                    if let Ok(i) =
                        self.image(strv(row, "uuid"), row["moment"]["frame_id"].as_i64(), 384)
                    {
                        images.push(i)
                    } else {
                        break;
                    }
                }
                d
            }
            _ => bail!("Unknown tool"),
        };
        if name == "photo_status" {
            data.as_object_mut().context("status")?.retain(|k, _| {
                matches!(
                    k.as_str(),
                    "indexed"
                        | "ocr_indexed"
                        | "failed"
                        | "library_total"
                        | "indexing"
                        | "indexed_at"
                        | "error"
                        | "model"
                        | "preview_only"
                        | "video"
                        | "query_model_loaded"
                        | "query_model_idle_seconds"
                        | "index_loaded"
                        | "idle_exit_seconds"
                )
            })
        }
        let mut content = vec![
            json!({"type":"text","text":if name=="photo_thumbnails"{"Gallery previews".to_owned()}else{data.to_string()}}),
        ];
        content.extend(
            images
                .into_iter()
                .map(|i| json!({"type":"image","mimeType":"image/jpeg","data":i})),
        );
        Ok(json!({"content":content,"structuredContent":data,"isError":false}))
    }
}
pub fn tools() -> Value {
    let mut list = vec![];
    for (name, desc) in [
        (
            "search_photos",
            "Ranked local photos and video moments by visual description, speech, on-screen text and filters.",
        ),
        (
            "find_similar_photos",
            "Local photos and video frames visually similar to an indexed asset, excluding the source.",
        ),
        (
            "get_photo",
            "Metadata and a larger JPEG preview for one asset.",
        ),
        (
            "get_transcript",
            "Time-ordered speech and on-screen text for one video.",
        ),
        (
            "open_in_photos",
            "Displays an item in Apple Photos and returns the scrub time for a video moment.",
        ),
        ("photo_filters", "People and places in the local index."),
        ("photo_status", "Local index coverage and indexing status."),
        (
            "photo_thumbnails",
            "Gallery JPEG data URLs for up to 60 assets.",
        ),
    ] {
        let mut props = json!({});
        let mut required = vec![];
        match name {
            "search_photos" | "find_similar_photos" => {
                if name == "find_similar_photos" {
                    required.push("uuid");
                    props["uuid"] = json!({"type":"string","format":"uuid"});
                } else {
                    props["query"] = json!({"type":"string"});
                }
                for k in ["person", "place", "date_from", "date_to", "media_type"] {
                    props[k] = json!({"type":"string"})
                }
                props["has_text"] = json!({"type":"boolean"});
                props["limit"] = json!({"type":"integer","minimum":1,"maximum":60,"default":12});
                props["preview_images"] =
                    json!({"type":"integer","minimum":0,"maximum":12,"default":4})
            }
            "photo_thumbnails" => {
                required.push("uuids");
                props = json!({"uuids":{"type":"array","maxItems":60,"items":{"type":"string"}},"frames":{"type":"object","additionalProperties":{"type":"integer"}}})
            }
            "photo_filters" | "photo_status" => {}
            _ => {
                required.push("uuid");
                props["uuid"] = json!({"type":"string","format":"uuid"});
                if name == "open_in_photos" {
                    props["time"] = json!({"type":"number","minimum":0,"maximum":86400})
                }
            }
        }
        let mut tool = json!({"name":name,"description":desc,"inputSchema":{"type":"object","properties":props,"required":required,"additionalProperties":false},"outputSchema":{"type":"object","additionalProperties":true},"annotations":{"readOnlyHint":name!="open_in_photos","destructiveHint":false,"idempotentHint":true,"openWorldHint":false}});
        if matches!(
            name,
            "search_photos" | "find_similar_photos" | "photo_thumbnails" | "open_in_photos"
        ) {
            tool["_meta"] = json!({"ui":{"resourceUri":URI,"visibility":if name=="photo_thumbnails"{vec!["app"]}else{vec!["model","app"]}}})
        }
        list.push(tool)
    }
    json!({"tools":list})
}
pub fn rpc(s: &Service, r: &Value) -> Option<Value> {
    let id = r["id"].clone();
    let method = strv(r, "method");
    let p = &r["params"];
    let err = |code: i64, msg: &str| {
        Some(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":msg}}))
    };
    if r["jsonrpc"] != "2.0" || method.is_empty() {
        return err(-32600, "Invalid request");
    }
    r.get("id")?;
    let meta = json!({"ui":{"csp":{"connectDomains":[],"resourceDomains":[],"frameDomains":[],"baseUriDomains":[]},"prefersBorder":false}});
    let result = match method {
        "initialize" => {
            json!({"protocolVersion":match strv(p,"protocolVersion"){v@("2024-11-05"|"2025-03-26"|"2025-06-18"|"2025-11-25")=>v,_=>"2025-11-25"},"capabilities":{"tools":{},"resources":{}},"serverInfo":{"name":"findstill","version":env!("CARGO_PKG_VERSION")}})
        }
        "ping" => json!({}),
        "tools/list" => tools(),
        "tools/call" => {
            let name = strv(p, "name");
            if !array(&tools()["tools"]).iter().any(|t| t["name"] == name) {
                return err(-32602, "Unknown tool");
            }
            s.call(name,&p["arguments"]).unwrap_or_else(|_|json!({"isError":true,"content":[{"type":"text","text":"Invalid arguments or unavailable local resource"}]}))
        }
        "resources/list" => {
            json!({"resources":[{"name":"Findstill gallery","uri":URI,"mimeType":MIME,"_meta":meta}]})
        }
        "resources/read" if p["uri"] == URI => {
            let Ok(html) = file("mcp-gallery.html") else {
                return err(-32002, "Gallery unavailable");
            };
            json!({"contents":[{"uri":URI,"mimeType":MIME,"text":String::from_utf8_lossy(&html),"_meta":meta}]})
        }
        "resources/read" => return err(-32002, "Unknown resource"),
        _ => return err(-32601, "Method not found"),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}
pub fn run(s: &Service) -> Result<()> {
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let answer = match serde_json::from_str(&line?) {
            Ok(r) => rpc(s, &r),
            Err(_) => Some(
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
            ),
        };
        if let Some(v) = answer {
            writeln!(out, "{v}")?;
            out.flush()?
        }
    }
    Ok(())
}
