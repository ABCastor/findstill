use crate::{
    install::*,
    model::{self, MODEL, REV, Vision},
    photos,
    store::{self, array, strv},
};
use anyhow::{Result, ensure};
use rayon::prelude::*;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};
pub fn lock(h: &Path, name: &str) -> Result<File> {
    private_dir(h)?;
    let f = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(h.join(name))?;
    ensure!(f.try_lock().is_ok(), "Indexer already active");
    Ok(f)
}
pub fn writer(h: &Path, video: bool) -> Result<Connection> {
    private_dir(h)?;
    let p = h.join(if video {
        "video-index.sqlite3"
    } else {
        "index.sqlite3"
    });
    OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(&p)?;
    fs::set_permissions(&p, fs::Permissions::from_mode(0o600))?;
    let db = Connection::open(&p)?;
    db.busy_timeout(std::time::Duration::from_secs(30))?;
    db.execute_batch(if video {
        crate::video_store::SCHEMA
    } else {
        store::SCHEMA
    })?;
    if !video {
        db.execute_batch(crate::ocr::SCHEMA)?;
    }
    for ext in ["sqlite3-wal", "sqlite3-shm"] {
        let f = p.with_extension(ext);
        if f.exists() {
            fs::set_permissions(f, fs::Permissions::from_mode(0o600))?
        }
    }
    Ok(db)
}
pub fn state(d: &Connection, v: Value) -> Result<()> {
    for (k, x) in v.as_object().unwrap() {
        d.execute(
            "INSERT OR REPLACE INTO state VALUES(?,?)",
            params![k, x.to_string()],
        )?;
    }
    Ok(())
}
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}
// Encode canonical JSON with ASCII escaping for deterministic SHA-256 fingerprints.
pub fn digest(v: Value) -> String {
    fn encode(v: &Value) -> String {
        match v {
            Value::Array(a) => format!("[{}]", a.iter().map(encode).collect::<Vec<_>>().join(", ")),
            _ => {
                let mut s = String::new();
                for u in v.to_string().encode_utf16() {
                    if u >= 127 {
                        s.push_str(&format!("\\u{u:04x}"))
                    } else {
                        s.push(u as u8 as char)
                    }
                }
                s
            }
        }
    }
    format!("{:x}", Sha256::digest(encode(&v)))
}
fn paths(a: &Value) -> Vec<&str> {
    let mut p: Vec<_> = array(&a["paths"])
        .iter()
        .filter_map(Value::as_str)
        .collect();
    if p.is_empty() {
        p.push(strv(a, "path"))
    }
    p
}
// Format modification timestamps in local time for stable cache fingerprints
// while exposing UTC ISO-8601 dates in the HTTP API.
pub fn modified_key(a: &Value) -> Value {
    let Ok(t) = chrono::DateTime::parse_from_rfc3339(strv(a, "modified")) else {
        return a["modified"].clone();
    };
    let fmt = if t.timestamp_subsec_micros() == 0 {
        chrono::SecondsFormat::Secs
    } else {
        chrono::SecondsFormat::Micros
    };
    json!(t.with_timezone(&chrono::Local).to_rfc3339_opts(fmt, false))
}
fn fingerprint(a: &Value) -> Option<String> {
    let files: Vec<_> = paths(a)
        .into_iter()
        .filter_map(|p| {
            let m = fs::metadata(p).ok()?;
            Some(json!([p, m.len(), m.mtime() * 1000000000 + m.mtime_nsec()]))
        })
        .collect();
    (!files.is_empty()).then(|| digest(json!([files, modified_key(a), MODEL, REV])))
}
pub fn synchronize(d: &mut Connection, assets: &[Value]) -> Result<Vec<Value>> {
    let generation = uuid::Uuid::new_v4().to_string();
    let tx = d.transaction()?;
    let mut pending = vec![];
    for a in assets {
        let u = strv(a, "uuid");
        ensure!(!u.is_empty());
        let fp = fingerprint(a);
        let saved:Option<String>=tx.query_row("SELECT metadata FROM assets WHERE uuid=? AND fingerprint=? AND embedding IS NOT NULL",params![u,fp],|r|r.get(0)).optional()?;
        if let Some(old) = saved {
            let old: Value = serde_json::from_str(&old)?;
            let mut a = a.clone();
            if array(&a["paths"]).contains(&old["path"]) {
                a["path"] = old["path"].clone()
            }
            tx.execute(
                "UPDATE assets SET metadata=?,generation=? WHERE uuid=?",
                params![a.to_string(), generation, u],
            )?;
        } else {
            tx.execute(
                "INSERT OR REPLACE INTO assets VALUES(?,?,?,NULL,?,?)",
                params![
                    u,
                    a.to_string(),
                    fp,
                    fp.is_none().then_some("No local derivative"),
                    generation
                ],
            )?;
            if fp.is_some() {
                pending.push(a.clone())
            }
        }
    }
    tx.execute("DELETE FROM assets WHERE generation<>?", [generation])?;
    crate::ocr::sync(&tx)?;
    tx.commit()?;
    Ok(pending)
}
pub fn index(h: &Path, batch: usize, limit: Option<usize>) -> Result<Value> {
    ensure!((1..=128).contains(&batch));
    let guard = lock(h, "index.lock")?;
    let mut db = writer(h, false)?;
    let c = settings(h)?;
    state(
        &db,
        json!({"started_at":now(),"indexing":true,"error":null}),
    )?;
    let result = (|| -> Result<Value> {
        let start = std::time::Instant::now();
        let snap = photos::snapshot(&c)?;
        ensure!(snap["assets"].is_array());
        let assets = array(&snap["assets"]);
        atomic(&h.join("snapshot.json"), &serde_json::to_vec(&snap)?)?;
        let mut pending = synchronize(&mut db, assets)?;
        let count = pending.len();
        pending.truncate(limit.unwrap_or(usize::MAX));
        state(
            &db,
            json!({"library_total":assets.len(),"model":MODEL,"revision":REV,"preview_only":true,"excluded":snap["excluded"],"provider_version":snap["version"]}),
        )?;
        if !pending.is_empty() {
            let model = Vision::load(true)?;
            fn decode(chunk: &[Value]) -> Vec<Option<(&str, Vec<f32>)>> {
                chunk
                    .par_iter()
                    .map(|a| {
                        paths(a)
                            .into_iter()
                            .find_map(|p| model::pixels(Path::new(p)).ok().map(|v| (p, v)))
                    })
                    .collect()
            }
            let mut chunks = pending.chunks(batch).peekable();
            let mut decoded = decode(chunks.peek().unwrap());
            while let Some(chunk) = chunks.next() {
                let mut valid = vec![];
                let mut images = vec![];
                for (a, item) in chunk.iter().zip(decoded) {
                    if let Some((p, v)) = item {
                        let mut a = a.clone();
                        a["path"] = json!(p);
                        valid.push(a);
                        images.push(v)
                    } else {
                        db.execute(
                            "UPDATE assets SET error='Preview decode failed' WHERE uuid=?",
                            [strv(a, "uuid")],
                        )?;
                    }
                }
                let next = chunks.peek().copied().unwrap_or_default();
                let (vectors, prepared) = rayon::join(
                    || {
                        if images.is_empty() {
                            Ok(vec![])
                        } else {
                            model.images(&images)
                        }
                    },
                    || decode(next),
                );
                decoded = prepared;
                let vectors = vectors?;
                if !vectors.is_empty() {
                    let tx = db.transaction()?;
                    for (a, v) in valid.iter().zip(vectors) {
                        tx.execute(
                            "UPDATE assets SET embedding=?,metadata=?,error=NULL WHERE uuid=?",
                            params![
                                bytemuck::cast_slice::<f32, u8>(&v),
                                a.to_string(),
                                strv(a, "uuid")
                            ],
                        )?;
                    }
                    tx.commit()?;
                }
                state(
                    &db,
                    json!({"last_batch_at":now(),"elapsed_seconds":start.elapsed().as_secs_f64()}),
                )?;
            }
        }
        state(
            &db,
            json!({"indexing":false,"indexed_at":now(),"elapsed_seconds":start.elapsed().as_secs_f64()}),
        )?;
        Ok(json!({"processed":pending.len(),"pending":count,"library_total":assets.len()}))
    })();
    if result.is_err() {
        state(
            &db,
            json!({"indexing":false,"error":"Photo indexing failed"}),
        )?
    }
    drop(db);
    drop(guard);
    let mut out = result?;
    if c["photo_ocr"] == true {
        out["ocr"] = crate::ocr::index(h, batch, limit)?;
    }
    if c["video_search"] == true && limit.is_none() {
        out["video"] = crate::video::index(h, None, &[], false)?
    }
    if let Err(err) = crate::thumbnails::prune(h, 4000) {
        eprintln!("Warning: thumbnail cache prune skipped: {err}");
    }
    crate::vectors::refresh(h)?;
    Ok(out)
}
