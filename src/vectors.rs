use crate::store::{array, fold, public, reader, strv, words};
use anyhow::{Context, Result, ensure};
use bytemuck::{Pod, Zeroable};
use half::{f16, slice::HalfFloatSliceExt};
use memmap2::{Mmap, MmapMut};
use rayon::prelude::*;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::File,
    io::{Seek, SeekFrom, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};

const W: usize = 768;
const MAGIC: [u8; 8] = *b"FSVEC001";
const FILE: &str = "vectors-v1.bin";
const HEADER: usize = size_of::<Header>();
pub type Signature = [[u64; 4]; 4];
pub fn signature(home: &Path) -> Signature {
    let mut sig = [[0; 4]; 4];
    for (i, name) in ["index.sqlite3", "video-index.sqlite3"].iter().enumerate() {
        let path = home.join(name);
        let path = if path.is_symlink() {
            path.canonicalize().unwrap_or(path)
        } else {
            path
        };
        for (j, p) in [path.clone(), path.with_extension("sqlite3-wal")]
            .iter()
            .enumerate()
        {
            if let Ok(m) = p.metadata()
                && (j == 0 || m.len() > 0)
            {
                sig[2 * i + j] = [m.ino(), m.len(), m.mtime() as u64, m.mtime_nsec() as u64];
            }
        }
    }
    sig
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Header {
    magic: [u8; 8],
    sig: Signature,
    len: u64,
    assets: u32,
    frames: u32,
    terms: u32,
    postings: u32,
    fts: u32,
    vectors: u32,
    options: Span,
}
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Span {
    start: u32,
    end: u32,
}
impl Span {
    fn push(bytes: &mut Vec<u8>, s: &str) -> Result<Self> {
        let start = bytes.len() as u32;
        bytes.extend(s.as_bytes());
        Ok(Self {
            start,
            end: bytes.len().try_into()?,
        })
    }
    fn range(self) -> std::ops::Range<usize> {
        self.start as usize..self.end as usize
    }
}
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Asset {
    pub uuid: Span,
    pub date: Span,
    pub place: Span,
    pub people: Span,
    pub data: Span,
    pub video: u32,
    pub text: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Frame {
    pub id: i64,
    pub time: f64,
    pub asset: u32,
    reserved: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Term {
    word: Span,
    rows: Span,
}
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Quantized {
    bytes: [i8; W],
    scale: f32,
}
impl Quantized {
    fn new(v: &[f32]) -> Self {
        let scale = v.iter().fold(0f32, |a, x| a.max(x.abs())) / 127.;
        let mut bytes = [0; W];
        if scale > 0. {
            for (dst, x) in bytes.iter_mut().zip(v) {
                *dst = (x / scale).round() as i8
            }
        }
        Self { bytes, scale }
    }
}
fn scalar(a: &[i8; W], b: &[i8; W]) -> i32 {
    a.iter()
        .zip(b)
        .map(|(&x, &y)| i32::from(x) * i32::from(y))
        .sum()
}
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "dotprod")]
unsafe fn sdot(a: &[i8; W], b: &[i8; W]) -> i32 {
    use std::arch::aarch64::*;
    let mut acc = [vdupq_n_s32(0); 4];
    // Both rows are fixed-size multiples of four NEON registers.
    for i in (0..W).step_by(64) {
        for (j, sum) in acc.iter_mut().enumerate() {
            let offset = i + j * 16;
            unsafe {
                *sum = vdotq_s32(
                    *sum,
                    vld1q_s8(a.as_ptr().add(offset)),
                    vld1q_s8(b.as_ptr().add(offset)),
                )
            }
        }
    }
    vaddvq_s32(vaddq_s32(
        vaddq_s32(acc[0], acc[1]),
        vaddq_s32(acc[2], acc[3]),
    ))
}
fn cosine(a: &[f16; W], b: &[f32; W]) -> f32 {
    #[cfg(target_arch = "aarch64")]
    // Each load is within a complete four-element chunk. NEON widening
    // preserves all half-precision values for float accumulation.
    unsafe {
        use std::arch::aarch64::*;
        let mut sums = [vdupq_n_f32(0.); 4];
        let mut norms = sums;
        for i in (0..W).step_by(16) {
            for (j, sum) in sums.iter_mut().enumerate() {
                let k = i + j * 4;
                let x = vcvt_f32_f16(vreinterpret_f16_u16(vld1_u16(a.as_ptr().add(k).cast())));
                *sum = vfmaq_f32(*sum, x, vld1q_f32(b.as_ptr().add(k)));
                norms[j] = vfmaq_f32(norms[j], x, x);
            }
        }
        let reduce = |v: [float32x4_t; 4]| {
            vaddvq_f32(vaddq_f32(vaddq_f32(v[0], v[1]), vaddq_f32(v[2], v[3])))
        };
        reduce(sums) / reduce(norms).sqrt().max(1e-12)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let (dot, norm) = a.iter().zip(b).fold((0f32, 0f32), |(dot, norm), (x, y)| {
            let x = x.to_f32();
            (dot + x * y, norm + x * x)
        });
        dot / norm.sqrt().max(1e-12)
    }
}

pub struct Snapshot {
    map: Mmap,
    h: Header,
}
pub struct View<'a> {
    pub assets: &'a [Asset],
    pub frames: &'a [Frame],
    ids: &'a [u32],
    quant: &'a [Quantized],
    exact: &'a [[f16; W]],
    terms: &'a [Term],
    postings: &'a [u32],
    strings: &'a [u8],
}
fn take<'a, T: Pod>(bytes: &mut &'a [u8], n: usize) -> Result<&'a [T]> {
    let (a, b) = bytes
        .split_at_checked(n * size_of::<T>())
        .context("Short vector cache")?;
    *bytes = b;
    bytemuck::try_cast_slice(a).map_err(|_| anyhow::anyhow!("Misaligned vector cache"))
}
impl Snapshot {
    fn open(file: &File, sig: Signature) -> Result<Self> {
        // The file is immutable after publication. Existing mappings remain
        // valid when an indexer atomically replaces the directory entry.
        let map = unsafe { Mmap::map(file)? };
        ensure!(map.len() >= HEADER);
        let h: Header = bytemuck::pod_read_unaligned(&map[..HEADER]);
        ensure!(h.magic == MAGIC && h.sig == sig && h.len == map.len() as u64 && h.vectors <= 1);
        let snapshot = Self { map, h };
        snapshot.view()?;
        Ok(snapshot)
    }
    pub fn load(home: &Path, vectors: bool) -> Result<Self> {
        let path = home.join(FILE);
        let sig = signature(home);
        if let Ok(file) = File::open(&path)
            && let Ok(s) = Self::open(&file, sig)
            && s.h.vectors == 1
        {
            return Ok(s);
        }
        let writable = vectors && std::env::var_os("FINDSTILL_READ_ONLY").is_none();
        let temp = if writable {
            tempfile::NamedTempFile::new_in(home).ok()
        } else {
            None
        };
        let mut file = match &temp {
            Some(t) => t.reopen()?,
            None => tempfile::tempfile()?,
        };
        build(&mut file, home, sig, vectors)?;
        let result = Self::open(&file, sig)?;
        // A racing commit leaves this request with its transaction's view.
        // Never publish that view under a newer signature.
        if let Some(t) = temp
            && signature(home) == sig
        {
            file.sync_all()?;
            t.persist(path)?;
        }
        Ok(result)
    }
    pub fn sig(&self) -> Signature {
        self.h.sig
    }
    pub fn has_vectors(&self) -> bool {
        self.h.vectors == 1
    }
    pub fn fts(&self) -> bool {
        self.h.fts != 0
    }
    pub fn options(&self) -> Result<&[u8]> {
        self.view()?
            .strings
            .get(self.h.options.range())
            .context("Invalid options")
    }
    pub fn view(&self) -> Result<View<'_>> {
        let h = self.h;
        let mut data = &self.map[HEADER..];
        let n = (h.assets as usize + h.frames as usize) * h.vectors as usize;
        let exact = take(&mut data, n)?;
        let quant = take(&mut data, n)?;
        // Pad the quantized matrix to align the frame timestamps.
        if n % 2 == 1 {
            take::<u32>(&mut data, 1)?;
        }
        let frames = take(&mut data, h.frames as usize)?;
        let assets = take(&mut data, h.assets as usize)?;
        let ids = take(&mut data, h.assets as usize)?;
        let terms = take(&mut data, h.terms as usize)?;
        let postings = take(&mut data, h.postings as usize)?;
        Ok(View {
            assets,
            frames,
            ids,
            quant,
            exact,
            terms,
            postings,
            strings: data,
        })
    }
}
impl View<'_> {
    pub fn string(&self, span: Span) -> &str {
        self.strings
            .get(span.range())
            .and_then(|b| std::str::from_utf8(b).ok())
            .unwrap_or_default()
    }
    pub fn find(&self, uuid: &str) -> Option<usize> {
        let j = self
            .ids
            .binary_search_by(|&i| {
                self.assets
                    .get(i as usize)
                    .map(|a| self.string(a.uuid))
                    .unwrap_or_default()
                    .cmp(uuid)
            })
            .ok()?;
        Some(self.ids[j] as usize)
    }
    pub fn data(&self, i: usize) -> Result<Value> {
        Ok(serde_json::from_str(self.string(self.assets[i].data))?)
    }
    pub fn vector(&self, i: usize) -> Result<[f32; W]> {
        let mut v = [0.; W];
        self.exact
            .get(i)
            .context("No stored vector")?
            .convert_to_f32_slice(&mut v);
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-12);
        for x in &mut v {
            *x /= norm
        }
        Ok(v)
    }
    pub fn legacy_hits(&self, q: &str) -> Vec<usize> {
        let tokens = words(&fold(q));
        let mut hits = Vec::new();
        for (i, word) in tokens.iter().take(16).enumerate() {
            let prefix = i + 1 == tokens.len().min(16) && word.chars().count() >= 3;
            let first = self
                .terms
                .partition_point(|t| self.string(t.word) < word.as_str());
            let mut rows = vec![];
            for t in &self.terms[first..] {
                let key = self.string(t.word);
                if key != word && !(prefix && key.starts_with(word)) {
                    break;
                }
                rows.extend_from_slice(self.postings.get(t.rows.range()).unwrap_or_default());
            }
            rows.sort_unstable();
            rows.dedup();
            if i == 0 {
                hits = rows
            } else {
                hits.retain(|x| rows.binary_search(x).is_ok())
            }
            if hits.is_empty() {
                break;
            }
        }
        hits.into_iter()
            .map(|x| x as usize)
            .filter(|&i| i < self.assets.len())
            .take(300)
            .collect()
    }
    pub fn score(&self, q: &[f32; W], allowed: &[bool]) -> Vec<f32> {
        let query = Quantized::new(q);
        let mut result = vec![0.; self.quant.len()];
        #[cfg(target_arch = "aarch64")]
        let neon = std::arch::is_aarch64_feature_detected!("dotprod");
        result
            .par_chunks_mut(512)
            .zip(self.quant.par_chunks(512))
            .for_each(|(scores, rows)| {
                for (out, r) in scores.iter_mut().zip(rows) {
                    #[cfg(target_arch = "aarch64")]
                    if neon {
                        // Runtime detection guards the optional dot-product extension.
                        *out =
                            unsafe { sdot(&r.bytes, &query.bytes) } as f32 * r.scale * query.scale;
                        continue;
                    }
                    *out = scalar(&r.bytes, &query.bytes) as f32 * r.scale * query.scale;
                }
            });
        let (photos, frames) = result.split_at_mut(self.assets.len());
        let rerank = |scores: &mut [f32], offset: usize| {
            let mut indices: Vec<_> = (0..scores.len())
                .filter(|&i| {
                    let a = if offset == 0 {
                        i
                    } else {
                        self.frames[i].asset as usize
                    };
                    allowed.get(a) == Some(&true)
                })
                .collect();
            if indices.len() > 256 {
                indices.select_nth_unstable_by(256, |&i, &j| scores[j].total_cmp(&scores[i]));
                indices.truncate(256);
            }
            for i in indices {
                scores[i] = cosine(&self.exact[offset + i], q)
            }
        };
        rayon::join(|| rerank(photos, 0), || rerank(frames, self.assets.len()));
        result
    }
}

