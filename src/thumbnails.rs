use crate::{
    install::{atomic, private_dir},
    model,
    store::{array, strv},
};
use anyhow::{Result, bail, ensure};
use serde_json::Value;
use serde_json::json;
use std::{fs, os::unix::fs::MetadataExt, path::Path};
pub fn jpeg(img: image::DynamicImage, edge: u32) -> Result<Vec<u8>> {
    let img = if img.width().max(img.height()) > edge {
        img.resize(edge, edge, image::imageops::FilterType::Lanczos3)
    } else {
        img
    };
    let mut rgb = img.to_rgb8();
    if img.color().has_alpha() {
        for (p, a) in rgb.pixels_mut().zip(img.to_rgba8().pixels()) {
            for c in &mut p.0 {
                *c = 255 - ((255 - *c as u16) * a[3] as u16 / 255) as u8
            }
        }
    }
    let mut bytes = vec![];
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 82).encode_image(&rgb)?;
    Ok(bytes)
}
fn render(home: &Path, path: &Path, edge: u32) -> Result<Vec<u8>> {
    let path = path.canonicalize()?;
    let m = path.metadata()?;
    ensure!(m.is_file());
    let key = crate::indexer::digest(json!([
        "jpeg-v2",
        edge,
        [
            path,
            m.dev(),
            m.ino(),
            m.size(),
            m.mtime() * 1_000_000_000 + m.mtime_nsec(),
            m.ctime() * 1_000_000_000 + m.ctime_nsec()
        ]
    ]));
    let dir = home.join("thumbnails");
    ensure!(!dir.is_symlink());
    let dest = dir.join(format!("{key}.jpg"));
    ensure!(!dest.is_symlink());
    if dest.is_file() {
        return Ok(fs::read(dest)?);
    }
    let (w, h) = image::image_dimensions(&path)?;
    ensure!(w as u64 * h as u64 <= 40_000_000);
    let data = jpeg(model::decode(&path)?, edge)?;
    ensure!(path.metadata()?.modified()? == m.modified()?);
    if std::env::var_os("FINDSTILL_READ_ONLY").is_none() {
        private_dir(&dir)?;
        atomic(&dest, &data)?
    }
    Ok(data)
}
pub fn get(home: &Path, a: &Value, edge: u32) -> Result<Vec<u8>> {
    for p in
        std::iter::once(strv(a, "path")).chain(array(&a["paths"]).iter().filter_map(Value::as_str))
    {
        if !p.is_empty()
            && let Ok(data) = render(home, Path::new(p), edge)
        {
            return Ok(data);
        }
    }
    bail!("Preview unavailable")
}

pub fn prune(home: &Path, cap: usize) -> Result<()> {
    let dir = home.join("thumbnails");
    ensure!(!dir.is_symlink());
    if !dir.exists() {
        return Ok(());
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_file()
            && path.extension().is_some_and(|ext| ext == "jpg")
            && path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            && let Ok(meta) = entry.metadata()
            && let Ok(modified) = meta.modified()
        {
            files.push((modified, path));
        }
    }
    if files.len() > cap {
        files.sort_unstable();
        for (_, path) in files.drain(..files.len() - cap) {
            if let Err(err) = fs::remove_file(path)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                return Err(err.into());
            }
        }
    }
    Ok(())
}
