use crate::{
    fetch,
    indexer::{digest, lock, now, state, writer},
    install::*,
    model::{self, MODEL, REV, Vision},
    store::{Store, array, metadata, strv},
    thumbnails,
};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{collections::HashSet, fs, path::Path, process::Command, time::Instant};
pub fn options(c: &Value) -> Value {
    let locales = match &c["video_locales"] {
        Value::String(s) => json!(
            s.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        ),
        Value::Array(a) if !a.is_empty() => json!(a),
        _ => json!(["en-US"]),
    };
    json!({"video_search":c["video_search"]==true,"locales":locales,"frame_interval_seconds":c["video_frame_interval"].as_f64().unwrap_or(2.).max(0.5),"duplicate":c["video_duplicate_similarity"].as_f64().unwrap_or(0.95),"min_free_gb":c["video_min_free_gb"].as_f64().unwrap_or(10.),"fetcher":fetch::method(c),"quality":c["video_quality"].as_str().unwrap_or("original")})
}
pub fn fingerprint(a: &Value, o: &Value) -> String {
    let mut v = json!([
        "video-v1",
        a["uuid"],
        crate::indexer::modified_key(a),
        a["original_bytes"],
        a["duration"],
        MODEL,
        REV,
        o["locales"],
        o["frame_interval_seconds"],
        o["duplicate"]
    ]);
    if o["quality"] == "medium" {
        v.as_array_mut().unwrap().push(json!("medium"))
    }
    digest(v)
}
pub fn dedupe(v: &[Vec<f32>], threshold: f32) -> Vec<usize> {
    let mut kept: Vec<usize> = vec![];
    for (i, x) in v.iter().enumerate() {
        if kept
            .last()
            .is_none_or(|&j| v[j].iter().zip(x).map(|(a, b)| a * b).sum::<f32>() < threshold)
        {
            kept.push(i)
        }
    }
    kept
}
pub fn choose(candidates: &[Value]) -> Option<&Value> {
    let quality = |c: &Value| {
        let lang = strv(c, "locale")
            .split(['-', '_'])
            .next()
            .unwrap_or("")
            .to_lowercase();
        let confidence = c["mean_confidence"].as_f64().unwrap_or(0.);
        let words = c["words"].as_u64().unwrap_or(0);
        if !c["error"].is_null() || lang.is_empty() || array(&c["segments"]).is_empty() {
            return None;
        }
        if c["language"]["dominant"] == lang {
            Some((
                1,
                c["language"]["hypotheses"][lang].as_f64().unwrap_or(0.)
                    * if confidence == 0. { 0.5 } else { confidence },
                words,
            ))
        } else if words <= 3 && confidence >= 0.85 {
            Some((0, confidence, 0))
        } else {
            None
        }
    };
    candidates
        .iter()
        .filter_map(|c| quality(c).map(|q| (q, c)))
        .max_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
        .map(|x| x.1)
}
pub fn pending(db: &Connection, a: &Value, fp: &str, retry: bool) -> Result<bool> {
    Ok(db
        .query_row(
            "SELECT status,attempts FROM videos WHERE uuid=? AND fingerprint=?",
            params![strv(a, "uuid"), fp],
            |r| {
                let s: String = r.get(0)?;
                Ok(s != "done" && (s != "failed" || retry || r.get::<_, i64>(1)? < 3))
            },
        )
        .optional()?
        .unwrap_or(true))
}
pub fn prune(db: &mut Connection, h: &Path, keep: &HashSet<&str>) -> Result<()> {
    let tx = db.transaction()?;
    let gone: Vec<String> = tx
        .prepare(
            "SELECT uuid FROM videos UNION SELECT uuid FROM frames UNION SELECT uuid FROM texts",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?
        .into_iter()
        .filter(|u| !keep.contains(u.as_str()))
        .collect();
    for u in &gone {
        for table in ["texts", "frames", "videos"] {
            tx.execute(&format!("DELETE FROM {table} WHERE uuid=?"), [u])?;
        }
    }
    tx.commit()?;
    let root = h.join("video-frames");
    ensure!(!root.is_symlink());
    for u in gone {
        if uuid::Uuid::parse_str(&u).is_ok() {
            let p = root.join(u);
            if p.is_dir() && !p.is_symlink() {
                fs::remove_dir_all(p)?
            }
        }
    }
    Ok(())
}
fn analyze(
    h: &Path,
    c: &Value,
    db: &mut Connection,
    a: &Value,
    fp: &str,
    model: &Vision,
) -> Result<()> {
    let start = Instant::now();
    let id = strv(a, "uuid");
    crate::server::canonical(id)?;
    let o = options(c);
    let root = h.join("video-work");
    private_dir(&root)?;
    let tmp = tempfile::tempdir_in(&root)?;
    let file = fetch::fetch(h, c, a, &tmp.path().join("original"))?;
    let locales = array(&o["locales"])
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(",");
    let result: Value = serde_json::from_slice(&fetch::run(
        Command::new(helper(h)?)
            .arg("analyze")
            .arg(&file)
            .arg(tmp.path())
            .args([&o["frame_interval_seconds"].to_string(), "1280", &locales]),
        300 + 10 * a["duration"].as_f64().unwrap_or(600.) as u64,
    )?)?;
    let frames = array(&result["frames"]);
    ensure!(!frames.is_empty() && frames.len() == array(&result["pages"]).len());
    let mut vectors = vec![];
    let decode = |chunk: &[Value]| {
        chunk
            .par_iter()
            .map(|f| model::pixels(Path::new(strv(f, "path"))))
            .collect::<Result<Vec<_>>>()
    };
    let mut chunks = frames.chunks(16);
    let mut images = decode(chunks.next().context("No video frames")?)?;
    loop {
        let next = chunks.next().unwrap_or_default();
        let (batch, prepared) = rayon::join(|| model.images(&images), || decode(next));
        vectors.extend(batch?);
        if next.is_empty() {
            break;
        }
        images = prepared?;
    }
    let keep = dedupe(&vectors, o["duplicate"].as_f64().unwrap() as f32);
    let root = h.join("video-frames");
    private_dir(&root)?;
    let dir = root.join(id);
    private_dir(&dir)?;
    let mut names = vec![];
    let mut times = vec![];
    let mut texts: Vec<(usize, f64, f64, String)> = vec![];
    let mut last = None;
    for (j, &i) in keep.iter().enumerate() {
        let f = &frames[i];
        let t = f["time"].as_f64().context("Frame time")?;
        times.push(t);
        let name = format!(
            "{:09}-{}.jpg",
            (t * 1000.).round() as u64,
            uuid::Uuid::new_v4()
        );
        atomic(
            &dir.join(&name),
            &thumbnails::jpeg(model::decode(Path::new(strv(f, "path")))?, 480)?,
        )?;
        names.push(name);
        let mut unique = HashSet::new();
        let text = array(&result["pages"][i]["lines"])
            .iter()
            .filter(|l| l["confidence"].as_f64().unwrap_or(0.) >= 0.4)
            .map(|l| strv(l, "text").trim())
            .filter(|s| s.chars().count() >= 2 && unique.insert(*s))
            .collect::<Vec<_>>()
            .join(" · ");
        if text.is_empty() {
            last = None;
            continue;
        }
        if let Some(prev) = texts.last_mut()
            && prev.3 == text
            && last == j.checked_sub(1)
        {
            prev.2 = t
        } else {
            texts.push((j, t, t, text))
        }
        last = Some(j)
    }
    let chosen = choose(array(&result["candidates"]));
    let tx = db.transaction()?;
    for table in ["texts", "frames"] {
        tx.execute(&format!("DELETE FROM {table} WHERE uuid=?"), [id])?;
    }
    let mut ids = vec![];
    for (j, &i) in keep.iter().enumerate() {
        tx.execute(
            "INSERT INTO frames(uuid,t,embedding,thumb) VALUES(?,?,?,?)",
            params![
                id,
                times[j],
                bytemuck::cast_slice::<f32, u8>(&vectors[i]),
                names[j]
            ],
        )?;
        ids.push(tx.last_insert_rowid())
    }
    let sql = "INSERT INTO texts(uuid,kind,start,end,frame_id,text) VALUES(?,?,?,?,?,?)";
    for (j, s, e, text) in &texts {
        tx.execute(sql, params![id, "on_screen", s, e, ids[*j], text])?;
    }
    let mut said = 0;
    if let Some(chosen) = chosen {
        for s in array(&chosen["segments"]) {
            let t = s["start"].as_f64().context("Segment time")?;
            let j = times.partition_point(|x| *x <= t + 0.25).saturating_sub(1);
            let text = strv(s, "text").trim();
            if !text.is_empty() {
                tx.execute(
                    sql,
                    params![id, "said", t, s["end"].as_f64().unwrap_or(t), ids[j], text],
                )?;
                said += 1
            }
        }
    }
    tx.execute("INSERT OR REPLACE INTO videos(uuid,fingerprint,status,attempts,duration,sampled,kept,language,said,on_screen,seconds,bytes,indexed_at) VALUES(?,?,'done',0,?,?,?,?,?,?,?,?,?)",params![id,fp,result["duration"].as_f64(),frames.len(),keep.len(),chosen.map(|v|strv(v,"locale")),said,texts.len(),start.elapsed().as_secs_f64(),file.metadata()?.len(),now()])?;
    tx.commit()?;
    for f in fs::read_dir(dir)? {
        let f = f?;
        let name = f.file_name().to_string_lossy().to_string();
        if name.ends_with(".jpg") && !names.contains(&name) && f.file_type()?.is_file() {
            fs::remove_file(f.path())?
        }
    }
    Ok(())
}
pub fn index(h: &Path, limit: Option<usize>, ids: &[String], retry: bool) -> Result<Value> {
    let _guard = lock(h, "video.lock")?;
    let work = h.join("video-work");
    if work.is_dir() && !work.is_symlink() {
        for entry in fs::read_dir(&work)?.flatten() {
            let p = entry.path();
            if p.is_dir() && !p.is_symlink() {
                let _ = fs::remove_dir_all(p);
            }
        }
    }
    let c = settings(h)?;
    let o = options(&c);
    let mut db = writer(h, true)?;
    let mut assets = metadata(
        &Store::new(h.to_owned()).db()?,
        "SELECT metadata FROM assets WHERE json_extract(metadata,'$.media_type')='video'",
    )?;
    prune(
        &mut db,
        h,
        &assets.iter().map(|a| strv(a, "uuid")).collect(),
    )?;
    assets.sort_by(|a, b| strv(b, "date").cmp(strv(a, "date")));
    state(
        &db,
        json!({"started_at":now(),"finished_at":null,"paused":null,"error":null,"processed_this_run":0}),
    )?;
    let mut model = None;
    let mut done = 0;
    let mut failed = 0;
    let start = Instant::now();
    for a in assets {
        if done + failed >= limit.unwrap_or(usize::MAX) {
            break;
        }
        let id = strv(&a, "uuid");
        if !ids.is_empty() && !ids.iter().any(|u| u.eq_ignore_ascii_case(id)) {
            continue;
        }
        let fp = fingerprint(&a, &o);
        if !pending(&db, &a, &fp, retry)? {
            continue;
        }
        if (fs2::available_space(h)? as f64)
            < o["min_free_gb"].as_f64().unwrap() * 1073741824.
                + 2. * a["original_bytes"].as_f64().unwrap_or(0.)
        {
            state(
                &db,
                json!({"paused":"low disk: free space below the configured floor"}),
            )?;
            drop(db);
            crate::vectors::refresh(h)?;
            return Ok(json!({"paused":"low disk","done":done,"failed":failed}));
        }
        if model.is_none() {
            model = Some(Vision::load(false)?)
        }
        if analyze(h, &c, &mut db, &a, &fp, model.as_ref().unwrap()).is_ok() {
            done += 1
        } else {
            db.execute("INSERT INTO videos(uuid,fingerprint,status,error,attempts,indexed_at) VALUES(?,?,'failed','Video analysis failed',1,?) ON CONFLICT(uuid) DO UPDATE SET attempts=CASE WHEN fingerprint=excluded.fingerprint THEN attempts+1 ELSE 1 END,fingerprint=excluded.fingerprint,status='failed',error=excluded.error,indexed_at=excluded.indexed_at",params![id,fp,now()])?;
            failed += 1
        }
        state(
            &db,
            json!({"last_video_at":now(),"processed_this_run":done+failed,"average_seconds":start.elapsed().as_secs_f64()/(done+failed) as f64}),
        )?;
    }
    state(&db, json!({"finished_at":now()}))?;
    drop(db);
    crate::vectors::refresh(h)?;
    Ok(json!({"done":done,"failed":failed}))
}