fn store_row(map: &mut [u8], n: usize, i: usize, blob: &[u8]) -> Result<()> {
    ensure!(blob.len() == W * 4 && i < n, "Invalid embedding");
    let mut v = [0f32; W];
    bytemuck::cast_slice_mut(&mut v).copy_from_slice(blob);
    ensure!(v.iter().all(|x| x.is_finite()), "Invalid vector values");
    let (exact, quant) = map[HEADER..].split_at_mut(n * W * 2);
    bytemuck::cast_slice_mut::<_, f16>(&mut exact[i * W * 2..(i + 1) * W * 2])
        .convert_from_f32_slice(&v);
    let p = i * size_of::<Quantized>();
    quant[p..p + size_of::<Quantized>()].copy_from_slice(bytemuck::bytes_of(&Quantized::new(&v)));
    Ok(())
}

#[derive(Default)]
struct Options {
    people: BTreeMap<String, usize>,
    places: BTreeMap<String, usize>,
    total: usize,
    video: usize,
    with_text: usize,
}
impl Options {
    fn add(&mut self, a: &Value, text: bool) {
        self.total += 1;
        let video = a["media_type"] == "video";
        self.video += usize::from(video);
        self.with_text += usize::from(video && text);
        for s in array(&a["persons"]).iter().filter_map(Value::as_str) {
            *self.people.entry(s.into()).or_default() += 1
        }
        let place = strv(a, "place");
        if !place.is_empty() {
            *self.places.entry(place.into()).or_default() += 1
        }
    }
    fn json(self) -> String {
        let mut people: Vec<_> = self.people.iter().collect();
        let mut places: Vec<_> = self.places.iter().collect();
        people.sort_by_key(|x| std::cmp::Reverse(x.1));
        places.sort_by_key(|x| std::cmp::Reverse(x.1));
        places.truncate(200);
        json!({"persons":self.people.keys().collect::<Vec<_>>(),"places":self.places.keys().collect::<Vec<_>>(),"person_counts":people,"place_counts":places,"counts":{"total":self.total,"image":self.total-self.video,"video":self.video,"with_text":self.with_text}}).to_string()
    }
}
fn build(file: &mut File, home: &Path, sig: Signature, vectors: bool) -> Result<()> {
    let photo = (sig[0][0] != 0)
        .then(|| reader(&home.join("index.sqlite3")))
        .transpose()?;
    let video = (sig[2][0] != 0)
        .then(|| reader(&home.join("video-index.sqlite3")))
        .transpose()?;
    // Pin each read transaction before counting. Metadata, vector contents,
    // UUID lookup and frame ownership all use these same snapshots.
    let photo = photo
        .as_ref()
        .map(|d| d.unchecked_transaction())
        .transpose()?;
    let video = video
        .as_ref()
        .map(|d| d.unchecked_transaction())
        .transpose()?;
    let mut h = Header {
        magic: MAGIC,
        sig,
        vectors: vectors.into(),
        ..Header::zeroed()
    };
    let mut text = HashSet::<String>::new();
    if let Some(db) = &photo {
        h.assets = db.query_row(
            "SELECT count(*) FROM assets WHERE embedding IS NOT NULL",
            [],
            |r| r.get(0),
        )?;
        h.fts = crate::ocr::ready(db)?.into();
        if h.fts != 0 {
            for id in db
                .prepare("SELECT uuid FROM photo_texts WHERE ocr_text<>''")?
                .query_map([], |r| r.get::<_, String>(0))?
            {
                text.insert(id?);
            }
        }
    }
    if let Some(db) = &video {
        if vectors {
            h.frames = db.query_row("SELECT count(*) FROM frames", [], |r| r.get(0))?;
        }
        for id in db
            .prepare("SELECT DISTINCT uuid FROM texts WHERE kind IN ('said','on_screen')")?
            .query_map([], |r| r.get::<_, String>(0))?
        {
            text.insert(id?);
        }
    }
    let n = (h.assets as usize + h.frames as usize) * h.vectors as usize;
    let matrix_end = (HEADER + n * (W * 2 + size_of::<Quantized>())).next_multiple_of(8);
    file.set_len(matrix_end as u64)?;
    // Only this builder can access the temporary file until publication.
    let mut map = unsafe { MmapMut::map_mut(&*file)? };
    let mut strings = vec![];
    let mut rows = Vec::new();
    let mut frames = Vec::new();
    let mut lookup = HashMap::new();
    let mut inverted = BTreeMap::<String, Vec<u32>>::new();
    let mut opts = Options::default();
    if let Some(db) = &photo {
        let mut stmt = db.prepare(if vectors {
            "SELECT metadata,embedding FROM assets ORDER BY rowid"
        } else {
            "SELECT metadata,typeof(embedding)<>'null' FROM assets ORDER BY rowid"
        })?;
        let mut cursor = stmt.query([])?;
        while let Some(row) = cursor.next()? {
            let a: Value = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
            let uuid = strv(&a, "uuid");
            let has_text = text.contains(uuid);
            opts.add(&a, has_text);
            let index = u32::try_from(rows.len())?;
            if vectors {
                if row.get_ref(1)?.as_blob_or_null()?.is_none() {
                    continue;
                }
                store_row(&mut map, n, rows.len(), row.get_ref(1)?.as_blob()?)?;
            } else if !row.get::<_, bool>(1)? {
                continue;
            }
            lookup.insert(uuid.to_owned(), index);
            let people = array(&a["persons"])
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\0");
            let place = fold(strv(&a, "place"));
            if h.fts == 0 {
                for word in words(&fold(&format!("{} {people} {place}", strv(&a, "filename")))) {
                    let list = inverted.entry(word).or_default();
                    if list.last() != Some(&index) {
                        list.push(index)
                    }
                }
            }
            rows.push(Asset {
                uuid: Span::push(&mut strings, uuid)?,
                date: Span::push(&mut strings, strv(&a, "date"))?,
                place: Span::push(&mut strings, &place)?,
                people: Span::push(&mut strings, &people)?,
                data: Span::push(&mut strings, &public(&a).to_string())?,
                video: u32::from(a["media_type"] == "video"),
                text: has_text.into(),
            });
        }
    }
    if vectors && let Some(db) = &video {
        let mut stmt = db.prepare("SELECT id,uuid,t,embedding FROM frames ORDER BY id")?;
        let mut cursor = stmt.query([])?;
        while let Some(r) = cursor.next()? {
            store_row(
                &mut map,
                n,
                rows.len() + frames.len(),
                r.get_ref(3)?.as_blob()?,
            )?;
            frames.push(Frame {
                id: r.get(0)?,
                asset: lookup
                    .get(r.get_ref(1)?.as_str()?)
                    .copied()
                    .unwrap_or(u32::MAX),
                time: r.get(2)?,
                reserved: 0,
            });
        }
    }
    ensure!(rows.len() == h.assets as usize && frames.len() == h.frames as usize);
    let mut ids: Vec<_> = (0..h.assets).collect();
    ids.sort_unstable_by_key(|&i| &strings[rows[i as usize].uuid.range()]);
    let mut terms = Vec::new();
    let mut postings = vec![];
    for (word, indices) in inverted {
        let start = postings.len().try_into()?;
        postings.extend(indices);
        terms.push(Term {
            word: Span::push(&mut strings, &word)?,
            rows: Span {
                start,
                end: postings.len().try_into()?,
            },
        });
    }
    h.terms = terms.len().try_into()?;
    h.postings = postings.len().try_into()?;
    h.options = Span::push(&mut strings, &opts.json())?;
    file.seek(SeekFrom::End(0))?;
    for bytes in [
        bytemuck::cast_slice(&frames),
        bytemuck::cast_slice(&rows),
        bytemuck::cast_slice(&ids),
        bytemuck::cast_slice(&terms),
        bytemuck::cast_slice(&postings),
        &strings,
    ] {
        file.write_all(bytes)?;
    }
    h.len = file.stream_position()?;
    map[..HEADER].copy_from_slice(bytemuck::bytes_of(&h));
    Ok(())
}
pub fn refresh(home: &Path) -> Result<()> {
    Snapshot::load(home, true)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model, store, tokenizer};
    use std::{os::unix::fs::PermissionsExt, time::Instant};

    #[test]
    fn quantized_scoring_and_snapshot_invalidation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path();
        let db = crate::indexer::writer(home, false)?;
        let mut matrix = vec![];
        let mut seed = 1234567u32;
        for i in 0..600 {
            let v = model::normalize(
                (0..W)
                    .map(|_| {
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        (seed as i32) as f32
                    })
                    .collect(),
            );
            db.execute(
                "INSERT INTO assets VALUES(?,?,NULL,?,NULL,'test')",
                rusqlite::params![
                    i.to_string(),
                    json!({"uuid":i.to_string()}).to_string(),
                    bytemuck::cast_slice::<f32, u8>(&v)
                ],
            )?;
            matrix.extend(v);
        }
        let first = Snapshot::load(home, true)?;
        let view = first.view()?;
        let q: &[f32; W] = matrix[..W].try_into()?;
        let a = &view.quant[0].bytes;
        let b = &view.quant[1].bytes;
        assert_ne!(scalar(a, b), 0);
        #[cfg(target_arch = "aarch64")]
        if std::arch::is_aarch64_feature_detected!("dotprod") {
            assert_eq!(unsafe { sdot(a, b) }, scalar(a, b));
        }
        let scores = view.score(q, &[true; 600]);
        let exact = store::scores(&matrix, q);
        let top = |v: &[f32]| {
            let mut ids: Vec<_> = (0..v.len()).collect();
            ids.sort_by(|&i, &j| v[j].total_cmp(&v[i]));
            ids.truncate(60);
            ids
        };
        let expected = top(&exact);
        assert!(top(&scores).iter().filter(|i| expected.contains(i)).count() >= 59);
        assert!((scores[0] - 1.).abs() < 0.0001);
        let path = home.join(FILE);
        assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o600);
        let inode = path.metadata()?.ino();
        assert_eq!(Snapshot::load(home, true)?.view()?.assets.len(), 600);
        assert_eq!(path.metadata()?.ino(), inode);
        db.execute("DELETE FROM assets WHERE uuid='0'", [])?;
        let second = Snapshot::load(home, true)?;
        assert_eq!(second.view()?.assets.len(), 599);
        assert!(second.view()?.find("0").is_none());
        assert_eq!(first.view()?.find("0"), Some(0));
        assert_ne!(path.metadata()?.ino(), inode);
        crate::install::atomic(&path, b"broken")?;
        assert_eq!(Snapshot::load(home, true)?.view()?.assets.len(), 599);
        Ok(())
    }

    #[test]
    fn reference_retrieval() -> Result<()> {
        let Some(reference) = std::env::var_os("FINDSTILL_RETRIEVAL_REFERENCE") else {
            return Ok(());
        };
        let home =
            std::env::var_os("MEDIA_SEARCH_HOME").context("Use an isolated index directory")?;
        let home = Path::new(&home);
        let dir = model::cache(false)?;
        let rss = || -> Result<i64> {
            Ok(String::from_utf8(
                std::process::Command::new("ps")
                    .args(["-o", "rss=", "-p", &std::process::id().to_string()])
                    .output()?
                    .stdout,
            )?
            .trim()
            .parse()?)
        };
        let before = rss()?;
        let t = Instant::now();
        let tok = tokenizer::Tokenizer::load(&dir, home)?;
        eprintln!("tokenizer {:?}, {} KiB", t.elapsed(), rss()? - before);
        std::hint::black_box(tok.ids("a bicycle on a beach"));
        let before = rss()?;
        let t = Instant::now();
        let mut store = store::Store::new(home.into());
        store.refresh(true)?;
        eprintln!("index {:?}, {} KiB", t.elapsed(), rss()? - before);
        let snapshot = Snapshot::load(home, true)?;
        let view = snapshot.view()?;
        let mut matrix: Vec<f32> = vec![];
        for (db, sql) in [
            (
                "index.sqlite3",
                "SELECT embedding FROM assets WHERE embedding IS NOT NULL ORDER BY rowid",
            ),
            (
                "video-index.sqlite3",
                "SELECT embedding FROM frames ORDER BY id",
            ),
        ] {
            let db = reader(&home.join(db))?;
            let mut stmt = db.prepare(sql)?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                matrix.extend(
                    r.get_ref(0)?
                        .as_blob()?
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .copied()
                        .map(f32::from_le_bytes),
                );
            }
        }
        assert_eq!(matrix.len(), view.quant.len() * W);
        let top = |mut v: Vec<f32>| {
            for (j, f) in view.frames.iter().enumerate() {
                if (f.asset as usize) < view.assets.len() {
                    let i = f.asset as usize;
                    v[i] = v[i].max(v[view.assets.len() + j]);
                }
            }
            let mut ids: Vec<_> = (0..view.assets.len()).collect();
            ids.sort_by(|&i, &j| v[j].total_cmp(&v[i]));
            ids.truncate(60);
            ids
        };
        let data: Value = serde_json::from_reader(File::open(reference)?)?;
        let allowed = vec![true; view.assets.len()];
        let mut timings = vec![];
        let mut baseline = vec![];
        let mut text = model::QueryModel::default();
        for (query, reference) in data["text_vectors"]
            .as_object()
            .context("Missing reference")?
        {
            let q = model::normalize(serde_json::from_value(reference.clone())?);
            let q: &[f32; W] = q.as_slice().try_into()?;
            let exact = top(store::scores(&matrix, q));
            let actual = top(view.score(q, &allowed));
            let encoded = text.query(query)?;
            let full = top(view.score(encoded.as_slice().try_into()?, &allowed));
            let overlap = actual.iter().filter(|i| exact.contains(i)).count();
            eprintln!(
                "overlap {overlap}, including text tower {}",
                full.iter().filter(|i| exact.contains(i)).count()
            );
            assert!(overlap >= 59);
            assert!(full.iter().filter(|i| exact.contains(i)).count() >= 59);
            for _ in 0..20 {
                let t = Instant::now();
                std::hint::black_box(view.score(q, &allowed));
                timings.push(t.elapsed());
            }
            for _ in 0..5 {
                let t = Instant::now();
                std::hint::black_box(store::scores(&matrix, q));
                baseline.push(t.elapsed());
            }
        }
        timings.sort();
        baseline.sort();
        eprintln!(
            "score p50 {:?} p95 {:?}, exact p50 {:?}",
            timings[timings.len() / 2],
            timings[timings.len() * 95 / 100],
            baseline[baseline.len() / 2]
        );
        Ok(())
    }
}
