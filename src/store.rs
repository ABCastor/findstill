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
use crate::video_store::{self, Frames, label};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::{Instant, SystemTime},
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
pub type Signature = [Option<(SystemTime, u64)>; 2];
pub fn signature(path: &Path) -> Signature {
    [path.to_owned(), path.with_extension("sqlite3-wal")].map(|p| {
        let m = p.metadata().ok()?;
        // SQLite can create an empty WAL when a reader opens the database.
        if m.len() == 0 && p != path {
            return None;
        }
        Some((m.modified().ok()?, m.len()))
    })
}
pub fn reader(p: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_secs(30))?;
    Ok(db)
}
pub fn add_vector(v: &mut Vec<f32>, b: &[u8]) -> Result<()> {
    ensure!(b.len() == 768 * 4, "Invalid vector length");
    v.extend(b.as_chunks::<4>().0.iter().copied().map(f32::from_le_bytes));
    Ok(())
}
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
    AssetRow::new(a).public_base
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
struct AssetRow {
    uuid: String,
    date: String,
    date_day: String,
    place: String,
    place_folded: String,
    persons: Vec<String>,
    is_video: bool,
    duration: Option<f64>,
    public_base: Value,
}
impl AssetRow {
    fn new(a: &Value) -> Self {
        let date = strv(a, "date").to_owned();
        let place = strv(a, "place").to_owned();
        let mut row = Self {
            uuid: strv(a, "uuid").to_owned(),
            date_day: date.get(..10).unwrap_or("").to_owned(),
            date,
            place_folded: fold(&place),
            place,
            persons: array(&a["persons"])
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            is_video: a["media_type"] == "video",
            duration: a["duration"].as_f64(),
            public_base: public_base(a),
        };
        if row.is_video
            && let Some(duration) = row.duration
        {
            row.public_base["duration"] = json!(round(duration, 100.));
        }
        row
    }
}
#[derive(Default)]
pub struct Store {
    pub home: PathBuf,
    last_used: Option<Instant>,
    rows: Vec<AssetRow>,
    options: axum::body::Bytes,
    unindexed: Vec<AssetRow>,
    matrix: Vec<f32>,
    ids: HashMap<String, usize>,
    sig: Signature,
    frames: Frames,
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
    fn build_options(&self) -> Result<axum::body::Bytes> {
        let mut people = BTreeMap::new();
        let mut places = BTreeMap::new();
        let mut video = 0;
        let mut with_text = 0;
        for a in self.rows.iter().chain(&self.unindexed) {
            for name in &a.persons {
                *people.entry(name.as_str()).or_insert(0usize) += 1;
            }
            if !a.place.is_empty() {
                *places.entry(a.place.as_str()).or_insert(0usize) += 1;
            }
            if a.is_video {
                video += 1;
                with_text += usize::from(self.frames.text_uuids.contains(&a.uuid));
            }
        }
        let total = self.rows.len() + self.unindexed.len();
        let persons: Vec<_> = people.keys().copied().collect();
        let places_list: Vec<_> = places.keys().copied().collect();
        let mut person_counts: Vec<_> = people.into_iter().collect();
        let mut place_counts: Vec<_> = places.into_iter().collect();
        person_counts.sort_by_key(|x| std::cmp::Reverse(x.1));
        place_counts.sort_by_key(|x| std::cmp::Reverse(x.1));
        place_counts.truncate(200);
        Ok(serde_json::to_vec(&json!({"persons":persons,"places":places_list,"person_counts":person_counts,"place_counts":place_counts,"counts":{"total":total,"image":total-video,"video":video,"with_text":with_text}}))?.into())
    }
    pub fn status(&mut self) -> Result<Value> {
        let mut v = json!({"indexed":0,"failed":0,"library_total":0});
        let mut ids = HashSet::new();
        if self.home.join("index.sqlite3").exists() {
            let d = self.db()?;
            v = state(&d)?;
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
        !self.matrix.is_empty() || !self.frames.matrix.is_empty()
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
        let sig = signature(&self.home.join("index.sqlite3"));
        let changed = self.sig != sig;
        let reload_rows = changed || (vectors && self.matrix.is_empty() && !self.rows.is_empty());
        if reload_rows {
            self.options = Default::default();
            self.rows = Vec::new();
            self.unindexed = Vec::new();
            self.ids = HashMap::new();
            self.matrix = Vec::new();
            if sig[0].is_some() {
                let db = self.db()?;
                let sql = if vectors {
                    "SELECT metadata,embedding FROM assets ORDER BY rowid"
                } else {
                    "SELECT metadata,typeof(embedding)<>'null' FROM assets ORDER BY rowid"
                };
                let mut stmt = db.prepare(sql)?;
                let mut rows = stmt.query([])?;
                while let Some(r) = rows.next()? {
                    let a = AssetRow::new(&serde_json::from_str(r.get_ref(0)?.as_str()?)?);
                    if vectors {
                        if matches!(r.get_ref(1)?, rusqlite::types::ValueRef::Null) {
                            self.unindexed.push(a);
                            continue;
                        }
                        add_vector(&mut self.matrix, r.get_ref(1)?.as_blob()?)?;
                    } else if !r.get::<_, bool>(1)? {
                        self.unindexed.push(a);
                        continue;
                    }
                    self.ids.insert(a.uuid.clone(), self.rows.len());
                    self.rows.push(a);
                }
            }
        }
        let vsig = signature(&self.home.join("video-index.sqlite3"));
        let video_changed = if vsig[0].is_none() {
            self.frames = Frames::default();
            self.video.take().is_some()
        } else {
            self.video()?;
            if let Some(db) = self.video.as_ref() {
                self.frames
                    .refresh(vsig, db, &self.ids, reload_rows, vectors)?
            } else {
                self.frames = Frames::default();
                false
            }
        };
        if reload_rows || video_changed || self.options.is_empty() {
            self.options = self.build_options()?;
        }
        self.sig = sig;
        Ok(())
    }
    pub fn search(&mut self, p: &Value, vector: Option<&[f32]>) -> Result<Value> {
        self.refresh(vector.is_some())?;
        let q = strv(p, "q").trim();
        let limit = p["limit"].as_u64().unwrap_or(60) as usize;
        let mut pool: Vec<_> = (0..self.rows.len()).collect();
        let place = fold(strv(p, "place"));
        let person = strv(p, "person");
        let from = strv(p, "date_from");
        let to = strv(p, "date_to");
        let media = strv(p, "media_type");
        let text = matches!(strv(p, "has_text"), "1" | "true");
        if text
            || ![&place, person, from, to, media]
                .iter()
                .all(|s| s.is_empty())
        {
            pool.retain(|&i| {
                let a = &self.rows[i];
                (media.is_empty() || a.is_video == (media == "video"))
                    && (!text || a.is_video && self.frames.text_uuids.contains(&a.uuid))
                    && a.date_day.as_str() >= from
                    && (to.is_empty() || a.date_day.as_str() <= to)
                    && (place.is_empty() || a.place_folded.contains(&place))
                    && (person.is_empty() || a.persons.iter().any(|s| s == person))
            })
        }
        let total = pool.len();
        if total == 0 || vector.is_none() && q.is_empty() {
            pool.sort_by(|&i, &j| self.rows[j].date.cmp(&self.rows[i].date));
            return Ok(
                json!({"total":total,"results":pool.iter().take(limit).map(|&i|&self.rows[i].public_base).collect::<Vec<_>>()}),
            );
        }
        let db = self.video.as_mut();
        let fts = move || match db {
            Some(db) if !q.is_empty() => video_store::hits(db, q),
            _ => Ok(vec![]),
        };
        let ((mut best, frame_scores), text_hits) = if let Some(v) = vector {
            let photos = &self.matrix;
            let frames = &self.frames.matrix;
            rayon::join(
                || rayon::join(|| scores(photos, v), || scores(frames, v)),
                fts,
            )
        } else {
            ((vec![0.; self.rows.len()], vec![]), fts())
        };
        let mut seen: Vec<Option<(usize, f32)>> = vec![None; self.rows.len()];
        for (j, s) in frame_scores.into_iter().enumerate() {
            if let Some(i) = self.frames.rows[j].asset_idx {
                best[i] = best[i].max(s);
                if seen[i].is_none_or(|x| s > x.1) {
                    seen[i] = Some((j, s));
                }
            }
        }
        let allowed =
            (total != self.rows.len()).then(|| pool.iter().copied().collect::<HashSet<_>>());
        let mut fused = HashMap::new();
        let mut ranks = HashMap::new();
        if vector.is_some() {
            let cmp = |&i: &usize, &j: &usize| best[j].total_cmp(&best[i]).then(i.cmp(&j));
            let depth = VISUAL_DEPTH.max(limit);
            if pool.len() > depth {
                pool.select_nth_unstable_by(depth, cmp);
                pool.truncate(depth)
            }
            pool.sort_unstable_by(cmp);
            for (r, i) in pool.into_iter().enumerate() {
                ranks.insert(i, r);
                fused.insert(i, 1. / (RRF_K + 1 + r) as f64);
            }
        }
        let mut hits = HashMap::new();
        let phrase = fold(&words(q).join(" "));
        for h in text_hits? {
            let Some(&i) = self.ids.get(strv(&h, "uuid")) else {
                continue;
            };
            if allowed.as_ref().is_some_and(|s| !s.contains(&i)) || hits.contains_key(&i) {
                continue;
            }
            let r = hits.len();
            let weight = if phrase.contains(' ')
                && fold(&words(strv(&h, "text")).join(" ")).contains(&phrase)
            {
                PHRASE_WEIGHT
            } else {
                1.
            };
            *fused.entry(i).or_default() += weight / (RRF_K + 1 + r) as f64;
            hits.insert(i, (r, h));
        }
        let mut order: Vec<_> = fused.keys().copied().collect();
        order.sort_by(|&i, &j| {
            fused[&j]
                .total_cmp(&fused[&i])
                .then(best[j].total_cmp(&best[i]))
                .then(i.cmp(&j))
        });
        let mut results = vec![];
        for i in order.into_iter().take(limit) {
            let mut a = self.rows[i].public_base.clone();
            a["score"] = json!(vector.map(|_| best[i]));
            if self.rows[i].is_video {
                let mut moments = vec![];
                if let Some((j, s)) = seen[i] {
                    let video_store::Frame {
                        id,
                        uuid: u,
                        time: t,
                        ..
                    } = &self.frames.rows[j];
                    moments.push(json!({"kind":"seen","time":round(*t,100.),"time_label":label(*t),"score":round(s as f64,10000.),"frame_id":id,"frame_url":format!("/api/assets/{u}/frames/{id}")}))
                }
                if let Some((r, h)) = hits.get(&i) {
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
            }
            results.push(a)
        }
        Ok(json!({"results":results,"total":total}))
    }
}
