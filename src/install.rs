use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
};
pub fn home() -> PathBuf {
    std::env::var_os("MEDIA_SEARCH_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::home_dir()
                .unwrap()
                .join("Library/Application Support/MediaSearch")
        })
}
pub fn private_dir(p: &Path) -> Result<()> {
    ensure!(!p.is_symlink());
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(p)?;
    fs::set_permissions(p, fs::Permissions::from_mode(0o700))?;
    Ok(())
}
pub fn atomic(p: &Path, b: &[u8]) -> Result<()> {
    let mut f = tempfile::NamedTempFile::new_in(p.parent().unwrap())?;
    f.write_all(b)?;
    f.as_file().sync_all()?;
    f.persist(p)?;
    Ok(())
}
pub fn settings(h: &Path) -> Result<Value> {
    let p = h.join("settings.json");
    if !p.exists() {
        return Ok(json!({}));
    }
    let v: Value = serde_json::from_slice(&fs::read(p)?)?;
    ensure!(v.is_object());
    Ok(v)
}
pub fn update(h: &Path, changes: Value) -> Result<Value> {
    let mut c = settings(h)?;
    for (k, v) in changes.as_object().unwrap() {
        if !v.is_null() {
            c[k] = v.clone()
        }
    }
    private_dir(h)?;
    atomic(&h.join("settings.json"), &serde_json::to_vec_pretty(&c)?)?;
    Ok(c)
}
pub fn helper(h: &Path) -> Result<PathBuf> {
    if let Some(env_path) = std::env::var_os("FINDSTILL_APPLE_HELPER") {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return Ok(p);
        }
    }
    let beside = std::env::current_exe()?.with_file_name("findstill-apple");
    if beside.is_file() {
        return Ok(beside);
    }
    let dir = h.join("bin");
    let bin = dir.join("findstill-apple");
    let source = include_bytes!("../native/findstill-apple.swift");
    let file = dir.join("findstill-apple.swift");
    if bin.is_file() && fs::read(&file).is_ok_and(|s| s == source) {
        return Ok(bin);
    }
    ensure!(
        std::env::var_os("FINDSTILL_READ_ONLY").is_none(),
        "Helper unavailable in read-only mode"
    );
    private_dir(&dir)?;
    let tmp = tempfile::tempdir_in(&dir)?;
    let src = tmp.path().join("findstill-apple.swift");
    fs::write(&src, source)?;
    let out = tmp.path().join("findstill-apple");
    ensure!(
        Command::new("swiftc")
            .arg("-O")
            .arg(&src)
            .arg("-o")
            .arg(&out)
            .output()?
            .status
            .success(),
        "Swift compilation failed"
    );
    fs::rename(out, &bin)?;
    atomic(&file, source)?;
    Ok(bin)
}
pub fn install(h: &Path, changes: Value) -> Result<Value> {
    for k in ["photos_python", "photos_library", "photos_helper_app"] {
        if let Some(s) = changes[k].as_str() {
            ensure!(Path::new(s).exists(), "Configured path missing")
        }
    }
    if let Some(s) = changes["photos_library"].as_str() {
        ensure!(Path::new(s).join("database/Photos.sqlite").is_file())
    }
    helper(h)?;
    let c = update(h, changes)?;
    Ok(json!({"configured":true,"port":c["port"],"helper_ready":true}))
}
