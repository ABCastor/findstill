"""Warm search latency against a running Findstill service: p50/p95 in milliseconds.

Usage: python3 scripts/bench_search.py [--url URL] [--rounds N]
Queries are generic and contain nothing from any library. Output is JSON only.
"""
import argparse
import http.client
import json
import statistics
import time
import urllib.parse

QUERIES = [
    "beach at sunset", "a dog on a sofa", "snow on mountains", "birthday cake", "airplane cockpit",
    "city street at night", "a plate of pasta", "people dancing", "a red car", "forest path",
    "someone laughing", "a boat on the sea", "train station", "a cat sleeping", "fireworks",
    "a bicycle", "a museum painting", "rain on a window", "a mountain lake", "a crowded concert",
    "landing", "checklist", "grazie", "flaps", "ciao a tutti", "runway", "menu", "welcome",
]


def percentile(values, share):
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, round(share * (len(ordered) - 1)))]


def get_json(conn, path):
    conn.request("GET", path)
    resp = conn.getresponse()
    body = resp.read()
    if resp.status != 200:
        raise RuntimeError(f"GET {path} returned HTTP {resp.status}: {body[:200]!r}")
    return json.loads(body)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--url", default="http://127.0.0.1:18473")
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--limit", type=int, default=60)
    args = parser.parse_args()
    parsed = urllib.parse.urlparse(args.url)
    host = parsed.hostname or "127.0.0.1"
    port = parsed.port or (443 if parsed.scheme == "https" else 80)
    conn_cls = http.client.HTTPSConnection if parsed.scheme == "https" else http.client.HTTPConnection
    conn = conn_cls(host, port, timeout=600)
    wall, server = [], []
    try:
        for query in QUERIES[:3]:
            qs = urllib.parse.urlencode({"q": query, "limit": args.limit})
            get_json(conn, f"/api/search?{qs}")
        for _ in range(args.rounds):
            for query in QUERIES:
                qs = urllib.parse.urlencode({"q": query, "limit": args.limit})
                started = time.perf_counter()
                payload = get_json(conn, f"/api/search?{qs}")
                wall.append((time.perf_counter() - started) * 1000)
                server.append(payload.get("elapsed_ms") or 0)
        status = get_json(conn, "/api/status")
    finally:
        conn.close()
    video = status.get("video") or {}
    print(json.dumps({
        "requests": len(wall),
        "limit": args.limit,
        "indexed_assets": status.get("indexed"),
        "videos_indexed": video.get("done"),
        "video_frames": video.get("frames"),
        "text_segments": sum(video.get(k) or 0 for k in ("said_segments", "on_screen_segments")),
        "wall_ms": {
            "p50": round(statistics.median(wall), 1),
            "p95": round(percentile(wall, 0.95), 1),
            "max": round(max(wall), 1),
        },
        "server_ms": {
            "p50": round(statistics.median(server), 1),
            "p95": round(percentile(server, 0.95), 1),
        },
    }, indent=2))


if __name__ == "__main__":
    main()
