pub const SCHEMA: &str = r#"
                PRAGMA journal_mode=WAL;
                CREATE TABLE IF NOT EXISTS videos (
                    uuid TEXT PRIMARY KEY, fingerprint TEXT, status TEXT NOT NULL, error TEXT,
                    attempts INTEGER NOT NULL DEFAULT 0, duration REAL, sampled INTEGER, kept INTEGER,
                    language TEXT, said INTEGER, on_screen INTEGER, seconds REAL, bytes INTEGER, indexed_at TEXT
                );
                CREATE TABLE IF NOT EXISTS frames (
                    id INTEGER PRIMARY KEY AUTOINCREMENT, uuid TEXT NOT NULL, t REAL NOT NULL,
                    embedding BLOB NOT NULL, thumb TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS frames_uuid ON frames(uuid, t);
                CREATE TABLE IF NOT EXISTS texts (
                    id INTEGER PRIMARY KEY AUTOINCREMENT, uuid TEXT NOT NULL, kind TEXT NOT NULL,
                    start REAL NOT NULL, end REAL NOT NULL, frame_id INTEGER, text TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS texts_uuid ON texts(uuid);
                CREATE VIRTUAL TABLE IF NOT EXISTS texts_fts USING fts5(
                    text, content='texts', content_rowid='id', tokenize='unicode61 remove_diacritics 2'
                );
                CREATE TRIGGER IF NOT EXISTS texts_ai AFTER INSERT ON texts BEGIN
                    INSERT INTO texts_fts(rowid, text) VALUES (new.id, new.text);
                END;
                CREATE TRIGGER IF NOT EXISTS texts_ad AFTER DELETE ON texts BEGIN
                    INSERT INTO texts_fts(texts_fts, rowid, text) VALUES ('delete', old.id, old.text);
                END;
                CREATE TABLE IF NOT EXISTS state (key TEXT PRIMARY KEY, value TEXT);
            "#;
use crate::store::*;
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, Row};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
pub fn label(t: f64) -> String {
    let s = t.round_ties_even() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}
fn segment(r: &Row) -> rusqlite::Result<Value> {
    let u: String = r.get(0)?;
    let t: f64 = r.get(2)?;
    let id: Option<i64> = r.get(4)?;
    Ok(
        json!({"uuid":u,"kind":r.get::<_,String>(1)?,"start":t,"end":r.get::<_,f64>(3)?,"time_label":label(t),"frame_id":id,"frame_url":id.map(|i|format!("/api/assets/{u}/frames/{i}")),"text":r.get::<_,String>(5)?}),
    )
}
pub fn transcript(db: Option<&Connection>, a: &Value) -> Result<Value> {
    ensure!(a["media_type"] == "video");
    let u = strv(a, "uuid");
    let mut out = json!({"uuid":u,"filename":a["filename"],"duration":a["duration"],"status":"pending","language":null,"segments":[]});
    if let Some(db) = db {
        if let Some((status, lang, dur)) = db
            .query_row(
                "SELECT status,language,duration FROM videos WHERE uuid=?",
                [u],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<f64>>(2)?,
                    ))
                },
            )
            .optional()?
        {
            out["status"] = json!(status);
            out["language"] = json!(lang);
            if dur.is_some() {
                out["duration"] = json!(dur)
            }
        }
        let mut stmt = db.prepare(
            "SELECT uuid,kind,start,end,frame_id,text FROM texts WHERE uuid=? ORDER BY start,id",
        )?;
        for row in stmt.query_map([u], segment)? {
            let mut s = row?;
            s.as_object_mut().unwrap().remove("uuid");
            out["segments"].as_array_mut().unwrap().push(s)
        }
    }
    Ok(out)
}
pub fn hits(db: &Connection, q: &str) -> Result<Vec<Value>> {
    let tokens = words(q);
    let mut parts: Vec<_> = tokens.iter().take(16).map(|w| format!("\"{w}\"")).collect();
    if parts.is_empty() {
        return Ok(vec![]);
    }
    if tokens[parts.len() - 1].chars().count() >= 3 {
        parts.last_mut().unwrap().push('*')
    }
    let mut stmt=db.prepare_cached("SELECT uuid,kind,start,end,frame_id,texts.text FROM texts_fts JOIN texts ON texts.id=texts_fts.rowid WHERE texts_fts MATCH ? ORDER BY bm25(texts_fts) LIMIT 300")?;
    Ok(stmt
        .query_map([parts.join(" ")], segment)?
        .collect::<rusqlite::Result<_>>()?)
}
#[derive(Default)]
pub struct Frames {
    pub rows: Vec<Frame>,
    pub text_uuids: HashSet<String>,
    last_text: i64,
    text_count: usize,
    pub matrix: Vec<f32>,
    sig: Signature,
}
pub struct Frame {
    pub id: i64,
    pub uuid: String,
    pub time: f64,
    pub asset_idx: Option<usize>,
}
impl Frames {
    pub fn refresh(
        &mut self,
        sig: Signature,
        db: &Connection,
        ids: &HashMap<String, usize>,
        remap: bool,
        vectors: bool,
    ) -> Result<bool> {
        if remap {
            for f in &mut self.rows {
                f.asset_idx = ids.get(&f.uuid).copied();
            }
        }
        if self.sig == sig && (!vectors || !self.matrix.is_empty() || self.rows.is_empty()) {
            return Ok(false);
        }
        let last = self.rows.last().map_or(0, |x| x.id);
        let tx = db.unchecked_transaction()?;
        let retained: i64 =
            tx.query_row("SELECT count(*) FROM frames WHERE id<=?", [last], |r| {
                r.get(0)
            })?;
        if retained as usize != self.rows.len() || (vectors && self.matrix.is_empty()) {
            *self = Self::default()
        }
        if !vectors {
            self.matrix = Vec::new();
        }
        let mut stmt = tx.prepare(if vectors {
            "SELECT id,uuid,t,embedding FROM frames WHERE id>? ORDER BY id"
        } else {
            "SELECT id,uuid,t FROM frames WHERE id>? ORDER BY id"
        })?;
        let mut rows = stmt.query([self.rows.last().map_or(0, |x| x.id)])?;
        while let Some(r) = rows.next()? {
            if vectors {
                add_vector(&mut self.matrix, r.get_ref(3)?.as_blob()?)?;
            }
            let uuid: String = r.get(1)?;
            self.rows.push(Frame {
                id: r.get(0)?,
                asset_idx: ids.get(&uuid).copied(),
                uuid,
                time: r.get(2)?,
            })
        }
        let retained: usize = tx.query_row(
            "SELECT count(*) FROM texts WHERE id<=?",
            [self.last_text],
            |r| r.get(0),
        )?;
        if retained != self.text_count {
            self.last_text = 0;
            self.text_count = 0;
            self.text_uuids.clear();
        }
        let mut stmt = tx.prepare("SELECT id,uuid,kind FROM texts WHERE id>? ORDER BY id")?;
        let mut rows = stmt.query([self.last_text])?;
        while let Some(r) = rows.next()? {
            if matches!(r.get_ref(2)?.as_str()?, "said" | "on_screen") {
                self.text_uuids.insert(r.get(1)?);
            }
            self.last_text = r.get(0)?;
            self.text_count += 1;
        }
        self.sig = sig;
        Ok(true)
    }
}
