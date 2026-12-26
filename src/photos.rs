use crate::{
    install,
    store::{array, reader, strv},
};
use anyhow::{Context, Result, ensure};
use plist::Value as P;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    time::Instant,
};
use unicode_normalization::UnicodeNormalization;
fn resolve<'a>(p: &'a P, objects: &'a [P]) -> Option<&'a P> {
    match p {
        P::Uid(i) => objects.get(i.get() as usize),
        _ => Some(p),
    }
}
fn place(data: &[u8]) -> Option<String> {
    let root = P::from_reader(Cursor::new(data)).ok()?;
    let objects = root.as_dictionary()?.get("$objects")?.as_array()?;
    let field = |p: &P, k: &str| {
        p.as_dictionary()?
            .get(k)
            .and_then(|v| resolve(v, objects))
            .cloned()
    };
    let mut names: HashMap<u64, (f64, String)> = HashMap::new();
    let sorted = objects
        .iter()
        .find_map(|x| field(x, "sortedPlaceInfos"))
        .and_then(|x| field(&x, "NS.objects"));
    let source = sorted
        .as_ref()
        .and_then(P::as_array)
        .map_or(objects.as_slice(), Vec::as_slice);
    for x in source {
        let Some(x) = resolve(x, objects) else {
            continue;
        };
        if let (Some(kind), Some(P::String(name))) = (
            field(x, "placeType").and_then(|v| v.as_unsigned_integer()),
            field(x, "name"),
        ) {
            let area = field(x, "area")
                .and_then(|v| {
                    v.as_real()
                        .or_else(|| v.as_unsigned_integer().map(|n| n as f64))
                })
                .unwrap_or(0.);
            if names.get(&kind).is_none_or(|(a, _)| *a > area) {
                names.insert(kind, (area, name.nfc().collect()));
            }
        }
    }
    let mut parts: Vec<_> = [8, 11, 4, 2, 1, 9, 7]
        .iter()
        .filter_map(|k| names.get(k).map(|p| p.1.clone()))
        .collect();
    if parts.is_empty() {
        for x in objects {
            if let Some(P::String(name)) = field(x, "compoundName") {
                parts.push(name);
                break;
            }
        }
    }
    Some(parts.join(", "))
}
fn iso(t: Option<f64>) -> Option<String> {
    let secs = t?;
    if !secs.is_finite() || secs.abs() > 1e11 {
        return None;
    }
    let micros = ((secs * 1e6).round() as i64).checked_add(978_307_200_000_000)?;
    chrono::DateTime::from_timestamp_micros(micros).map(|d| {
        d.to_rfc3339_opts(
            if micros % 1_000_000 == 0 {
                chrono::SecondsFormat::Secs
            } else {
                chrono::SecondsFormat::Micros
            },
            false,
        )
    })
}
fn derivatives(lib: &Path) -> Result<HashMap<String, Vec<PathBuf>>> {
    let mut files: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let root = lib.join("resources/derivatives");
    if !root.is_dir() {
        return Ok(files);
    }
    for base in [root.clone(), root.join("masters")] {
        if !base.is_dir() {
            continue;
        }
        for dir in fs::read_dir(base)? {
            let dir = dir?;
            if !dir.file_type()?.is_dir() {
                continue;
            }
            for entry in fs::read_dir(dir.path())? {
                let entry = entry?;
                let p = entry.path();
                if !matches!(
                    p.extension()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .as_str(),
                    "jpg" | "jpeg" | "png" | "webp" | "tif" | "tiff" | "avif" | "bmp"
                ) {
                    continue;
                }
                if let Some(id) = p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .and_then(|s| s.get(..36))
                    && entry.file_type()?.is_file()
                {
                    files.entry(id.to_ascii_uppercase()).or_default().push(p)
                }
            }
        }
    }
    for paths in files.values_mut() {
        paths.sort_by_cached_key(|p| std::cmp::Reverse(p.metadata().map_or(0, |m| m.len())))
    }
    Ok(files)
}
pub fn scan(lib: &Path) -> Result<Value> {
    let db = reader(&lib.join("database/Photos.sqlite"))?;
    let tx = db.unchecked_transaction()?;
    let mut files = derivatives(lib)?;
    let mut people: HashMap<i64, BTreeSet<String>> = HashMap::new();
    let mut stmt=tx.prepare("SELECT f.ZASSETFORFACE,coalesce(nullif(p.ZFULLNAME,''),nullif(p.ZDISPLAYNAME,''),'_UNKNOWN_') FROM ZDETECTEDFACE f JOIN ZPERSON p ON p.Z_PK=f.ZPERSONFORFACE WHERE f.ZASSETFORFACE IS NOT NULL")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        if let Some(s) = r.get::<_, Option<String>>(1)?
            && !s.trim().is_empty()
        {
            people
                .entry(r.get(0)?)
                .or_default()
                .insert(s.nfc().collect());
        }
    }
    let excluded: i64 = tx.query_row(
        "SELECT count(*) FROM ZASSET WHERE ZHIDDEN<>0 OR ZTRASHEDSTATE<>0",
        [],
        |r| r.get(0),
    )?;
    let modified = if tx
        .prepare("SELECT ZADJUSTMENTTIMESTAMP FROM ZASSET")
        .is_ok()
    {
        "ZADJUSTMENTTIMESTAMP"
    } else {
        "ZMODIFICATIONDATE"
    };
    // Use the original EXIF duration from ZEXTENDEDATTRIBUTES rather than ZASSET's
    // rounded display duration so video fingerprints stay stable across syncs.
    let (duration,join) = if tx.prepare("SELECT e.ZDURATION FROM ZASSET a LEFT JOIN ZEXTENDEDATTRIBUTES e ON e.Z_PK=a.ZEXTENDEDATTRIBUTES").is_ok() {
        ("e.ZDURATION","LEFT JOIN ZEXTENDEDATTRIBUTES e ON e.Z_PK=a.ZEXTENDEDATTRIBUTES")
    } else { ("a.ZDURATION","") };
    let mut stmt = tx.prepare(&format!(
        "SELECT a.Z_PK,a.ZUUID,coalesce(b.ZORIGINALFILENAME,a.ZFILENAME),
         a.ZDATECREATED,a.{modified},a.ZKIND,{duration},b.ZORIGINALFILESIZE,b.ZREVERSELOCATIONDATA
         FROM ZASSET a LEFT JOIN ZADDITIONALASSETATTRIBUTES b ON b.ZASSET=a.Z_PK
         {join} WHERE a.ZHIDDEN=0 AND a.ZTRASHEDSTATE=0"
    ))?;
    let mut rows = stmt.query([])?;
    let mut assets = vec![];
    while let Some(r) = rows.next()? {
        let id: String = r.get(1)?;
        let paths = files.remove(&id).unwrap_or_default();
        let video = r.get::<_, i64>(5)? == 1;
        let name = r
            .get_ref(8)?
            .as_blob()
            .ok()
            .and_then(place)
            .unwrap_or_default();
        assets.push(json!({"uuid":id,"filename":r.get::<_,Option<String>>(2)?,"persons":people.remove(&r.get(0)?).unwrap_or_default(),"date":iso(r.get(3)?),"modified":iso(r.get(4)?),"media_type":if video{"video"}else{"image"},"duration":if video{r.get::<_,Option<f64>>(6)?}else{None},"original_bytes":if video{r.get::<_,Option<i64>>(7)?}else{None},"place":name,"paths":paths,"path":paths.first()}));
    }
    Ok(json!({"assets":assets,"excluded":excluded,"provider":"Photos.sqlite","version":"1"}))
}
pub fn snapshot(h: &Path, c: &Value) -> Result<Value> {
    let lib = c["photos_library"]
        .as_str()
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::home_dir()
                .unwrap()
                .join("Pictures/Photos Library.photoslibrary")
        });
    if c["photos_provider"] != "osxphotos" {
        match scan(&lib) {
            Ok(v) => return Ok(v),
            Err(e) if !c["photos_python"].is_string() => return Err(e),
            _ => {}
        }
    }
    let tmp = tempfile::tempdir_in(h)?;
    let dest = tmp.path().join("snapshot.json");
    let mut cmd = std::process::Command::new(
        c["photos_python"]
            .as_str()
            .context("Configure photos_python")?,
    );
    cmd.args(["-c", include_str!("../native/photos_bridge.py")])
        .arg(&dest);
    if lib.exists() {
        cmd.arg(lib);
    }
    ensure!(cmd.output()?.status.success(), "Photos fallback failed");
    Ok(serde_json::from_slice(&fs::read(dest)?)?)
}
pub fn compare(h: &Path) -> Result<Value> {
    let c = install::settings(h)?;
    let lib = Path::new(strv(&c, "photos_library"));
    let start = Instant::now();
    let scan = scan(lib)?;
    let ms = start.elapsed().as_millis();
    let old: Value = serde_json::from_slice(&fs::read(h.join("snapshot.json"))?)?;
    let orig: HashMap<_, _> = array(&old["assets"])
        .iter()
        .map(|a| (strv(a, "uuid"), a))
        .collect();
    let mut counts = [0usize; 9];
    let opts = crate::video::options(&c);
    let mut known = HashMap::new();
    if h.join("video-index.sqlite3").is_file() {
        let db = reader(&h.join("video-index.sqlite3"))?;
        let mut stmt = db.prepare("SELECT uuid,fingerprint FROM videos WHERE status='done'")?;
        for pair in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (id, fp) = pair?;
            known.insert(id, fp);
        }
    }
    let persons = |a: &Value| {
        array(&a["persons"])
            .iter()
            .map(|v| v.to_string())
            .collect::<BTreeSet<_>>()
    };
    for a in array(&scan["assets"]) {
        if let Some(b) = orig.get(strv(a, "uuid")) {
            for (i, test) in [
                true,
                persons(a) == persons(b),
                a["place"] == b["place"],
                a["path"] == b["path"],
                a["modified"] == b["modified"] || matches!(
                    (chrono::DateTime::parse_from_rfc3339(strv(a,"modified")), chrono::DateTime::parse_from_rfc3339(strv(b,"modified"))),
                    (Ok(x),Ok(y)) if x == y
                ),
                !strv(b, "place").is_empty(),
                !array(&b["persons"]).is_empty(),
                a["media_type"]=="video" && a["duration"]==b["duration"],
                a["media_type"]=="video" && known.get(strv(a,"uuid")).is_some_and(|fp|*fp==crate::video::fingerprint(a,&opts)),
            ]
            .iter()
            .enumerate()
            {
                counts[i] += *test as usize
            }
        }
    }
    Ok(
        json!({"scan_ms":ms,"assets":array(&scan["assets"]).len(),"snapshot":orig.len(),"common":counts[0],"persons_equal":counts[1],"places_equal":counts[2],"primary_paths_equal":counts[3],"modified_instant_equal":counts[4],"snapshot_with_place":counts[5],"snapshot_with_people":counts[6],"video_durations_equal":counts[7],"done_videos":known.len(),"video_fingerprints_equal":counts[8]}),
    )
}
