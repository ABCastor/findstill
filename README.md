<p><img src="docs/findstill-mark.svg" width="40" alt=""><img src="docs/findstill-title.svg" width="172" alt="Findstill"></p>

Findstill is a local search engine for Apple Photos on Apple Silicon Macs, written in [Rust](https://www.rust-lang.org) and Swift. Describe a picture, or a phrase someone said or showed inside a video, then narrow by people, places, dates, media type, or indexed transcripts from a three-plane browser workspace, a JSON CLI, an AI chat over [MCP](https://modelcontextprotocol.io), or [Raycast](https://www.raycast.com).

It embeds your local photo previews and sampled video frames on your Mac with Google's [SigLIP2](https://huggingface.co/google/siglip2-base-patch16-224) model running on Metal through [Candle](https://github.com/huggingface/candle). Apple Photos search matches Apple's own tags and exposes no API for other apps or agents to query.

[![Checks](https://github.com/Anneo22/findstill/actions/workflows/checks.yml/badge.svg)](https://github.com/Anneo22/findstill/actions/workflows/checks.yml)

<p><a href="https://github.com/Anneo22/findstill/releases/latest"><img src="docs/findstill-preview.webp" width="760" alt="Findstill demo: typing a scene description ranks a coastal bicycle first in under 2 ms, searching spoken and on-screen video text jumps to exact timestamps, and idle memory drops to 0 MB"></a><br><sub>30-second demo recorded live against a synthetic library. <a href="https://github.com/Anneo22/findstill/releases/latest">Watch or download the full 1080p60 MP4 with sound on GitHub Releases</a>.</sub></p>

**Experimental, Apple Silicon macOS only.** Photo indexing reads locally available previews and video posters directly from `Photos.sqlite` without touching iCloud. Searching inside videos is opt-in because each unindexed video has to be fetched from iCloud once (see [Search inside videos](#search-inside-videos)). Findstill indexes one selected Apple Photos library; it does not crawl arbitrary folders on disk.

## Install

Requires macOS 14 or newer on Apple Silicon. Allow your terminal to read your Photos library in macOS Privacy & Security if access is denied.

Install the prebuilt binary from [npm](https://www.npmjs.com/package/findstill):

```sh
npm install -g findstill
findstill install --photos-library "$HOME/Pictures/Photos Library.photoslibrary"
findstill index
findstill serve
```

Or build from source with a Rust toolchain and Xcode Command Line Tools:

```sh
git clone https://github.com/Anneo22/findstill.git
cd findstill
cargo build --release
swiftc -O -target arm64-apple-macosx14.0 native/findstill-apple.swift -o native-bin/findstill-apple \
  -framework AVFoundation -framework CoreGraphics -framework Foundation \
  -framework ImageIO -framework NaturalLanguage -framework Photos \
  -framework Speech -framework UniformTypeIdentifiers -framework Vision
./target/release/findstill install --photos-library "$HOME/Pictures/Photos Library.photoslibrary"
./target/release/findstill index
./target/release/findstill serve
```

Substitute your actual library path if it differs. `findstill install` writes your library path and port into `~/Library/Application Support/MediaSearch/settings.json` and verifies the native Apple helper. `findstill serve` runs the local HTTP server and opens the gallery at [http://127.0.0.1:18473](http://127.0.0.1:18473). When you run a CLI search or connect an AI chat through `findstill mcp`, Findstill starts `findstill serve --idle-exit-seconds 300` automatically if nothing is listening yet, then exits back to 0 MB of RAM after five minutes idle. `findstill status` reads the SQLite index directly when the server is stopped, so checking status never wakes the server.

The first `findstill index` run downloads the pinned [SigLIP2 Base](https://huggingface.co/google/siglip2-base-patch16-224) weights into the local Hugging Face cache; search and later refreshes work offline. Run `findstill prepare-model` to fetch the weights without scanning Photos. Photo indexing never requests missing originals from iCloud, and display previews strip EXIF and location metadata.

## Performance and memory

Measured on an Apple Silicon Mac against a live library of 29,214 photos and 1,545 indexed videos (14,215 video frames, 4,938 speech and OCR segments, 140 warm mixed queries at `limit=60` via `python3 scripts/bench_search.py --rounds 5`):

| Metric | Measured |
|---|---|
| Warm search latency (median / p95 / max) | 1.4 ms / 8.9 ms / 10.5 ms (server 1.1 ms / 8.5 ms) |
| Brand-new uncached semantic query (median) | 9.8 ms |
| Cached filter options (`/api/options`, median) | 0.65 ms |
| Metadata-filtered browse (median) | 0.63 ms |
| Cold wake to listening | ~10 ms |
| Cold semantic search after idle (parallel model + matrix load) | ~500 ms |
| Idle memory with CLI/MCP auto-exit (`--idle-exit-seconds 300`) | **0 MiB** (exits cleanly, wakes transparently) |
| Idle memory while running persistently (`findstill serve`) | **6.9 MiB** (same PID, socket preserved) |
| Browse-only memory (no vectors loaded) | 64 MiB |
| Active search memory while query model and vectors are hot | ~911 MiB |
| Direct `Photos.sqlite` metadata scan | 0.70 s |

Findstill stays out of memory until you actually search. Starting `findstill serve` loads nothing up front (~7 to 12 MiB RSS), and browsing metadata or checking `findstill status` never loads the photo or video embedding matrices. On a semantic search, the text encoder reads only the active query rows from the SigLIP2 token table via `pread`, runs the transformer in F16 on Metal, and loads the embedding matrices in parallel with the weights. Once idle for five minutes, a persistent server drops the weights, tokenizer, and embedding matrices and preserves its listening socket across a clean process recycle so macOS reclaims physical pages down to 6.9 MiB with zero dropped connections. Servers auto-started by the CLI or MCP pass `--idle-exit-seconds 300` and exit completely to 0 MiB at rest. Run `python3 scripts/bench_search.py` against your own running service to measure your library.

## Search from the CLI or an agent

```sh
findstill search 'a bicycle on a beach' --limit 10
findstill search 'a church' --place London --date-from 2020-01-01 --date-to 2025-12-31
findstill search --person 'Ada Example' --media-type image
findstill status
findstill options
findstill asset 12345678-1234-1234-1234-123456789012 --preview-path
findstill transcript 12345678-1234-1234-1234-123456789012
findstill open 12345678-1234-1234-1234-123456789012
```

Every command returns JSON. `asset --preview-path` prints a local preview path an agent can open directly. `transcript` returns the complete timestamped speech transcript and on-screen OCR text for a video. `options` lists exact person and place strings present in the library. Similarity scores rank matches relative to each other and are not probabilities; inspect the returned image before acting on a match. Named people come from Photos face metadata.

The local browser workspace (`http://127.0.0.1:18473`) gives you a collapsible left rail with live library, photo, video, and speech-or-text counts plus people, places, and date filters, a live search bar (`/` or `Cmd+K`), a Comfortable/Compact grid switch, a slide-in inspector pane (`←`/`→` or `j`/`k`) with clickable timestamped video transcripts, and a fullscreen preview (`F`). It shares the same loopback HTTP server and index as the CLI, with no remote auth or cloud endpoint. Agents with shell access can use the CLI directly using the bundled [agent skill](agent-skill/SKILL.md).

`open` selects the exact item in Apple Photos and may prompt for Photos automation permission. The optional `export` command writes a selected asset into a new private folder with a SHA-256 hash using a separately configured signed Photos helper (`install --photos-helper-app /path/to/Helper.app`, not distributed here). `export --download-missing` fetches only the requested item from iCloud.

## Search inside videos

When video search is enabled, a result can point to a moment inside a video: the timestamp, the matching frame, and how it matched. A moment is **seen** (a frame matches your description visually), **said** (the words were spoken) or **on screen** (the words appeared in the frame, such as a sign or instrument panel), with the matching snippet for text matches.

```sh
findstill video-search on --locales en-US,it-IT --quality medium
findstill index-videos --limit 20
findstill status
findstill search 'cleared to land'
findstill transcript 12345678-1234-1234-1234-123456789012
```

For each video, Findstill exports one copy into a private temporary directory, samples a frame every 2 seconds, drops near-duplicate consecutive frames, embeds the kept frames with SigLIP2, runs [Apple Vision](https://developer.apple.com/documentation/vision/recognizing-text-in-images) OCR on them, transcribes the audio on device with Apple's [SpeechAnalyzer](https://developer.apple.com/documentation/speech/speechanalyzer), and deletes the temporary copy. One video sits in temporary storage at a time. Audio is transcribed once per configured locale and Findstill keeps the pass whose text Apple's `NLLanguageRecognizer` agrees matches that locale, dropping wrong-language hallucinations.

Tradeoffs to know before enabling video search:

- **iCloud downloads and Photos cache growth.** If your library uses Optimize Mac Storage, each video is downloaded once through Photos. Even though Findstill deletes its own temporary copy immediately, Apple Photos may retain the downloaded copy inside the library until macOS storage optimization purges it. Findstill pauses when free space drops below your configured floor (default 10 GB; raise it with `findstill video-search on --min-free-gb 30`) and resumes automatically on later runs.
- **Medium-quality fetches.** Passing `--quality medium` requests a medium-quality video copy from PhotoKit (or a compatible Photos helper), reducing iCloud transfer size while preserving clear speech and legible frames.
- **macOS 26 or newer for speech transcription.** Frame embeddings and Vision OCR work on macOS 14+; on-device `SpeechAnalyzer` transcription requires macOS 26 or newer.

Apple Photos opens a video at `0:00` and provides no API to seek, so `open` reports the timestamp to scrub to. Transcripts, OCR segments and frame thumbnails live in `video-index.sqlite3` inside your private application support directory (`0600` permissions) and are never written to Photos, logs or the repository.

## Search from Claude, Codex and other MCP clients

Findstill ships a stdio MCP server (`findstill mcp` or `findstill-mcp`) with [MCP Apps](https://github.com/modelcontextprotocol/ext-apps) inline gallery support.

Install as a Claude Code plugin directly from GitHub:

```sh
/plugin marketplace add Anneo22/findstill
/plugin install findstill@findstill
```

Or add the stdio server directly to Claude Code:

```sh
claude mcp add findstill -- npx -y findstill mcp
```

For Claude Desktop, Cursor, or another MCP host, add the server entry to its JSON config:

```json
{
  "mcpServers": {
    "findstill": {
      "command": "npx",
      "args": ["-y", "findstill", "mcp"]
    }
  }
}
```

A [Codex / OpenAI plugin manifest](plugin/plugin.json), [Claude plugin](claude-plugin/), [official MCP Registry manifest](server.json) and [Glama listing](glama.json) are included in the repository.

| Tool | What it does |
|---|---|
| `search_photos` | Search photos and video moments by description, person, place, date range and media type |
| `get_photo` | Metadata and a larger preview of one item |
| `get_transcript` | Complete timestamped speech transcript and on-screen OCR text for a video |
| `open_in_photos` | Reveal an item in Apple Photos (includes the timestamp to scrub to for videos) |
| `photo_filters` | Exact person and place names available as filters |
| `photo_status` | Library coverage, video progress and index freshness |

The MCP server talks only to the local service (`--url` or `FINDSTILL_URL` to override `http://127.0.0.1:18473`), starts it automatically with `--idle-exit-seconds 300` if it is not listening yet, and never opens `Photos.sqlite` directly. Because Findstill has no cloud endpoint by design, it works with local stdio MCP clients (Claude Code, Claude Desktop, Codex, Cursor) and does not connect to cloud-only ChatGPT web plugins that require a public HTTPS server. Previews sent to a chat are small JPEGs with EXIF and GPS metadata stripped, though any image attached to a cloud chat leaves your Mac for that chat provider.

## Search from Raycast

The [`raycast/`](raycast) folder contains a Raycast extension that searches the same local service. Enter opens the selected photo or video in Apple Photos; the detail view shows a larger preview and, for indexed videos, the full timestamped transcript.

```sh
cd raycast
npm ci
npm run dev
```

Previews are cached privately inside Raycast's extension support folder (capped at 600 files).

## Read a paper page

```sh
findstill read-page /absolute/path/to/page.jpg
```

Runs Apple Vision OCR on a local image and prints raw text lines, bounding boxes and native recognition scores as JSON. It does not parse structured forms or validate handwriting, which can be wrong even at high confidence scores.

## Limits and local data

Small objects and tiny handwriting can disappear in low-resolution previews. Static screenshots do not have a separate OCR index. Without video search enabled, videos match only on their poster frame. Single-word queries interleave video text matches with visual matches; multi-word phrases spoken or shown verbatim rank first. Set `MEDIA_SEARCH_DEVICE=cpu` to disable Metal and force CPU inference.

The query model and in-memory embedding matrices unload automatically after five minutes without a search (configurable via `--model-idle-seconds`, or full process exit via `--idle-exit-seconds`). Active requests finish before release, and the next query reloads cached weights and vectors in parallel. Metadata browsing, thumbnails, transcripts and status checks do not wake the query model or load vectors. `/api/status` reports `query_model_loaded`, `index_loaded`, `query_model_idle_seconds` and `idle_exit_seconds`.

Indexes (`index.sqlite3`, `video-index.sqlite3`), settings, frame thumbnails, stripped display previews and logs stay in `~/Library/Application Support/MediaSearch`. Set `MEDIA_SEARCH_HOME` to use a different directory. Model weights live in `~/.cache/huggingface`. Hidden and trashed Photos items are excluded. Failed refreshes leave the previous index intact and flag staleness. Findstill opens `Photos.sqlite` read-only and never writes to your Photos library.

## Verify changes

```sh
cargo clippy --all-targets -- -D warnings
cargo test
node scripts/check-server-json.mjs
node scripts/check-ui-buttons.mjs
python3 scripts/check_privacy.py
```

Tests run on synthetic media and cover SQLite indexing, incremental updates and removals, metadata filters, SigLIP2 text and image parity, video frame deduplication, locale selection, resumable indexing, FTS5 ranking, transcript lookup, MCP tool annotations and local HTTP boundaries. They do not measure retrieval quality on personal libraries.

Owned code is licensed under [Apache 2.0](LICENSE). Bundled fonts retain their SIL Open Font License notices in `static/fonts/`. Model weights are downloaded separately under their own Apache 2.0 licence.
