use anyhow::{Result, ensure};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    io::Write,
    net::{TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
const ID: &str = "00000000-0000-4000-8000-000000000003";
const BIN: &str = env!("CARGO_BIN_EXE_findstill");
struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
#[test]
fn cli_and_stdio_transcript() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let h = tmp.path();
    let db = Connection::open(h.join("index.sqlite3"))?;
    db.execute_batch("CREATE TABLE assets(uuid TEXT PRIMARY KEY,metadata TEXT);")?;
    db.execute(
        "INSERT INTO assets VALUES(?,?)",
        [
            ID,
            &json!({"uuid":ID,"filename":"test.mov","media_type":"video"}).to_string(),
        ],
    )?;
    let v = Connection::open(h.join("video-index.sqlite3"))?;
    v.execute_batch("CREATE TABLE videos(uuid TEXT,status TEXT,language TEXT,duration REAL);CREATE TABLE texts(id INTEGER PRIMARY KEY,uuid TEXT,kind TEXT,start REAL,end REAL,frame_id INTEGER,text TEXT);")?;
    v.execute("INSERT INTO videos VALUES(?,'done','en-US',4)", [ID])?;
    v.execute(
        "INSERT INTO texts VALUES(1,?,'said',1,2,NULL,'synthetic speech')",
        [ID],
    )?;
    let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let url = format!("http://127.0.0.1:{port}");
    let mut server = Server(
        Command::new(BIN)
            .args(["serve", "--port", &port.to_string()])
            .env("MEDIA_SEARCH_HOME", h)
            .spawn()?,
    );
    let start = Instant::now();
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        ensure!(server.0.try_wait()?.is_none() && start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(20))
    }
    let cli = Command::new(BIN)
        .args(["--url", &url, "transcript", ID])
        .env("MEDIA_SEARCH_HOME", h)
        .output()?;
    ensure!(cli.status.success());
    let data: Value = serde_json::from_slice(&cli.stdout)?;
    assert_eq!(data["segments"][0]["text"], "synthetic speech");
    let link = h.join("findstill-mcp");
    std::os::unix::fs::symlink(BIN, &link)?;
    let mut mcp = Command::new(link)
        .env("MEDIA_SEARCH_HOME", h)
        .env("FINDSTILL_URL", &url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    writeln!(
        mcp.stdin.take().unwrap(),
        "{}",
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"get_transcript","arguments":{"uuid":ID}}})
    )?;
    let output = mcp.wait_with_output()?;
    ensure!(output.status.success());
    let answer: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(answer["result"]["structuredContent"], data);
    Ok(())
}

#[test]
fn similar_cli_mcp_and_process_exit() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path();
    let db = Connection::open(home.join("index.sqlite3"))?;
    db.execute_batch("CREATE TABLE assets(uuid TEXT PRIMARY KEY,metadata TEXT,embedding BLOB);CREATE TABLE state(key TEXT,value TEXT);ALTER TABLE assets ADD COLUMN error TEXT;")?;
    let other = "00000000-0000-4000-8000-000000000004";
    for u in [ID, other] {
        let v = [1f32; 768];
        db.execute(
            "INSERT INTO assets VALUES(?,?,?,NULL)",
            rusqlite::params![
                u,
                json!({"uuid":u,"media_type":"image"}).to_string(),
                bytemuck::cast_slice::<_, u8>(&v)
            ],
        )?;
    }
    drop(db);
    let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let url = format!("http://127.0.0.1:{port}");
    let command = || {
        let mut c = Command::new(BIN);
        c.env("MEDIA_SEARCH_HOME", home)
            .env("FINDSTILL_URL", &url)
            .env("HF_HUB_CACHE", home)
            .env("HF_HUB_OFFLINE", "1");
        c
    };
    let mut server = Server(
        command()
            .args([
                "serve",
                "--port",
                &port.to_string(),
                "--idle-exit-seconds",
                "2",
            ])
            .spawn()?,
    );
    let start = Instant::now();
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        ensure!(start.elapsed() < Duration::from_secs(10) && server.0.try_wait()?.is_none());
        std::thread::sleep(Duration::from_millis(20));
    }
    let cli = command().args(["similar", ID, "--limit", "1"]).output()?;
    ensure!(cli.status.success());
    let data: Value = serde_json::from_slice(&cli.stdout)?;
    assert_eq!(data["total"], 1);
    assert_eq!(data["results"][0]["uuid"], other);
    let mut mcp = command()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    {
        let mut stdin = mcp.stdin.take().unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":8,"method":"tools/list"})
        )?;
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"find_similar_photos","arguments":{"uuid":ID,"preview_images":0}}})
        )?;
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"search_photos","arguments":{"has_text":true,"preview_images":0}}})
        )?;
    }
    let out = String::from_utf8(mcp.wait_with_output()?.stdout)?;
    let mut lines = out.lines().map(serde_json::from_str::<Value>);
    let tools = lines.next().unwrap()?;
    assert_eq!(
        tools["result"]["tools"][0]["inputSchema"]["properties"]["has_text"]["type"],
        "boolean"
    );
    let answer = lines.next().unwrap()?;
    assert_eq!(
        answer["result"]["structuredContent"]["results"][0]["uuid"],
        other
    );
    let filtered = lines.next().unwrap()?;
    assert_eq!(filtered["result"]["isError"], false);
    assert_eq!(filtered["result"]["structuredContent"]["total"], 0);
    let status: Value = serde_json::from_slice(&command().arg("status").output()?.stdout)?;
    assert_eq!(status["query_model_loaded"], false);
    assert_eq!(status["ocr_indexed"], 0);
    use wait_timeout::ChildExt;
    ensure!(
        server
            .0
            .wait_timeout(Duration::from_secs(9))?
            .is_some_and(|s| s.success())
    );
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
    Ok(())
}
