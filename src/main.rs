mod cli;
mod fetch;
mod indexer;
mod install;
mod mcp;
mod model;
mod ocr;
mod photos;
mod server;
mod store;
mod thumbnails;
mod tokenizer;
mod vectors;
mod video;
mod video_store;
fn main() {
    if let Err(e) = cli::run() {
        eprintln!(
            "Findstill: {}",
            e.to_string().lines().next().unwrap_or("Operation failed")
        );
        std::process::exit(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use rusqlite::{Connection, params};
    use serde_json::{Value, json};
    use std::{collections::HashSet, fs, path::Path};
    use tower::ServiceExt;
    const ID: &str = "00000000-0000-4000-8000-000000000001";
    const OTHER: &str = "00000000-0000-4000-8000-000000000002";
    fn vector(i: usize) -> Vec<f32> {
        let mut v = vec![0.; 768];
        v[i] = 1.;
        v
    }
    fn insert(d: &Connection, id: &str, kind: &str, i: usize) -> Result<()> {
        let a = json!({"uuid":id,"media_type":kind,"filename":"synthetic","date":"2026-01-01","persons":["Test"],"place":"Café","duration":8,"path":"private"});
        d.execute(
            "INSERT INTO assets VALUES(?,?,NULL,?,NULL,'test')",
            params![
                id,
                a.to_string(),
                bytemuck::cast_slice::<f32, u8>(&vector(i))
            ],
        )?;
        Ok(())
    }
    fn fixture(h: &Path) -> Result<()> {
        let d = indexer::writer(h, false)?;
        insert(&d, ID, "video", 1)?;
        insert(&d, OTHER, "image", 0)?;
        let v = indexer::writer(h, true)?;
        v.execute(
            "INSERT INTO videos(uuid,status,language,duration) VALUES(?,'done','en-US',8)",
            [ID],
        )?;
        v.execute(
            "INSERT INTO frames(uuid,t,embedding,thumb) VALUES(?,2,?,'one.jpg')",
            params![ID, bytemuck::cast_slice::<f32, u8>(&vector(1))],
        )?;
        for (t, kind, text) in [
            (4, "said", "At the café, beach day"),
            (2, "on_screen", "Welcome"),
        ] {
            v.execute(
                "INSERT INTO texts(uuid,kind,start,end,text,frame_id) VALUES(?,?,?,?,?,1)",
                params![ID, kind, t, t + 1, text],
            )?;
        }
        Ok(())
    }
    #[test]
    fn lazy_vectors_and_reload() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        fixture(tmp.path())?;
        let mut store = store::Store::new(tmp.path().into());
        store.options()?;
        assert!(!store.vectors_loaded());
        store.search(&json!({"q":""}), None)?;
        store.status()?;
        assert!(!store.vectors_loaded());
        let params = json!({"q":"beach"});
        let first = store.search(&params, Some(&vector(1)))?;
        assert!(store.vectors_loaded());
        assert!(!store.unload(300));
        assert!(store.unload(0));
        assert!(!store.vectors_loaded());
        assert_eq!(first, store.search(&params, Some(&vector(1)))?);
        assert!(store.vectors_loaded());
        Ok(())
    }
    #[test]
    fn vectors_reload_across_concurrent_writes() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        fixture(tmp.path())?;
        let mut store = store::Store::new(tmp.path().into());
        store.search(&json!({"q":""}), None)?;
        assert!(!store.vectors_loaded());
        let third = "00000000-0000-4000-8000-000000000003";
        let d = indexer::writer(tmp.path(), false)?;
        d.execute("DELETE FROM assets WHERE uuid=?", [OTHER])?;
        insert(&d, third, "image", 5)?;
        let res = store.search(&json!({"q":"third"}), Some(&vector(5)))?;
        assert!(store.vectors_loaded());
        assert_eq!(res["total"], 2);
        assert_eq!(res["results"][0]["uuid"], third);
        Ok(())
    }
    #[tokio::test]
    async fn idle_exit_after_requests_stop() -> Result<()> {
        use std::time::Duration;
        let tmp = tempfile::tempdir()?;
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))?
            .local_addr()?
            .port();
        let server = tokio::spawn(server::serve(tmp.path().into(), port, 300, 2, false));
        let client = reqwest::Client::builder().no_proxy().build()?;
        for _ in 0..4 {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let status: Value = client
                .get(format!("http://127.0.0.1:{port}/api/status"))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            assert_eq!(status["idle_exit_seconds"], 2);
            assert_eq!(status["index_loaded"], false);
        }
        tokio::time::timeout(Duration::from_secs(6), server).await???;
        Ok(())
    }
    #[test]
    fn normalize_dedupe_language() {
        assert_eq!(model::normalize(vec![3., 4.]), vec![0.6, 0.8]);
        assert_eq!(
            video::dedupe(&[vector(0), vector(0), vector(1), vector(0)], 0.95),
            vec![0, 2, 3]
        );
        let candidates = json!([{"locale":"it-IT","segments":[{}],"words":8,"mean_confidence":0.99,"language":{"dominant":"en"}},{"locale":"en-US","words":4,"segments":[{}],"language":{"dominant":"en","hypotheses":{"en":0.98}}}]);
        assert_eq!(
            video::choose(store::array(&candidates)).unwrap()["locale"],
            "en-US"
        );
        assert!(video::choose(&store::array(&candidates)[..1]).is_none());
    }
    #[test]
    fn fusion_fts_wal_and_transcript() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let h = tmp.path();
        fixture(h)?;
        let mut s = store::Store::new(h.to_owned());
        let res = s.search(&json!({"q":"cafe beach"}), Some(&vector(0)))?;
        let first = &res["results"][0];
        assert_eq!(first["uuid"], ID);
        assert_eq!(first["moment"]["kind"], "said");
        assert_eq!(first["moments"][1]["kind"], "seen");
        assert!(first.get("path").is_none());
        assert_eq!(first["thumbnail_url"], format!("/api/assets/{ID}/frames/1"));
        let a = s.asset(ID)?;
        let t = video_store::transcript(s.video()?, &a)?;
        assert_eq!(t["segments"][0]["time_label"], "0:02");
        assert_eq!(t["segments"][1]["text"], "At the café, beach day");
        let v = indexer::writer(h, true)?;
        v.execute(
            "INSERT INTO frames(uuid,t,embedding,thumb) VALUES(?,6,?,'two.jpg')",
            params![ID, bytemuck::cast_slice::<f32, u8>(&vector(2))],
        )?;
        assert_eq!(
            s.search(&json!({}), Some(&vector(2)))?["results"][0]["moment"]["time"],
            6.0
        );
        let d = indexer::writer(h, false)?;
        d.execute("DELETE FROM assets WHERE uuid=?", [OTHER])?;
        assert_eq!(s.search(&json!({}), None)?["total"], 1);
        Ok(())
    }
    #[test]
    fn resume_prune_and_pause() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let h = tmp.path();
        fixture(h)?;
        let mut d = indexer::writer(h, true)?;
        let a = store::Store::new(h.to_owned()).asset(ID)?;
        let fp = video::fingerprint(&a, &video::options(&json!({})));
        d.execute("UPDATE videos SET fingerprint=?", [&fp])?;
        assert!(!video::pending(&d, &a, &fp, false)?);
        d.execute("UPDATE videos SET status='failed',attempts=3", [])?;
        assert!(!video::pending(&d, &a, &fp, false)?);
        assert!(video::pending(&d, &a, &fp, true)?);
        install::update(h, json!({"video_min_free_gb":1e12}))?;
        assert_eq!(video::index(h, None, &[], true)?["paused"], "low disk");
        video::prune(&mut d, h, &HashSet::new())?;
        assert!(video_store::hits(&d, "welcome")?.is_empty());
        for table in ["frames", "texts", "videos"] {
            assert_eq!(
                d.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                    .get::<_, usize>(0))?,
                0
            )
        }
        Ok(())
    }
    #[test]
    fn synthetic_photos() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let h = tmp.path();
        fs::create_dir(h.join("database"))?;
        let d = Connection::open(h.join("database/Photos.sqlite"))?;
        d.execute_batch("CREATE TABLE ZASSET(Z_PK,ZUUID,ZFILENAME,ZDATECREATED,ZMODIFICATIONDATE,ZKIND,ZDURATION,ZHIDDEN,ZTRASHEDSTATE);
        CREATE TABLE ZADDITIONALASSETATTRIBUTES(ZASSET,ZORIGINALFILENAME,ZORIGINALFILESIZE,ZREVERSELOCATIONDATA);
        CREATE TABLE ZDETECTEDFACE(ZASSETFORFACE,ZPERSONFORFACE);CREATE TABLE ZPERSON(Z_PK,ZFULLNAME,ZDISPLAYNAME);
        INSERT INTO ZPERSON VALUES(1,'Test Name','Test');INSERT INTO ZDETECTEDFACE VALUES(1,1);
        INSERT INTO ZASSET VALUES(2,'hidden','test',0,0,0,0,1,0),(3,'trash','test',0,0,0,0,0,1);")?;
        d.execute(
            "INSERT INTO ZASSET VALUES(1,?,'test',0,NULL,1,12,0,0)",
            [ID],
        )?;
        let mut blob = vec![];
        plist::to_writer_binary(
            &mut blob,
            &json!({"$objects":[{"placeType":4,"name":"City"},{"placeType":1,"name":"Country"}]}),
        )?;
        d.execute(
            "INSERT INTO ZADDITIONALASSETATTRIBUTES VALUES(1,'synthetic',100,?)",
            [blob],
        )?;
        let dir = h.join("resources/derivatives/0");
        fs::create_dir_all(&dir)?;
        fs::write(dir.join(format!("{ID}_1.jpg")), [0])?;
        fs::write(dir.join(format!("{ID}_2.jpg")), [0, 1])?;
        let v = photos::scan(h)?;
        assert_eq!(v["excluded"], 2);
        let a = &v["assets"][0];
        assert_eq!(a["place"], "City, Country");
        assert_eq!(a["persons"][0], "Test Name");
        assert!(store::strv(a, "path").ends_with("_2.jpg"));
        assert_eq!(a["date"], "2001-01-01T00:00:00+00:00");
        let mut db = indexer::writer(h, false)?;
        assert_eq!(
            indexer::synchronize(&mut db, store::array(&v["assets"]))?.len(),
            1
        );
        db.execute(
            "UPDATE assets SET embedding=?",
            [bytemuck::cast_slice::<f32, u8>(&vector(0))],
        )?;
        assert!(indexer::synchronize(&mut db, store::array(&v["assets"]))?.is_empty());
        indexer::synchronize(&mut db, &[])?;
        assert_eq!(store::Store::new(h.to_owned()).status()?["indexed"], 0);
        Ok(())
    }
    #[tokio::test]
    async fn security_and_http_transcript() -> Result<()> {
        let t = tempfile::tempdir()?;
        fixture(t.path())?;
        let app = server::router(t.path().into(), 300);
        for (method, path, host, key, val, status) in [
            ("GET", "/api/status", "testserver", "accept", "*/*", 400),
            (
                "GET",
                "/api/status",
                "127.0.0.1",
                "origin",
                "http://other",
                403,
            ),
            (
                "GET",
                "/api/search",
                "127.0.0.1",
                "sec-fetch-site",
                "cross-site",
                403,
            ),
            (
                "POST",
                "/api/assets/invalid/open",
                "127.0.0.1",
                "accept",
                "*/*",
                403,
            ),
            (
                "GET",
                "/api/search?date_from=bad",
                "127.0.0.1",
                "accept",
                "*/*",
                422,
            ),
            (
                "GET",
                &format!("/api/assets/{ID}/frames/notanumber"),
                "127.0.0.1",
                "accept",
                "*/*",
                404,
            ),
            ("GET", "/", "127.0.0.1", "accept", "*/*", 200),
        ] {
            let r = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .header("host", host)
                        .header(key, val)
                        .body(Body::empty())?,
                )
                .await?;
            assert_eq!(r.status(), status);
            assert_eq!(r.headers()["cache-control"], "no-store");
            assert_eq!(r.headers()["x-content-type-options"], "nosniff");
            assert_eq!(r.headers()["referrer-policy"], "no-referrer");
            assert!(
                r.headers()["content-security-policy"]
                    .to_str()?
                    .contains("frame-ancestors 'none'")
            );
        }
        let r = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/assets/{ID}/transcript"))
                    .header("host", "127.0.0.1")
                    .body(Body::empty())?,
            )
            .await?;
        let v: Value = serde_json::from_slice(&to_bytes(r.into_body(), 65536).await?)?;
        assert_eq!(v["segments"][0]["kind"], "on_screen");
        Ok(())
    }
    #[test]
    fn gallery_and_rpc() -> Result<()> {
        let s = mcp::Service::new("http://127.0.0.1:18473")?;
        let call = |method: &str| {
            mcp::rpc(&s,&json!({"jsonrpc":"2.0","id":9,"method":method,"params":{"uri":"ui://findstill/gallery.html"}})).unwrap()
        };
        assert_eq!(
            call("initialize")["result"]["serverInfo"]["name"],
            "findstill"
        );
        assert!(
            mcp::rpc(
                &s,
                &json!({"jsonrpc":"2.0","method":"notifications/initialized"})
            )
            .is_none()
        );
        let tools = call("tools/list");
        let list = store::array(&tools["result"]["tools"]);
        assert_eq!(list.len(), 8);
        assert!(list.iter().any(
            |t| t["name"] == "find_similar_photos" && t["annotations"]["readOnlyHint"] == true
        ));
        for tool in list {
            assert_eq!(tool["annotations"].as_object().unwrap().len(), 4);
            let desc = store::strv(tool, "description").to_ascii_lowercase();
            for forbidden in [
                "you must",
                "always ",
                "never ",
                "use this tool",
                "call this",
                "do not ",
            ] {
                assert!(
                    !desc.contains(forbidden),
                    "Tool description must state behaviour without instructions: {desc}"
                );
            }
            if tool["name"] == "photo_thumbnails" {
                assert_eq!(tool["_meta"]["ui"]["visibility"], json!(["app"]))
            }
        }
        let r = call("resources/read");
        assert_eq!(
            r["result"]["contents"][0]["_meta"]["ui"]["csp"]["connectDomains"],
            json!([])
        );
        assert!(store::strv(&r["result"]["contents"][0], "text").contains("photo_thumbnails"));
        Ok(())
    }
    #[test]
    fn exact_phrase_beats_separated_words() -> Result<()> {
        let t = tempfile::tempdir()?;
        let h = t.path();
        fixture(h)?;
        let d = indexer::writer(h, false)?;
        d.execute(
            "UPDATE assets SET metadata=json_set(metadata,'$.media_type','video') WHERE uuid=?",
            [OTHER],
        )?;
        let v = indexer::writer(h, true)?;
        v.execute(
            "INSERT INTO texts(uuid,kind,start,end,text) VALUES(?,'said',0,1,'cafe and beach')",
            [OTHER],
        )?;
        let raw = video_store::hits(&v, "cafe beach")?;
        assert_eq!(raw[0]["uuid"], OTHER);
        let mut s = store::Store::new(h.to_owned());
        let res = s.search(&json!({"q":"cafe beach"}), None)?;
        assert_eq!(res["results"][0]["uuid"], ID);
        Ok(())
    }
    #[test]
    fn thumbnail_is_private_and_stripped() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir()?;
        let source = t.path().join("test.jpg");
        let mut jpg = thumbnails::jpeg(image::DynamicImage::new_rgb8(800, 600), 800)?;
        jpg.splice(2..2, [255, 254, 0, 9, 80, 82, 73, 86, 65, 84, 69]);
        fs::write(&source, jpg)?;
        let a = json!({"path":source});
        let data = thumbnails::get(t.path(), &a, 512)?;
        assert!(!data.windows(7).any(|s| s == b"PRIVATE"));
        assert_eq!(image::load_from_memory(&data)?.width(), 512);
        let dir = t.path().join("thumbnails");
        assert_eq!(dir.metadata()?.permissions().mode() & 0o777, 0o700);
        let cache = fs::read_dir(dir)?.next().unwrap()?;
        assert_eq!(cache.metadata()?.permissions().mode() & 0o777, 0o600);
        Ok(())
    }
    #[test]
    fn parity_and_idle() -> Result<()> {
        if let Some(path) = std::env::var_os("FINDSTILL_PARITY_REFERENCE") {
            model::parity(Path::new(&path))?;
        }
        if model::cache(false).is_ok() {
            let mut m = model::QueryModel::default();
            let v = m.query("a bicycle on a beach")?;
            assert!(m.loaded());
            m.unload(300);
            assert!(m.loaded());
            m.unload(0);
            assert!(!m.loaded());
            assert_eq!(v, m.query("a bicycle on a beach")?);
            assert!(!m.loaded());
            assert_eq!(m.query("another uncached bicycle")?.len(), 768);
            assert!(m.loaded())
        }
        Ok(())
    }

    #[tokio::test]
    async fn cached_options_and_video_text_filter() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let h = tmp.path();
        fixture(h)?;
        let mut store = store::Store::new(h.to_owned());
        let first = store.options()?;
        assert_eq!(first.as_ptr(), store.options()?.as_ptr());
        let app = server::router(h.to_owned(), 300);
        let get = |url: &str| {
            app.clone().oneshot(
                Request::builder()
                    .uri(url)
                    .header("host", "localhost")
                    .body(Body::empty())
                    .unwrap(),
            )
        };
        let options: Value = serde_json::from_slice(
            &to_bytes(get("/api/options").await?.into_body(), usize::MAX).await?,
        )?;
        assert_eq!(
            options,
            json!({"counts":{"total":2,"image":1,"video":1,"with_text":1},"persons":["Test"],"places":["Café"],"person_counts":[["Test",2]],"place_counts":[["Café",2]]})
        );
        for flag in ["1", "true"] {
            let response = get(&format!("/api/search?has_text={flag}")).await?;
            let body: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await?)?;
            assert_eq!(body["total"], 1);
            assert_eq!(body["results"][0]["uuid"], ID);
        }
        assert_eq!(get("/api/search?has_text=maybe").await?.status(), 422);
        let db = indexer::writer(h, true)?;
        db.execute("DELETE FROM texts", [])?;
        let p = json!({"has_text":"1"});
        assert_eq!(store.search(&p, None)?["total"], 0);
        assert_eq!(
            serde_json::from_slice::<Value>(&store.options()?)?["counts"]["with_text"],
            0
        );
        db.execute(
            "INSERT INTO texts(uuid,kind,start,end,text) VALUES(?,'on_screen',1,2,'gate')",
            [ID],
        )?;
        assert_eq!(
            store.search(&p, Some(&vector(0)))?["results"][0]["uuid"],
            ID
        );
        Ok(())
    }
    #[test]
    fn token_rows_match_float_table() -> Result<()> {
        use std::io::Write;
        let mut file = tempfile::tempfile()?;
        let data: Vec<f32> = (0..4 * 768).map(|i| i as f32 / 7.).collect();
        file.write_all(b"header")?;
        file.write_all(bytemuck::cast_slice(&data))?;
        let table = model::TokenRows::new(file, 6)?;
        let ids = [3, 0, 1, 2, 3, 1, 0];
        let rows = table.lookup(&ids)?;
        for (row, id) in rows.as_chunks::<768>().0.iter().zip(ids) {
            let offset = id as usize * 768;
            assert_eq!(row, &data[offset..offset + 768]);
        }
        assert!(table.lookup(&[4]).is_err());
        assert!(table.lookup(&[256000]).is_err());
        Ok(())
    }
    #[test]
    fn thumbnail_pruning_keeps_newest() -> Result<()> {
        use std::time::{Duration, SystemTime};
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("thumbnails");
        fs::create_dir(&dir)?;
        let path = |i: u64| dir.join(format!("{i:064x}.jpg"));
        for i in [3, 1, 2] {
            fs::File::create(path(i))?
                .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(i))?;
        }
        fs::write(dir.join("unrelated.jpg"), [])?;
        thumbnails::prune(tmp.path(), 2)?;
        assert!(
            !path(1).exists()
                && path(2).exists()
                && path(3).exists()
                && dir.join("unrelated.jpg").exists()
        );
        Ok(())
    }

    #[test]
    fn photo_text_search_and_metadata_upgrade() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let home = tmp.path();
        let db = Connection::open(home.join("index.sqlite3"))?;
        db.execute_batch(store::SCHEMA)?;
        insert(&db, OTHER, "image", 1)?;
        let mut store = store::Store::new(home.into());
        assert_eq!(store.status()?["ocr_indexed"], 0);
        for term in ["cafe", "Test", "synthetic"] {
            let result = store.search(&json!({"q":term}), None)?;
            assert_eq!(result["results"][0]["uuid"], OTHER);
        }
        assert!(!db.table_exists(None, "photo_fts")?);
        db.execute_batch(ocr::SCHEMA)?;
        insert(&db, ID, "image", 0)?;
        db.execute(
            "INSERT INTO photo_texts VALUES(?,NULL,'Concert ticket for Zürich',NULL)",
            [OTHER],
        )?;
        ocr::sync(&db)?;
        assert_eq!(store.status()?["ocr_indexed"], 1);
        assert_eq!(
            serde_json::from_slice::<Value>(&store.options()?)?["counts"]["with_text"],
            0
        );
        assert_eq!(store.search(&json!({"has_text":"1"}), None)?["total"], 1);
        let result = store.search(&json!({"q":"ticket for zurich"}), Some(&vector(0)))?;
        let first = &result["results"][0];
        assert_eq!(first["uuid"], OTHER);
        assert_eq!(
            first["moment"],
            json!({"kind":"on_screen","time":null,"time_label":null,"snippet":"Concert ticket for Zürich"})
        );
        assert_eq!(
            first["thumbnail_url"],
            format!("/api/assets/{OTHER}/thumbnail")
        );
        assert!(first["poster_url"].is_null());
        for term in ["cafe", "Test", "synthetic"] {
            let result = store.search(&json!({"q":term}), None)?;
            assert_eq!(result["results"].as_array().unwrap().len(), 2);
            assert!(result["results"][0].get("moment").is_none());
        }
        db.execute(
            "UPDATE assets SET fingerprint='changed' WHERE uuid=?",
            [OTHER],
        )?;
        ocr::sync(&db)?;
        assert_eq!(store.status()?["ocr_indexed"], 0);
        assert_eq!(
            store.search(&json!({"q":"ticket"}), None)?["results"],
            json!([])
        );
        Ok(())
    }

    #[tokio::test]
    async fn similar_filtered_video_frames() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        fixture(tmp.path())?;
        let v = indexer::writer(tmp.path(), true)?;
        v.execute(
            "UPDATE frames SET embedding=?",
            [bytemuck::cast_slice::<f32, u8>(&vector(0))],
        )?;
        let app = server::router(tmp.path().into(), 300);
        let get = |url: &str| {
            app.clone().oneshot(
                Request::builder()
                    .uri(url)
                    .header("host", "localhost")
                    .body(Body::empty())
                    .unwrap(),
            )
        };
        let res=get(&format!("/api/search?similar={OTHER}&media_type=video&person=Test&place=cafe&date_from=2025-01-01&date_to=2027-01-01&limit=1")).await?;
        assert_eq!(res.status(), 200);
        let result: Value = serde_json::from_slice(&to_bytes(res.into_body(), 65536).await?)?;
        assert_eq!(result["total"], 1);
        assert_eq!(result["results"][0]["uuid"], ID);
        assert_eq!(result["results"][0]["moment"]["kind"], "seen");
        assert_eq!(result["results"][0]["score"], 1.0);
        assert_eq!(get("/api/search?similar=invalid").await?.status(), 422);
        assert_eq!(
            get(&format!("/api/search?similar={ID}&q=dog"))
                .await?
                .status(),
            422
        );
        assert_eq!(
            get("/api/search?similar=00000000-0000-4000-8000-000000000009")
                .await?
                .status(),
            404
        );
        let result: Value = serde_json::from_slice(
            &to_bytes(
                get(&format!("/api/search?similar={OTHER}&person=missing"))
                    .await?
                    .into_body(),
                65536,
            )
            .await?,
        )?;
        assert_eq!(result["total"], 0);
        Ok(())
    }
}
