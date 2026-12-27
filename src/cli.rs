use crate::{fetch, indexer, install, mcp, model, photos, server, store::Store, video};
use anyhow::{Result, ensure};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::{path::PathBuf, process::Command};
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[arg(long, env = "FINDSTILL_URL", global = true)]
    url: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}
#[derive(Subcommand)]
enum Cmd {
    Serve {
        #[arg(long)]
        port: Option<u16>,
        #[arg(long, default_value_t = 300)]
        model_idle_seconds: u64,
        #[arg(long, default_value_t = 0)]
        idle_exit_seconds: u64,
        #[arg(long, hide = true)]
        inherited_listener: bool,
    },
    Mcp,
    Status,
    Options,
    PrepareModel,
    Similar {
        uuid: String,
        #[arg(long, default_value_t = 20)]
        limit: u32,
    },
    IndexOcr {
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long, default_value_t = 32)]
        batch: usize,
    },
    Search {
        #[arg(default_value = "")]
        query: String,
        #[arg(long, default_value_t = 20)]
        limit: u32,
        #[arg(long, default_value = "")]
        person: String,
        #[arg(long, default_value = "")]
        place: String,
        #[arg(long, default_value = "")]
        date_from: String,
        #[arg(long, default_value = "")]
        date_to: String,
        #[arg(long, default_value = "")]
        media_type: String,
    },
    Asset {
        uuid: String,
        #[arg(long)]
        preview_path: bool,
    },
    Transcript {
        uuid: String,
    },
    Open {
        uuid: String,
        #[arg(long, alias = "t")]
        time: Option<f64>,
    },
    Index {
        #[arg(long, default_value_t = 32)]
        batch_size: usize,
        #[arg(long)]
        limit: Option<usize>,
    },
    IndexVideos {
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        uuid: Vec<String>,
        #[arg(long)]
        retry_failed: bool,
        #[arg(long)]
        normal_priority: bool,
    },
    VideoSearch {
        #[arg(value_parser=["on","off"])]
        mode: Option<String>,
        #[arg(long)]
        locales: Option<String>,
        #[arg(long,value_parser=["helper","photokit"])]
        fetcher: Option<String>,
        #[arg(long,value_parser=["medium","original"])]
        quality: Option<String>,
        #[arg(long)]
        min_free_gb: Option<f64>,
    },
    ReadPage {
        image_path: PathBuf,
    },
    Export {
        uuid: String,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        download_missing: bool,
    },
    Install {
        #[arg(long)]
        photos_library: Option<PathBuf>,
        #[arg(long, hide = true)]
        photos_python: Option<PathBuf>,
        #[arg(long)]
        photos_helper_app: Option<PathBuf>,
        #[arg(long, default_value_t = 18473)]
        port: u16,
    },
    Doctor {
        #[arg(long)]
        compare_snapshot: bool,
        #[arg(long)]
        parity: Option<PathBuf>,
    },
}
pub fn run() -> Result<()> {
    let mut args: Vec<_> = std::env::args_os().collect();
    if args[0].to_string_lossy().ends_with("findstill-mcp") {
        args.insert(1, "mcp".into())
    }
    let cli = Cli::parse_from(args);
    let h = install::home();
    let default_port = install::settings(&h)
        .ok()
        .and_then(|c| c["port"].as_u64())
        .and_then(|p| u16::try_from(p).ok())
        .unwrap_or(18473);
    let resolved_url = cli
        .url
        .unwrap_or_else(|| format!("http://127.0.0.1:{default_port}"));
    let service = || mcp::Service::new(&resolved_url).map(mcp::Service::with_auto_start);
    let v = match cli.cmd {
        Cmd::Serve {
            port,
            model_idle_seconds,
            idle_exit_seconds,
            inherited_listener,
        } => {
            return tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()?
                .block_on(server::serve(
                    h,
                    port.unwrap_or(default_port),
                    model_idle_seconds,
                    idle_exit_seconds,
                    inherited_listener,
                ));
        }
        Cmd::Mcp => return mcp::run(&service()?),
        Cmd::Status => match mcp::Service::new(&resolved_url)?.request("status", &json!({})) {
            Ok(v) => v,
            Err(_) => {
                let mut v = Store::new(h).status()?;
                v["server_running"] = json!(false);
                v["index_loaded"] = json!(false);
                v["query_model_loaded"] = json!(false);
                v["device"] = json!(model::device_name());
                v
            }
        },
        Cmd::Options => service()?.request("options", &json!({}))?,
        Cmd::PrepareModel => {
            model::cache(true)?;
            model::Text::load()?;
            model::Vision::load(false)?;
            json!({"model":model::MODEL,"revision":model::REV,"cache_ready":true})
        }
        Cmd::Similar { uuid, limit } => service()?.request(
            "search",
            &json!({"similar":server::canonical(&uuid)?,"limit":limit}),
        )?,
        Cmd::IndexOcr { limit, batch } => crate::ocr::index(&h, batch, limit)?,
        Cmd::Search {
            query,
            limit,
            person,
            place,
            date_from,
            date_to,
            media_type,
        } => {
            let params = json!({
                "q":query, "limit":limit, "person":person, "place":place,
                "date_from":date_from, "date_to":date_to, "media_type":media_type
            });
            service()?.request("search", &params)?
        }
        Cmd::Asset { uuid, preview_path } => {
            let id = server::canonical(&uuid)?;
            let mut a = service()?.request(&format!("assets/{id}"), &json!({}))?;
            if preview_path {
                a["preview_path"] = Store::new(h).asset(&id)?["path"].clone();
            }
            a
        }
        Cmd::Transcript { uuid } => {
            let id = server::canonical(&uuid)?;
            service()?.request(&format!("assets/{id}/transcript"), &json!({}))?
        }
        Cmd::Open { uuid, time } => {
            let id = server::canonical(&uuid)?;
            let params = time.map_or(json!({}), |t| json!({"t":t}));
            service()?.request(&format!("assets/{id}/open"), &params)?
        }
        Cmd::Index { batch_size, limit } => indexer::index(&h, batch_size, limit)?,
        Cmd::IndexVideos {
            limit,
            uuid,
            retry_failed,
            normal_priority,
        } => {
            if !normal_priority {
                // Lower only this indexer's scheduling priority and that of its children.
                unsafe {
                    libc::nice(10);
                }
            }
            video::index(&h, limit, &uuid, retry_failed)?
        }
        Cmd::VideoSearch {
            mode,
            locales,
            fetcher,
            quality,
            min_free_gb,
        } => {
            ensure!(min_free_gb.is_none_or(|n| n.is_finite() && n >= 0.));
            let locales = locales.map(|s| {
                s.split(',')
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            });
            let changes = json!({
                "video_search":mode.map(|s|s=="on"), "video_locales":locales,
                "video_fetcher":fetcher, "video_quality":quality, "video_min_free_gb":min_free_gb
            });
            let c = if changes.as_object().unwrap().values().any(|v| !v.is_null()) {
                install::update(&h, changes)?
            } else {
                install::settings(&h)?
            };
            video::options(&c)
        }
        Cmd::ReadPage { image_path } => {
            let mut command = Command::new(install::helper(&h)?);
            let bytes = fetch::run(command.arg("read-page").arg(image_path), 180)?;
            serde_json::from_slice::<Value>(&bytes)?
        }
        Cmd::Export {
            uuid,
            out,
            download_missing,
        } => fetch::export(&install::settings(&h)?, &uuid, &out, download_missing)?,
        Cmd::Install {
            photos_library,
            photos_python: _,
            photos_helper_app,
            port,
        } => install::install(
            &h,
            json!({
                "photos_library":photos_library,
                "photos_helper_app":photos_helper_app,"port":port
            }),
        )?,
        Cmd::Doctor {
            compare_snapshot,
            parity,
        } => {
            let mut d = json!({
                "model_cached":model::cache(false).is_ok(),
                "index_present":h.join("index.sqlite3").is_file(),
                "swift_available":Command::new("swiftc").arg("--version").output().is_ok_and(|o|o.status.success())
            });
            if compare_snapshot {
                d["scan"] = photos::compare(&h)?;
            }
            if let Some(path) = parity {
                d["parity"] = model::parity(&path)?;
            }

            d
        }
    };
    println!("{}", serde_json::to_string_pretty(&v)?);
    Ok(())
}
