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
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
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
    if video && let Some(d) = a["duration"].as_f64() {
        v["duration"] = json!(round(d, 100.))
    }
    if let Some(m) = array(&a["moments"]).first() {
        v["moment"] = m.clone();
        v["moments"] = a["moments"].clone();
        if m["frame_url"].is_string() {
            v["poster_url"] = v["thumbnail_url"].take();
            v["thumbnail_url"] = m["frame_url"].clone();
            v["preview_scope"] = json!(format!("video frame at {}", strv(m, "time_label")))
        }
    }
    v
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
    rows: Vec<Value>,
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
    pub fn options(&self) -> Result<Value> {
        let mut people = BTreeSet::new();
        let mut places = BTreeSet::new();
        if self.home.join("index.sqlite3").exists() {
            for a in metadata(&self.db()?, "SELECT metadata FROM assets")? {
                people.extend(
                    array(&a["persons"])
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned),
                );
                if !strv(&a, "place").is_empty() {
                    places.insert(strv(&a, "place").to_owned());
                }
            }
        }
        Ok(json!({"persons":people,"places":places}))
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
    fn refresh(&mut self) -> Result<()> {
        let sig = signature(&self.home.join("index.sqlite3"));
        if self.sig == sig {
            return Ok(());
        }
        self.rows.clear();
        self.matrix.clear();
        self.ids.clear();
        if sig[0].is_some() {
            let db = self.db()?;
            let mut stmt =
                db.prepare("SELECT metadata,embedding FROM assets WHERE embedding IS NOT NULL")?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let mut a: Value = serde_json::from_str(r.get_ref(0)?.as_str()?)?;
                for k in ["path", "paths", "modified", "original_bytes"] {
                    a.as_object_mut().unwrap().remove(k);
                }
                self.ids
                    .insert(strv(&a, "uuid").to_owned(), self.rows.len());
                self.rows.push(a);
                add_vector(&mut self.matrix, r.get_ref(1)?.as_blob()?)?
            }
        }
        self.sig = sig;
        Ok(())
    }
    pub fn search(&mut self, p: &Value, vector: Option<&[f32]>) -> Result<Value> {
        self.refresh()?;
        let q = strv(p, "q").trim();
        let limit = p["limit"].as_u64().unwrap_or(60) as usize;
        let mut pool: Vec<_> = (0..self.rows.len()).collect();
        if ["person", "place", "date_from", "date_to", "media_type"]
            .iter()
            .any(|k| !strv(p, k).is_empty())
        {
            let place = fold(strv(p, "place"));
            pool.retain(|&i| {
                let a = &self.rows[i];
                let date = strv(a, "date").get(..10).unwrap_or("");
                (strv(p, "person").is_empty() || array(&a["persons"]).contains(&p["person"]))
                    && (place.is_empty() || fold(strv(a, "place")).contains(&place))
                    && date >= strv(p, "date_from")
                    && (strv(p, "date_to").is_empty() || date <= strv(p, "date_to"))
                    && (strv(p, "media_type").is_empty() || a["media_type"] == p["media_type"])
            })
        }
        let total = pool.len();
        if total == 0 || vector.is_none() && q.is_empty() {
            pool.sort_by(|&i, &j| strv(&self.rows[j], "date").cmp(strv(&self.rows[i], "date")));
            return Ok(
                json!({"total":total,"results":pool.iter().take(limit).map(|&i|public(&self.rows[i])).collect::<Vec<_>>()}),
            );
        }
        self.video()?;
        if let Some(db) = &self.video {
            self.frames
                .refresh(&self.home.join("video-index.sqlite3"), db)?
        }
        let mut best = vector
            .map(|v| scores(&self.matrix, v))
            .unwrap_or_else(|| vec![0.; self.rows.len()]);
        let mut seen: HashMap<usize, (usize, f32)> = HashMap::new();
        if let Some(v) = vector {
            for (j, s) in scores(&self.frames.matrix, v).into_iter().enumerate() {
                if let Some(&i) = self.ids.get(&self.frames.rows[j].1) {
                    best[i] = best[i].max(s);
                    if seen.get(&i).is_none_or(|x| s > x.1) {
                        seen.insert(i, (j, s));
                    }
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
        if !q.is_empty()
            && let Some(db) = &self.video
        {
            for h in video_store::hits(db, q)? {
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
            let mut a = self.rows[i].clone();
            a["score"] = json!(vector.map(|_| best[i]));
            if a["media_type"] == "video" {
                let mut moments = vec![];
                if let Some(&(j, s)) = seen.get(&i) {
                    let (id, u, t) = &self.frames.rows[j];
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
                a["moments"] = json!(moments)
            }
            results.push(public(&a))
        }
        Ok(json!({"results":results,"total":total}))
    }
}
pub fn benchmark() -> Value {
    use half::{f16, slice::HalfFloatSliceExt};
    let mut seed = 1234567u32;
    let mut sample = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed as f32 / u32::MAX as f32 - 0.5) / 8.
    };
    let m: Vec<_> = (0..43000 * 768).map(|_| sample()).collect();
    let q: Vec<_> = (0..768).map(|_| sample()).collect();
    let mut half = vec![f16::ZERO; m.len()];
    half.convert_from_f32_slice(&m);
    let measure = |mut f: Box<dyn FnMut() -> Vec<f32> + '_>| {
        let mut times = vec![];
        let mut v = vec![];
        for _ in 0..15 {
            let t = std::time::Instant::now();
            v = std::hint::black_box(f());
            times.push(t.elapsed().as_micros())
        }
        times.sort();
        let mut top: Vec<_> = (0..v.len()).collect();
        top.sort_by(|&i, &j| v[j].total_cmp(&v[i]));
        top.truncate(60);
        (times[7], top)
    };
    let (full, a) = measure(Box::new(|| scores(&m, &q)));
    let (half_us, b) = measure(Box::new(|| {
        let mut out = vec![];
        let mut buf = vec![0.; 768 * 128];
        for block in half.chunks(768 * 128) {
            let x = &mut buf[..block.len()];
            block.convert_to_f32_slice(x);
            out.extend(scores(x, &q))
        }
        out
    }));
    json!({"rows":43000,"f32_median_us":full,"f16_median_us":half_us,"same_top60_order":a==b,"top60_overlap":a.iter().filter(|i|b.contains(i)).count()})
}
