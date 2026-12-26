use crate::{
    install::{atomic, helper, private_dir, settings},
    server::canonical,
    store::strv,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::os::unix::fs::DirBuilderExt;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use wait_timeout::ChildExt;
pub fn run(cmd: &mut Command, secs: u64) -> Result<Vec<u8>> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut out = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut b = vec![];
        std::io::Read::read_to_end(&mut out, &mut b).map(|_| b)
    });
    let status = child.wait_timeout(Duration::from_secs(secs))?;
    if status.is_none() {
        let _ = child.kill();
        child.wait()?;
    }
    let data = reader
        .join()
        .map_err(|_| anyhow::anyhow!("Output unavailable"))??;
    ensure!(
        status.is_some_and(|s| s.success()),
        "Native command failed or timed out"
    );
    Ok(data)
}
fn fresh(dir: &Path) -> Result<PathBuf> {
    ensure!(
        !dir.try_exists()? && !dir.is_symlink(),
        "New directory required"
    );
    if let Some(p) = dir.parent()
        && !p.as_os_str().is_empty()
    {
        fs::create_dir_all(p)?
    }
    fs::DirBuilder::new().mode(0o700).create(dir)?;
    private_dir(dir)?;
    Ok(dir.canonicalize()?)
}
fn validate(dir: &Path, p: &Path) -> Result<PathBuf> {
    let path = p.canonicalize()?;
    ensure!(path.parent() == Some(dir) && path.is_file() && path.metadata()?.len() > 0);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    Ok(path)
}
fn signed(
    c: &Value,
    id: &str,
    dir: &Path,
    download: bool,
    quality: Option<&str>,
    secs: u64,
) -> Result<(PathBuf, Value)> {
    let app = c["photos_helper_app"]
        .as_str()
        .context("Signed helper required")?;
    for attempt in 0..=usize::from(quality.is_some()) {
        let response = dir.join(if attempt == 0 {
            "photos-response.json"
        } else {
            "fallback-response.json"
        });
        let mut cmd = Command::new("/usr/bin/open");
        cmd.arg("-n")
            .arg(app)
            .args([
                "--args",
                "export",
                "--uuid",
                &format!("{id}/L0/001"),
                "--output",
            ])
            .arg(dir)
            .arg("--response-file")
            .arg(&response);
        if download {
            cmd.arg("--download-missing");
        }
        if attempt == 0
            && let Some(q) = quality
        {
            cmd.args(["--quality", q]);
        }
        if let Err(e) = run(&mut cmd, 10) {
            if attempt == 0 && quality.is_some() && fs::read_dir(dir)?.next().is_none() {
                continue;
            }
            return Err(e);
        }
        let start = Instant::now();
        while !response.is_file() && start.elapsed().as_secs() < secs {
            std::thread::sleep(Duration::from_millis(100))
        }
        if !response.exists()
            && attempt == 0
            && quality.is_some()
            && fs::read_dir(dir)?.next().is_none()
        {
            continue;
        }
        ensure!(
            response.is_file() && !response.is_symlink(),
            "Export timed out"
        );
        fs::set_permissions(&response, fs::Permissions::from_mode(0o600))?;
        let r: Value = serde_json::from_slice(&fs::read(&response)?)?;
        if attempt == 0
            && quality.is_some()
            && r.to_string().to_lowercase().contains("quality")
            && r[0]["path"].is_null()
        {
            continue;
        }
        ensure!(
            r.as_array().is_some_and(|v| v.len() == 1) && r[0]["uuid"] == id,
            "Unexpected export response"
        );
        return Ok((
            validate(dir, Path::new(strv(&r[0], "path")))?,
            r[0]["mediaType"].clone(),
        ));
    }
    anyhow::bail!("Helper export failed")
}
pub fn export(c: &Value, id: &str, out: &Path, download: bool) -> Result<Value> {
    let id = canonical(id)?;
    let dir = fresh(out)?;
    let (path, kind) = signed(c, &id, &dir, download, None, 600)?;
    let mut hash = Sha256::new();
    std::io::copy(&mut fs::File::open(&path)?, &mut hash)?;
    let result = json!({"uuid":id,"path":path,"media_type":kind,"bytes":path.metadata()?.len(),"sha256":format!("{:x}",hash.finalize()),"download_missing_allowed":download,"source":"apple-photos-resource"});
    atomic(
        &dir.join("export.json"),
        &serde_json::to_vec_pretty(&result)?,
    )?;
    Ok(result)
}
pub fn method(c: &Value) -> &str {
    c["video_fetcher"]
        .as_str()
        .unwrap_or(if c["photos_helper_app"].is_string() {
            "helper"
        } else {
            "photokit"
        })
}
pub fn fetch(home: &Path, c: &Value, a: &Value, out: &Path) -> Result<PathBuf> {
    let id = canonical(strv(a, "uuid"))?;
    let secs = 180 + a["original_bytes"].as_u64().unwrap_or(0) / 1_000_000;
    let dir = fresh(out)?;
    let quality = c["video_quality"].as_str();
    match method(c) {
        "helper" => Ok(signed(c, &id, &dir, true, quality, secs)?.0),
        "photokit" => {
            let data = run(
                Command::new(helper(home)?)
                    .args(["fetch-video", "--uuid", &id, "--out"])
                    .arg(&dir)
                    .args(["--quality", quality.unwrap_or("original")]),
                secs,
            )?;
            let result: Value = serde_json::from_slice(&data)?;
            validate(&dir, Path::new(strv(&result, "path")))
        }
        "osxphotos" => {
            let python = Path::new(
                c["photos_python"]
                    .as_str()
                    .context("Configure photos_python")?,
            );
            let mut cmd = Command::new(python);
            cmd.arg(python.with_file_name("osxphotos"))
                .arg("export")
                .arg(&dir)
                .args([
                    "--uuid",
                    &id,
                    "--download-missing",
                    "--skip-edited",
                    "--skip-live",
                    "--skip-raw",
                    "--skip-bursts",
                    "--no-progress",
                    "--filename",
                    "original",
                ]);
            if c["video_osxphotos_photokit"] == true {
                cmd.arg("--use-photokit");
            }
            if let Some(lib) = c["photos_library"].as_str() {
                cmd.args(["--library", lib]);
            }
            run(&mut cmd, secs + 360)?;
            let files: Vec<_> = fs::read_dir(&dir)?
                .flatten()
                .map(|f| f.path())
                .filter(|p| {
                    matches!(
                        p.extension()
                            .and_then(|s| s.to_str())
                            .unwrap_or_default()
                            .to_ascii_lowercase()
                            .as_str(),
                        "mov" | "mp4" | "m4v" | "avi" | "3gp" | "mts" | "hevc"
                    )
                })
                .collect();
            ensure!(files.len() == 1);
            validate(&dir, &files[0])
        }
        _ => anyhow::bail!("Unknown video fetcher"),
    }
}
pub fn open_in_photos(home: &Path, id: &str) -> Result<()> {
    let id = canonical(id)?;
    let c = settings(home)?;
    if let Some(app) = c["photos_helper_app"].as_str() {
        let root = home.join("responses");
        private_dir(&root)?;
        let dir = tempfile::tempdir_in(&root)?;
        let response = dir.path().join("open-response.json");
        let mut cmd = Command::new("/usr/bin/open");
        cmd.arg("-n")
            .arg(app)
            .args([
                "--args",
                "show",
                "--uuid",
                &format!("{id}/L0/001"),
                "--response-file",
            ])
            .arg(&response);
        run(&mut cmd, 10)?;
        let start = Instant::now();
        while !response.is_file() && start.elapsed().as_secs() < 40 {
            std::thread::sleep(Duration::from_millis(100));
        }
        ensure!(
            response.is_file() && !response.is_symlink(),
            "Photos helper timed out"
        );
        fs::set_permissions(&response, fs::Permissions::from_mode(0o600))?;
        let r: Value = serde_json::from_slice(&fs::read(&response)?)?;
        ensure!(r["ok"] == true, "Photos helper rejected open request");
        return Ok(());
    }
    let mut cmd = Command::new(helper(home)?);
    cmd.args(["open", "--uuid", &id]);
    run(&mut cmd, 45)?;
    Ok(())
}
