pub const SCHEMA: &str = r#"
                PRAGMA journal_mode=WAL;
                CREATE TABLE IF NOT EXISTS assets (
                    uuid TEXT PRIMARY KEY, metadata TEXT NOT NULL, fingerprint TEXT,
                    embedding BLOB, error TEXT, generation TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS state (key TEXT PRIMARY KEY, value TEXT);
                CREATE INDEX IF NOT EXISTS assets_indexed ON assets(uuid) WHERE embedding IS NOT NULL;
                CREATE INDEX IF NOT EXISTS assets_failed ON assets(uuid) WHERE error IS NOT NULL;
            "#;
use crate::{
    ocr,
    vectors::{self, Snapshot},
    video_store::{self, label},
};
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::Instant,
};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};
const RRF_K: usize = 60;
const VISUAL_DEPTH: usize = 300;
const PHRASE_WEIGHT: f64 = 1.5;
pub fn strv<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
pub fn array(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
pub fn fold(s: &str) -> String {
    s.to_lowercase()
        .replace('ß', "ss")
        .nfkd()
        .filter(|c| !is_combining_mark(*c))
        .collect()
}
pub fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}
fn snippet(s: &str, q: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let n = s.chars().count();
    if n <= 160 {
        return s;
    }
    let f = fold(&s);
    let p = words(&fold(q))
        .iter()
        .filter_map(|w| f.find(w).map(|i| f[..i].chars().count()))
        .min()
        .unwrap_or(0);
    let start = p.saturating_sub(53).min(n - 160);
    format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        s.chars().skip(start).take(160).collect::<String>().trim(),
        if start + 160 < n { "…" } else { "" }
    )
}
pub fn reader(p: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_secs(30))?;
    Ok(db)
}
#[cfg(test)]
#[cfg(target_os = "macos")]
#[link(name = "Accelerate", kind = "framework")]
unsafe extern "C" {
    fn cblas_sgemv(
        order: i32,
        trans: i32,
        m: i32,
        n: i32,
        alpha: f32,
        a: *const f32,
        lda: i32,
        x: *const f32,
        incx: i32,
        beta: f32,
        y: *mut f32,
        incy: i32,
    );
}
#[cfg(test)]
pub fn scores(m: &[f32], q: &[f32]) -> Vec<f32> {
    assert_eq!(q.len(), 768);
    let n = m.len() / 768;
    if n == 0 {
        return vec![];
    }
    #[cfg(target_os = "macos")]
    {
        let mut out = vec![0.; n];
        // Row-major, no transpose. All buffers contain n full rows or one 768-vector.
        unsafe {
            cblas_sgemv(
                101,
                111,
                n.try_into().unwrap(),
                768,
                1.,
                m.as_ptr(),
                768,
                q.as_ptr(),
                1,
                0.,
                out.as_mut_ptr(),
                1,
            )
        }
        out
    }
    #[cfg(not(target_os = "macos"))]
    {
        m.chunks_exact(768)
            .map(|r| r.iter().zip(q).map(|(x, y)| x * y).sum())
            .collect()
    }
}
fn round(x: f64, n: f64) -> f64 {
    (x * n).round_ties_even() / n
}
pub fn public(a: &Value) -> Value {
    let mut v = public_base(a);
    if a["media_type"] == "video"
        && let Some(duration) = a["duration"].as_f64()
    {
        v["duration"] = json!(round(duration, 100.));
    }
    v
}
fn public_base(a: &Value) -> Value {
    let u = strv(a, "uuid");
    let video = a["media_type"] == "video";
    let mut v = json!({"thumbnail_url":format!("/api/assets/{u}/thumbnail"),"preview_url":format!("/api/assets/{u}/preview"),"preview_scope":if video{"local video poster"}else{"local derivative"}});
    for k in [
        "uuid",
        "filename",
        "date",
        "persons",
        "place",
        "media_type",
        "score",
    ] {
        v[k] = a[k].clone()
    }
    v
}
fn add_moments(v: &mut Value, moments: Vec<Value>) {
    if let Some(m) = moments.first() {
        v["moment"] = m.clone();
        if m["frame_url"].is_string() {
            v["poster_url"] = v["thumbnail_url"].take();
            v["thumbnail_url"] = m["frame_url"].clone();
            v["preview_scope"] = json!(format!("video frame at {}", strv(m, "time_label")))
        }
        v["moments"] = Value::Array(moments);
    }
}
pub fn metadata(db: &Connection, sql: &str) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(sql)?;
    let mut rows = stmt.query([])?;
    let mut out = vec![];
    while let Some(r) = rows.next()? {
        out.push(serde_json::from_str(r.get_ref(0)?.as_str()?)?)
    }
    Ok(out)
}
fn running(p: PathBuf) -> bool {
    fs::File::open(p).is_ok_and(|f| f.try_lock().is_err())
}
fn state(db: &Connection) -> Result<Value> {
    let mut v = json!({});
    let mut stmt = db.prepare("SELECT key,value FROM state")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        v[r.get::<_, String>(0)?] = serde_json::from_str(r.get_ref(1)?.as_str()?)?
    }
    Ok(v)
}
#[derive(Default)]
pub struct Store {
    pub home: PathBuf,
    last_used: Option<Instant>,
    options: axum::body::Bytes,
    snapshot: Option<Snapshot>,
    loaded: bool,
    photo: Option<Connection>,
    video: Option<Connection>,
}
impl Store {
    pub fn new(home: PathBuf) -> Self {
        Self {
            home,
            ..Self::default()
        }
    }
    pub fn db(&self) -> Result<Connection> {
        reader(&self.home.join("index.sqlite3"))
    }
    pub fn video(&mut self) -> Result<Option<&Connection>> {
        let p = self.home.join("video-index.sqlite3");
        if self.video.is_none() && p.exists() {
            self.video = Some(reader(&p)?)
        }
        Ok(self.video.as_ref())
    }
    pub fn asset(&self, u: &str) -> Result<Value> {
        let s: String = self.db()?.query_row(
            "SELECT metadata FROM assets WHERE uuid=? OR uuid=lower(?)",
            [u, u],
            |r| r.get(0),
        )?;
        Ok(serde_json::from_str(&s)?)
    }
    pub fn options(&mut self) -> Result<axum::body::Bytes> {
        self.refresh(false)?;
        Ok(self.options.clone())
    }
    pub fn status(&mut self) -> Result<Value> {
        let mut v = json!({"indexed":0,"failed":0,"library_total":0});
        let mut ids = HashSet::new();
        let mut ocr_indexed = 0u64;
        if self.home.join("index.sqlite3").exists() {
            let d = self.db()?;
            v = state(&d)?;
            if d.table_exists(None, "photo_texts")? {
                ocr_indexed=d.query_row("SELECT count(*) FROM photo_texts t JOIN assets a ON a.uuid=t.uuid AND a.fingerprint IS t.fingerprint",[],|r|r.get(0))?;
            }
            v.as_object_mut()
                .unwrap()
                .entry("library_total")
                .or_insert(json!(0));
            for (k, c) in [("indexed", "embedding"), ("failed", "error")] {
                v[k] = json!(d.query_row(
                    &format!("SELECT count(*) FROM assets WHERE {c} IS NOT NULL"),
                    [],
                    |r| r.get::<_, i64>(0)
                )?)
            }
            ids = d
                .prepare(
                    "SELECT uuid FROM assets WHERE json_extract(metadata,'$.media_type')='video'",
                )?
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<_>>()?
        }
        v["ocr_indexed"] = json!(ocr_indexed);
        v["indexing"] = json!(running(self.home.join("index.lock")));
        let mut video = json!({"indexing":running(self.home.join("video.lock")),"total":ids.len(),"done":0,"failed":0,"frames":0,"said_segments":0,"on_screen_segments":0});
        if let Some(d) = self.video()? {
            let extra = state(d)?;
            for k in [
                "started_at",
                "finished_at",
                "last_video_at",
                "paused",
                "error",
                "average_seconds",
                "processed_this_run",
            ] {
                if let Some(x) = extra.get(k) {
                    video[k] = x.clone()
                }
            }
            let mut stmt = d.prepare("SELECT uuid,status FROM videos")?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let s = r.get_ref(1)?.as_str()?;
                if matches!(s, "done" | "failed") && ids.contains(r.get_ref(0)?.as_str()?) {
                    video[s] = json!(video[s].as_u64().unwrap() + 1)
                }
            }
            for (k, sql) in [
                ("frames", "frames"),
                ("said_segments", "texts WHERE kind='said'"),
                ("on_screen_segments", "texts WHERE kind='on_screen'"),
            ] {
                video[k] = json!(
                    d.query_row(&format!("SELECT count(*) FROM {sql}"), [], |r| r
                        .get::<_, u64>(0))?
                )
            }
        }
        video["pending"] = json!(
            (ids.len() as u64)
                .saturating_sub(video["done"].as_u64().unwrap())
                .saturating_sub(video["failed"].as_u64().unwrap())
        );
        v["video"] = video;
        Ok(v)
    }
    pub fn vectors_loaded(&self) -> bool {
        self.loaded
    }
    pub fn unload(&mut self, idle_seconds: u64) -> bool {
        if self
            .last_used
            .is_some_and(|t| t.elapsed().as_secs() < idle_seconds)
            || (self.last_used.is_none() && self.video.is_none())
        {
            return false;
        }
        *self = Self::new(std::mem::take(&mut self.home));
        true
    }
    pub fn refresh(&mut self, vectors: bool) -> Result<()> {
        self.last_used = Some(Instant::now());
        let sig = vectors::signature(&self.home);
        if self
            .snapshot
            .as_ref()
            .is_none_or(|s| s.sig() != sig || vectors && !s.has_vectors())
        {
            let snapshot = Snapshot::load(&self.home, vectors)?;
            let photo = if snapshot.fts() {
                Some(self.db()?)
            } else {
                None
            };
            let video = if snapshot.sig()[2][0] != 0 {
                Some(reader(&self.home.join("video-index.sqlite3"))?)
            } else {
                None
            };
            self.options = axum::body::Bytes::copy_from_slice(snapshot.options()?);
            self.photo = photo;
            self.video = video;
            self.loaded = false;
            self.snapshot = Some(snapshot);
        }
        self.loaded |= vectors;
        Ok(())
    }
    pub fn search(&mut self, p: &Value, vector: Option<&[f32]>) -> Result<Value> {
        let similar = strv(p, "similar");
        self.refresh(vector.is_some() || !similar.is_empty())?;
        let view = self
            .snapshot
            .as_ref()
            .context("Index unavailable")?
            .view()?;
        let q = strv(p, "q").trim();
        let limit = p["limit"].as_u64().unwrap_or(60) as usize;
        let seed = if similar.is_empty() {
            None
        } else {
            Some(
                view.find(similar)
                    .or_else(|| view.find(&similar.to_lowercase()))
                    .context("Unknown similarity asset")?,
            )
        };
        let stored = seed.map(|i| view.vector(i)).transpose()?;
        let vector: Option<&[f32; 768]> = match stored.as_ref() {
            Some(v) => Some(v),
            None => vector.map(TryInto::try_into).transpose()?,
        };
        let place = fold(strv(p, "place"));
        let person = strv(p, "person");
        let from = strv(p, "date_from");
        let to = strv(p, "date_to");
        let media = strv(p, "media_type");
        let text = matches!(strv(p, "has_text"), "1" | "true");
        let mut allowed = vec![true; view.assets.len()];
        if text
            || ![&place, person, from, to, media]
                .iter()
                .all(|s| s.is_empty())
        {
            for (a, ok) in view.assets.iter().zip(&mut allowed) {
                let day = view.string(a.date).get(..10).unwrap_or("");
                *ok = (media.is_empty() || (a.video != 0) == (media == "video"))
                    && (!text || a.text != 0)
                    && day >= from
                    && (to.is_empty() || day <= to)
                    && (place.is_empty() || view.string(a.place).contains(&place))
                    && (person.is_empty()
                        || view.string(a.people).split('\0').any(|s| s == person));
            }
        }
        if let Some(i) = seed {
            allowed[i] = false;
        }
        let mut pool: Vec<_> = (0..allowed.len()).filter(|&i| allowed[i]).collect();
        let total = pool.len();
        if total == 0 || vector.is_none() && q.is_empty() {
            pool.sort_by(|&i, &j| {
                view.string(view.assets[j].date)
                    .cmp(view.string(view.assets[i].date))
            });
            let results = pool
                .into_iter()
                .take(limit)
                .map(|i| view.data(i))
                .collect::<Result<Vec<_>>>()?;
            return Ok(json!({"total":total,"results":results}));
        }
        let photo = self.photo.as_mut();
        let video = self.video.as_mut();
        let fts = || -> Result<[Vec<Value>; 2]> {
            if q.is_empty() {
                return Ok([vec![], vec![]]);
            }
            let photos = match photo {
                Some(db) => ocr::hits(db, q)?,
                None => view
                    .legacy_hits(q)
                    .into_iter()
                    .map(|i| json!({"uuid":view.string(view.assets[i].uuid)}))
                    .collect(),
            };
            let videos = match video {
                Some(db) => video_store::hits(db, q)?,
                None => vec![],
            };
            Ok([photos, videos])
        };
        let (mut best, text_hits) = match vector {
            Some(v) if !q.is_empty() => rayon::join(|| view.score(v, &allowed), fts),
            Some(v) => (view.score(v, &allowed), Ok([vec![], vec![]])),
            None => (vec![0.; view.assets.len()], fts()),
        };
        let mut seen: Vec<Option<(usize, f32)>> = vec![None; view.assets.len()];
        if vector.is_some() {
            for (j, frame) in view.frames.iter().enumerate() {
                let i = frame.asset as usize;
                if i >= view.assets.len() {
                    continue;
                }
                let score = best[view.assets.len() + j];
                best[i] = best[i].max(score);
                if seen[i].is_none_or(|x| score > x.1) {
                    seen[i] = Some((j, score));
                }
            }
        }
        let text_hits = text_hits?;
        let visual_only = vector.is_some() && text_hits.iter().all(Vec::is_empty);
        let mut fused = HashMap::new();
        let mut ranks = HashMap::new();
        if vector.is_some() {
            let cmp = |&i: &usize, &j: &usize| best[j].total_cmp(&best[i]).then(i.cmp(&j));
            let depth = if visual_only {
                limit
            } else {
                VISUAL_DEPTH.max(limit)
            };
            if pool.len() > depth {
                pool.select_nth_unstable_by(depth, cmp);
                pool.truncate(depth)
            }
            pool.sort_unstable_by(cmp);
            if !visual_only {
                for (r, &i) in pool.iter().enumerate() {
                    ranks.insert(i, r);
                    fused.insert(i, 1. / (RRF_K + 1 + r) as f64);
                }
            }
        }
        let mut hits = HashMap::new();
        let phrase = fold(&words(q).join(" "));
        for group in text_hits {
            let mut r = 0;
            let mut unique = HashSet::new();
            for h in group {
                let Some(i) = view.find(strv(&h, "uuid")) else {
                    continue;
                };
                if !allowed[i] || !unique.insert(i) {
                    continue;
                }
                if hits.contains_key(&i) && h["kind"].is_null() {
                    continue;
                }
                let weight = if phrase.contains(' ')
                    && fold(&words(strv(&h, "text")).join(" ")).contains(&phrase)
                {
                    PHRASE_WEIGHT
                } else {
                    1.
                };
                *fused.entry(i).or_default() += weight / (RRF_K + 1 + r) as f64;
                if !h["kind"].is_null() || !hits.contains_key(&i) {
                    hits.insert(i, (r, h));
                }
                r += 1;
            }
        }
        let order = if visual_only {
            pool
        } else {
            let mut order: Vec<_> = fused.keys().copied().collect();
            order.sort_by(|&i, &j| {
                fused[&j]
                    .total_cmp(&fused[&i])
                    .then(best[j].total_cmp(&best[i]))
                    .then(i.cmp(&j))
            });
            order
        };
        let mut results = vec![];
        for i in order.into_iter().take(limit) {
            let mut a = view.data(i)?;
            a["score"] = json!(vector.map(|_| best[i]));
            if view.assets[i].video != 0 {
                let mut moments = vec![];
                if let Some((j, s)) = seen[i] {
                    let frame = &view.frames[j];
                    let (id, t, u) = (frame.id, &frame.time, view.string(view.assets[i].uuid));
                    moments.push(json!({"kind":"seen","time":round(*t,100.),"time_label":label(*t),"score":round(s as f64,10000.),"frame_id":id,"frame_url":format!("/api/assets/{u}/frames/{id}")}))
                }
                if let Some((r, h)) = hits.get(&i)
                    && h["start"].is_number()
                {
                    let m = json!({"kind":h["kind"],"time":round(h["start"].as_f64().unwrap(),100.),"time_label":h["time_label"],"frame_id":h["frame_id"],"frame_url":h["frame_url"],"snippet":snippet(strv(h,"text"),q)});
                    moments.insert(
                        if moments.is_empty() || r <= ranks.get(&i).unwrap_or(&fused.len()) {
                            0
                        } else {
                            1
                        },
                        m,
                    )
                }
                add_moments(&mut a, moments)
            } else if let Some((_, h)) = hits.get(&i)
                && h["kind"] == "on_screen"
            {
                add_moments(
                    &mut a,
                    vec![
                        json!({"kind":"on_screen","time":null,"time_label":null,"snippet":snippet(strv(h,"text"),q)}),
                    ],
                );
            }
            results.push(a)
        }
        Ok(json!({"results":results,"total":total}))
    }
}
