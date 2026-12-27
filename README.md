# Findstill

[![checks](https://github.com/ABCastor/findstill/actions/workflows/checks.yml/badge.svg?branch=main)](https://github.com/ABCastor/findstill/actions/workflows/checks.yml?query=branch%3Amain)

Findstill is a local semantic search engine for your Apple Photos library on Apple Silicon Macs, exposed as a browser gallery, a JSON CLI, a Raycast extension, and an [MCP](https://modelcontextprotocol.io) server. It opens `Photos.sqlite` read-only, keeps every index and transcript on your Mac, and drops to 0 MiB of RAM when idle.

<p><a href="https://github.com/ABCastor/findstill/releases/latest"><img src="docs/findstill-preview.webp" width="880" alt="Findstill searching synthetic photos by scene description in 1 ms, jumping inside a video by spoken words and on-screen signs, and dropping to 0 MB at rest"></a></p>

<sub><a href="https://github.com/ABCastor/findstill/releases/latest">Watch the 30-second film</a> (1080p60 with sound). Recorded live on a synthetic demo library. Music: "<a href="https://freemusicarchive.org/music/Broke_For_Free/Something_EP/Broke_For_Free_-_Something_EP_-_05_Something_Elated/">Something Elated</a>" by Broke For Free, <a href="https://creativecommons.org/licenses/by/3.0/us/">CC BY 3.0 US</a>.</sub>

## Why Findstill

Apple Photos with Apple Intelligence searches photos by description and text, and finds visual scenes in videos, inside the Photos app. It still has no spoken-dialogue search or video transcripts, no visual "find similar" lookup, and no API, CLI, or MCP interface for scripts and AI assistants.

Findstill fuses five signals in one local query without copying your library out of Apple Photos:

| Capability | Findstill | Apple Photos | [Immich](https://immich.app) | [Queryable](https://queryable.app) | [apple-photos-mcp](https://github.com/sweetrb/apple-photos-mcp) |
|---|---|---|---|---|---|
| Uses existing Apple Photos library read-only | Yes | Yes | No (separate server) | iOS only | Yes |
| Visual meaning search ([SigLIP2](https://huggingface.co/google/siglip2-base-patch16-224)) | Yes | Yes | Yes (CLIP) | Yes (MobileCLIP) | No (Apple labels only) |
| Visual similarity ("find similar") | Yes (< 1 ms) | No | No | No | No |
| Text inside still photos (Apple Vision OCR) | Yes | Yes | Yes | Yes | No |
| Video frames + on-screen signs + spoken speech | Yes (all 3 + transcripts) | Frames only | Frames only | No | No |
| Browser gallery, JSON CLI, Raycast, and MCP | All four | App only | Web / mobile | iOS app only | MCP only |
| Idle memory footprint | 0 MiB (auto-exit) / 6.3 MiB | System daemon | Docker + Postgres | iOS app | Python process |

Use Apple Photos directly if you only search on an iPhone or never need spoken video search, visual similarity, or agent access. Use Immich if you want multi-device self-hosted storage outside Apple Photos.

## Speed and memory

Findstill is a single 11 MB native Rust binary paired with a small Swift helper for Apple Vision, AVFoundation, and [SpeechAnalyzer](https://developer.apple.com/documentation/speech/speechanalyzer). Zero Python, PyTorch, or background database daemons.

Measured on Apple Silicon against a live library of **29,214 photos and 1,545 indexed videos** (43,429 visual embeddings, 4,938 video text segments; warm HTTP figures are the median of three 140-query runs):

| Metric | Measured | How it works |
|---|---:|---|
| Warm search (HTTP p50 / p95) | **1.0 ms / 9.8 ms** | ARM NEON Int8 `SDOT` scan (0.39 ms) + exact F16 rerank fused with SQLite FTS5 |
| Visual similarity (`similar`) | **0.92 ms** | Direct stored-vector lookup across photos and video frames, zero model load |
| Cold wake + first semantic search | **78.7 ms** | Zero-copy mmap BPE tokenizer (0.42 ms, 0.14 MiB) + mmap vector cache (1.5 ms) + Q8 text tower (91 MB, min cosine 0.99997) |
| Peak active RAM (searching) | **252 MiB** | Only the text tower and active mmap pages are touched; vision weights stay unloaded |
| Persistent idle RAM (after 5 min) | **6.3 MiB** | Unloads weights and vectors and recycles cleanly over the same listening socket |
| CLI / MCP idle RAM | **0 MiB** | Auto-exits cleanly after 5 min idle and wakes on the next call in ~10 ms |

Initial one-time cache creation from the downloaded SigLIP2 weights takes ~1.1 s; every later cold wake hits the caches directly.

## Quickstart

Requires macOS 14+ on Apple Silicon (macOS 26+ for on-device video speech transcription).

```sh
npm install -g findstill
findstill prepare-model   # downloads google/siglip2-base-patch16-224 once from Hugging Face
findstill index           # indexes local photo previews and video posters (never downloads iCloud originals)
findstill serve           # opens http://127.0.0.1:18473
```

Search from the terminal (starts the local server on demand and exits back to 0 MiB after 5 minutes idle):

```sh
findstill search "red bicycle by the sea" --limit 10
findstill similar <uuid> --limit 12
findstill search "platform 4 milano" --media-type video
findstill transcript <uuid>
findstill open <uuid>
```

## AI assistants (MCP)

Findstill publishes `io.github.ABCastor/findstill` to the [Official MCP Registry](https://registry.modelcontextprotocol.io) and runs locally over stdio (`npx -y findstill mcp`), returning inline photo previews and an interactive gallery without sending photos to the cloud.

```sh
# Claude Code
claude mcp add --transport stdio findstill -- npx -y findstill mcp

# Codex
codex mcp add findstill -- npx -y findstill mcp
```

For Claude Desktop, Cursor, or any MCP client, add:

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

Tools exposed (all read-only except `open_in_photos`): `search_photos`, `find_similar_photos`, `get_photo`, `get_transcript`, `photo_filters`, `photo_status`, `photo_thumbnails`, and `open_in_photos`. Claude Code plugin manifests live in `claude-plugin/` and `.claude-plugin/marketplace.json`; the desktop-only OpenAI plugin package lives in `plugin/`.

## Still-photo OCR and search inside videos

**Still-photo OCR** (opt-in, resumable) runs Apple Vision over local photo previews so screenshots, receipts, signs, and book pages match exact words alongside visual meaning:

```sh
findstill index-ocr
```

**Video search** (opt-in, resumable) samples frames every 2 seconds, drops near-duplicates, embeds kept frames with SigLIP2, reads on-screen text with Apple Vision, and transcribes speech on device with Apple SpeechAnalyzer across your configured locales:

```sh
findstill video-search on --locales en-US,it-IT --min-free-gb 30
findstill index-videos
findstill status
```

**What video indexing implies for iCloud libraries:** Findstill fetches one video at a time into a private temporary directory, indexes it, and deletes its temp copy immediately. Asking Apple Photos for an iCloud original can cause macOS Photos itself to cache that original locally until macOS reclaims purgeable space; `--min-free-gb` pauses the run automatically before your free-space floor is crossed.

## Privacy and limits

- **Local only:** `Photos.sqlite` is opened read-only. Indexes, caches, thumbnails, OCR text, and transcripts live under `~/Library/Application Support/MediaSearch` with `0600`/`0700` permissions. The HTTP server binds strictly to `127.0.0.1` with Host, Origin, and strict CSP checks.
- **Scrubbing in Apple Photos:** Apple Photos has no AppleScript API to seek a video to a timestamp, so `open_in_photos` selects the video and Findstill shows the exact timestamp to scrub to.
- **Platform:** Apple Silicon macOS 14+ only; on-device speech transcription requires macOS 26+. Small handwriting is not reliably indexed by Vision OCR.
- **Raycast extension:** lives in [`raycast/`](raycast/) (`Search Photos` and `Find Similar Photos`).

## License

Apache 2.0 ([LICENSE](LICENSE)). The Raycast extension in `raycast/` is MIT.

<p><a href="https://abcastor.com"><img src="docs/castor-footer.svg" width="350" alt="Chip, the Castor beaver, Castor, we give a dam"></a></p>

<p><sub>By <a href="https://emanuelegrusso.com">Emanuele Russo</a></sub></p>
