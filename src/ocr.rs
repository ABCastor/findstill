use crate::{
    fetch, indexer, install,
    store::{array, strv},
    video_store,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{path::Path, process::Command};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS photo_texts(
    uuid TEXT PRIMARY KEY, fingerprint TEXT, ocr_text TEXT NOT NULL DEFAULT '', updated_at TEXT
);
CREATE VIRTUAL TABLE IF NOT EXISTS photo_fts USING fts5(
    uuid UNINDEXED, ocr_text, place, persons, filename, tokenize='unicode61 remove_diacritics 2'
);
"#;

pub fn ready(db: &Connection) -> Result<bool> {
    Ok(db.table_exists(None, "photo_fts")?
        && db.table_exists(None, "photo_texts")?
        && db.query_row(
            "SELECT (SELECT count(*) FROM photo_fts)=(SELECT count(*) FROM assets)",
            [],
            |r| r.get(0),
        )?)
}

// The caller owns a transaction so readers never see a partially rebuilt index.
pub fn sync(db: &Connection) -> Result<()> {
    db.execute_batch("DELETE FROM photo_texts WHERE NOT EXISTS(
        SELECT 1 FROM assets a WHERE a.uuid=photo_texts.uuid AND a.fingerprint IS photo_texts.fingerprint);
        DELETE FROM photo_fts;
        INSERT INTO photo_fts(rowid,uuid,ocr_text,place,persons,filename)
        SELECT a.rowid,a.uuid,coalesce(t.ocr_text,''),json_extract(a.metadata,'$.place'),
            (SELECT group_concat(value,' ') FROM json_each(a.metadata,'$.persons')),
            json_extract(a.metadata,'$.filename')
        FROM assets a LEFT JOIN photo_texts t ON a.uuid=t.uuid;")?;
    Ok(())
}
pub fn hits(db: &Connection, q: &str) -> Result<Vec<Value>> {
    let Some(expression) = video_store::expression(q) else {
        return Ok(vec![]);
    };
    let mut stmt = db.prepare_cached(
        "SELECT uuid,ocr_text,highlight(photo_fts,1,char(1),char(2)) FROM photo_fts
        WHERE photo_fts MATCH ? ORDER BY bm25(photo_fts,0,2,1,1,1) LIMIT 300",
    )?;
    Ok(stmt
        .query_map([expression], |r| {
            let uuid: String = r.get(0)?;
            let marked: Option<String> = r.get(2)?;
            Ok(if marked.is_some_and(|s| s.contains('\u{1}')) {
                json!({"uuid":uuid,"kind":"on_screen","text":r.get::<_,String>(1)?})
            } else {
                json!({"uuid":uuid})
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}
pub fn index(home: &Path, batch: usize, limit: Option<usize>) -> Result<Value> {
    ensure!(
        (1..=128).contains(&batch),
        "Batch must be between 1 and 128"
    );
    let _guard = indexer::lock(home, "index.lock")?;
    let mut db = indexer::writer(home, false)?;
    let tx = db.transaction()?;
    sync(&tx)?;
    tx.commit()?;
    let settings = install::settings(home)?;
    let languages = array(&settings["photo_ocr_locales"])
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(",");
    let languages = if languages.is_empty() {
        "en-US,it-IT"
    } else {
        &languages
    };
    let mut todo = vec![];
    {
        let mut stmt=db.prepare("SELECT a.rowid,a.uuid,a.fingerprint,a.metadata FROM assets a
            LEFT JOIN photo_texts t ON t.uuid=a.uuid AND t.fingerprint IS a.fingerprint
            WHERE t.uuid IS NULL AND json_extract(a.metadata,'$.media_type')='image' ORDER BY a.rowid")?;
        let mut rows = stmt.query([])?;
        while todo.len() < limit.unwrap_or(usize::MAX)
            && let Some(r) = rows.next()?
        {
            let a: Value = serde_json::from_str(r.get_ref(3)?.as_str()?)?;
            let path = std::iter::once(strv(&a, "path"))
                .chain(array(&a["paths"]).iter().filter_map(Value::as_str))
                .find(|p| Path::new(p).is_file());
            if let Some(path) = path {
                todo.push((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    path.to_owned(),
                ))
            }
        }
    }
    let mut processed = 0;
    for chunk in todo.chunks(batch) {
        let data = fetch::run(
            Command::new(install::helper(home)?)
                .args(["ocr", languages])
                .args(chunk.iter().map(|x| &x.3)),
            180,
        )?;
        let result: Value = serde_json::from_slice(&data)?;
        let pages = array(&result["pages"]);
        ensure!(
            result["schema_version"] == 1 && pages.len() == chunk.len(),
            "Invalid recognition response"
        );
        let tx = db.transaction()?;
        for ((rowid, id, fp, path), page) in chunk.iter().zip(pages) {
            ensure!(page["path"] == *path, "Unexpected recognition path");
            if !page["error"].is_null() {
                continue;
            }
            let lines = page["lines"]
                .as_array()
                .context("Missing recognition lines")?;
            let text = lines
                .iter()
                .map(|l| strv(l, "text").trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            tx.execute(
                "INSERT OR REPLACE INTO photo_texts VALUES(?,?,?,?)",
                params![id, fp, text, indexer::now()],
            )?;
            tx.execute(
                "UPDATE photo_fts SET ocr_text=? WHERE rowid=?",
                params![text, rowid],
            )?;
            processed += 1;
        }
        tx.commit()?;
    }
    drop(db);
    crate::vectors::refresh(home)?;
    Ok(json!({"processed":processed,"failed":todo.len()-processed}))
}
