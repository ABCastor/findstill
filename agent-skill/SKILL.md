---
name: media-search
description: Find pictures and video moments in the local Apple Photos library by visual description, visual similarity, text inside photos, or words said or shown in videos, with person, place and date filters. Use for finding a photo, image or video moment for an agent or a vault note.
---

Use the installed `findstill` (or `media-search`) CLI. It returns JSON from the private local index.

```sh
findstill status
findstill search 'a bicycle on a sandy beach' --limit 10
findstill similar <uuid> --limit 12
findstill options
findstill search 'a church' --place London --date-from 2020-01-01 --date-to 2025-12-31
findstill asset <uuid> --preview-path
findstill transcript <uuid>
findstill open <uuid>
findstill index-ocr
findstill export <uuid> --out /absolute/path/to/new-directory
findstill read-page /absolute/path/to/page.jpg
```

Inspect a returned local preview before claiming a match. Use metadata filters for named people and dates. Scores rank visual similarity, they are not confidence percentages. The index covers local photo previews, still-photo OCR text and metadata, and video posters, plus, where video search is on, sampled video frames, speech and on-screen text. A video result carries `moment`: `kind` (`seen`, `said`, `on_screen`), `time_label`, `snippet` for words, and a frame as `thumbnail_url`. Still-photo OCR hits carry `moment` with `kind: "on_screen"` and `snippet`. Use `findstill transcript <uuid>` (or MCP `get_transcript`) to read a video's complete timestamped speech transcript and on-screen OCR text. Photos cannot jump to a time: tell the user where to scrub.

Small handwriting is not indexed. A stale/partial index, OCR progress, and video progress under `video` are reported by `status`.

`export` uses a separately configured signed Photos helper when present, or the native PhotoKit fetcher when Photos access is granted, writing into a new private directory with a SHA-256 provenance hash. Add `--download-missing` only when fetching that selected iCloud resource is in scope. Keep exports and personal OCR drafts outside Git.

For an Obsidian embed, send the exact UUID through the existing Apple Photos plugin's `photo-link.sh`, so the app updates its own mapping. Keep Photos as the original store.

Use `findstill --help` for commands. Chat apps without a shell use `findstill mcp` (or `findstill-mcp`), which offers the same search, visual similarity, inline previews and full video transcript lookup. Website: https://abcastor.com/works/findstill/. Source: https://github.com/ABCastor/findstill.
