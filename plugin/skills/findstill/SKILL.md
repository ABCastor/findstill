---
name: findstill
description: Search the local Apple Photos library on macOS by visual description, visual similarity, text inside photos, or words said or shown on screen inside videos, with person, place, and date filters.
---

Use the `findstill` MCP tools (or the `findstill` CLI if running in a local shell) to search the user's local Apple Photos library on Apple Silicon Macs.

- `search_photos`: find photos and video moments by natural-language description, words spoken in videos, or text printed on screen in photos and videos, optionally filtered by `person`, `place`, `date_from`, `date_to`, `media_type`, or `has_text`.
- `find_similar_photos`: find visually similar photos and video frames from a chosen asset UUID.
- `get_transcript`: read a video's complete timestamped speech and on-screen OCR transcript.
- `photo_filters`: list available people, places, and library counts before filtering.
- `get_photo`: inspect full metadata and a local preview for one asset UUID.
- `open_in_photos`: open and select an exact item in Apple Photos (for a video moment, tell the user the exact timestamp to scrub to).
- `photo_status`: check index coverage, OCR progress, and video indexing progress.

Everything stays on the user's Mac and Photos.sqlite is opened read-only. Never claim a match without checking the returned preview or snippet, and never treat raw similarity scores as percentages.
