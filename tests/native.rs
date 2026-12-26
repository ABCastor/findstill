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
