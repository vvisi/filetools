#!/usr/bin/env python3
"""L2 image integrity scanner for local files (full-decode check).

Complements the FileTools L0/L1 structural screen with a full decode pass:
every JPEG/TIFF file is opened and fully decoded with Pillow. Truncated
files raise; files that decode cleanly pass. This catches the corruption
classes that structural screening cannot (damaged entropy data, bad strips
that still parse), while it cannot catch bit flips that decode into wrong
pixels — that requires a byte-level comparison against a trusted reference.

Usage:
    python scan_image_integrity.py <root-dir> [-o report.csv] [--workers N]

Exit codes:
    0  scan finished and found no problems
    1  scan finished and found at least one problem
    2  scan could not run (bad arguments, missing Pillow)
"""

from __future__ import annotations

import argparse
import csv
import sys
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

try:
    from PIL import Image, ImageFile, UnidentifiedImageError
except ImportError:  # pragma: no cover
    print("Pillow is required: pip install pillow", file=sys.stderr)
    raise SystemExit(2)

# Must stay False so truncated files raise during load() instead of being
# silently padded. verify() alone is NOT enough: it checks headers only.
assert ImageFile.LOAD_TRUNCATED_IMAGES is False

SCREENED_EXTENSIONS = {".jpg", ".jpeg", ".tif", ".tiff"}
DETAIL_LIMIT = 200
CSV_FIELDS = ["path", "size", "format", "verdict", "detail"]


def classify(path: Path) -> dict[str, object]:
    """Fully decodes one file and classifies the outcome."""
    try:
        size = path.stat().st_size
    except OSError as error:
        return {"path": str(path), "size": -1, "format": "", "verdict": "stat_failed",
                "detail": str(error)[:DETAIL_LIMIT]}
    ext = path.suffix.lower()
    fmt = "jpeg" if ext in {".jpg", ".jpeg"} else "tiff"
    if size == 0:
        return {"path": str(path), "size": size, "format": fmt, "verdict": "zero_byte",
                "detail": "file size is zero"}
    verdict = "ok"
    detail = ""
    expected_format = "JPEG" if fmt == "jpeg" else "TIFF"
    try:
        with Image.open(path) as image:
            if image.format != expected_format:
                verdict = "not_image"
                detail = f"decoded as {image.format}, expected {expected_format} for this extension"
            else:
                image.load()
    except UnidentifiedImageError:
        verdict = "not_image"
        detail = "Pillow cannot identify the image format"
    except OSError as error:
        text = str(error)
        lowered = text.lower()
        if "truncated" in lowered or "broken data stream" in lowered or "unexpected end" in lowered:
            verdict = "truncated"
        else:
            verdict = "decode_error"
        detail = text[:DETAIL_LIMIT]
    except Exception as error:  # noqa: BLE001 - any decoder failure is a data point
        verdict = "decode_error"
        detail = f"{type(error).__name__}: {error}"[:DETAIL_LIMIT]
    return {"path": str(path), "size": size, "format": fmt, "verdict": verdict, "detail": detail}


def collect(root: Path) -> list[Path]:
    return sorted(
        entry for entry in root.rglob("*")
        if entry.is_file() and entry.suffix.lower() in SCREENED_EXTENSIONS
    )


def main() -> int:
    parser = argparse.ArgumentParser(description="L2 full-decode image integrity scan for local files")
    parser.add_argument("root", type=Path, help="directory to scan recursively")
    parser.add_argument("-o", "--output", type=Path, default=None, help="write a CSV report to this path")
    parser.add_argument("--workers", type=int, default=4, help="parallel decode workers (default 4)")
    args = parser.parse_args()
    if not args.root.is_dir():
        print(f"not a directory: {args.root}", file=sys.stderr)
        return 2
    if args.workers < 1:
        print("--workers must be >= 1", file=sys.stderr)
        return 2

    files = collect(args.root)
    rows: list[dict[str, object]] = []
    with ThreadPoolExecutor(max_workers=args.workers) as pool:
        futures = {pool.submit(classify, path): path for path in files}
        for index, future in enumerate(as_completed(futures), start=1):
            row = future.result()
            rows.append(row)
            if index % 200 == 0 or index == len(files):
                print(f"checked {index}/{len(files)}", file=sys.stderr)

    rows.sort(key=lambda row: str(row["path"]))
    counts: dict[str, int] = {}
    for row in rows:
        counts[str(row["verdict"])] = counts.get(str(row["verdict"]), 0) + 1
    print(f"scanned root: {args.root}")
    print(f"matched files: {len(rows)}")
    for verdict in sorted(counts):
        print(f"  {verdict}: {counts[verdict]}")

    if args.output is not None:
        with args.output.open("w", newline="", encoding="utf-8-sig") as handle:
            writer = csv.DictWriter(handle, fieldnames=CSV_FIELDS)
            writer.writeheader()
            writer.writerows(rows)
        print(f"report written: {args.output}")

    problems = sum(count for verdict, count in counts.items() if verdict != "ok")
    return 1 if problems else 0


if __name__ == "__main__":
    raise SystemExit(main())
