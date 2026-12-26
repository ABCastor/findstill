# Findstill plugin for Claude

Search your local Apple Photos library from Claude by describing a picture, or by words spoken or written on screen inside videos, filtered by person, place, date range and media type.

## Install

Install Findstill and index your Photos library first (macOS on Apple Silicon):

```sh
npm install -g findstill
findstill install --photos-library "$HOME/Pictures/Photos Library.photoslibrary"
findstill index
```

The MCP server starts the local Findstill service automatically if it is not already running.

Then install this plugin in Claude Code from GitHub:

```sh
/plugin marketplace add Anneo22/findstill
/plugin install findstill@findstill
```

## Tools

| Tool | What it does |
|---|---|
| `search_photos` | Search photos and video moments by visual description, speech or on-screen text, with inline previews |
| `get_photo` | Metadata and a larger preview of one item by UUID |
| `get_transcript` | Full timestamped speech transcript and on-screen OCR text for a video |
| `open_in_photos` | Open a photo or video in Apple Photos (reports the timestamp to scrub to for videos) |
| `photo_filters` | Exact person and place names available as filters |
| `photo_status` | Index coverage, video progress and freshness |

## Privacy

The MCP server talks only to the loopback Findstill service (`127.0.0.1:18473`) and never touches your Photos library directly. Returned preview JPEGs have EXIF and location metadata stripped, though any image attached to a cloud chat is sent to that chat provider.

## Links

- Source: https://github.com/Anneo22/findstill (Apache 2.0)
- Support: https://github.com/Anneo22/findstill/issues
