#!/usr/bin/env python3
"""Writes ``site/demo/constellation/earth.json``: coastlines and cities for the Constellation demo.

Both come from Natural Earth (https://www.naturalearthdata.com), which is in the public domain. The
two source files are pinned to a release and to their SHA-256 digests; the script downloads them,
or reads them from ``--sources``. The output is committed, so neither the site build nor the page
needs the network.

* ``land``: the rings of the 1:110m land polygons, in tenths of a degree, each as
  ``[lon, lat, dlon, dlat, ...]`` (the first point, then differences).
* ``cities``: ``[name, latitude, longitude]`` of 120 cities: the largest of the 1:110m populated
  places that are at least 340 km apart, and ten remote islands. The order is part of the model: it
  numbers the nodes of the network.

    python scripts/earth_data.py [--sources DIRECTORY] [--check]
"""

from __future__ import annotations

import argparse
import hashlib
import itertools
import json
import math
import sys
import urllib.request
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "site" / "demo" / "constellation" / "earth.json"
RELEASE = "v5.1.2"
SOURCE = f"https://raw.githubusercontent.com/nvkelso/natural-earth-vector/{RELEASE}/geojson"
FILES = {
    "ne_110m_land.geojson": "9e0729ee253ca7d7a5c4ae9395fb1902264c5377c52e224d13dd85010e2835d9",
    "ne_110m_populated_places_simple.geojson": "0dbd25c9ad8bd797ddf164b067f563be5c16be2c002254eb594862377963f9dc",
}
CITIES = 120
APART = 340.0  # km
ISLANDS = [
    "Reykjavík",
    "Suva",
    "Apia",
    "Nuku'alofa",
    "Port Vila",
    "Honiara",
    "Praia",
    "Malé",
    "Port Louis",
    "Majuro",
]
SPELLING = {"Ōsaka": "Osaka"}
EARTH_RADIUS = 6371.0


def fetch(name: str, sources: Path | None) -> Any:
    if sources is not None:
        data = (sources / name).read_bytes()
    else:
        with urllib.request.urlopen(f"{SOURCE}/{name}", timeout=60) as reply:
            data = reply.read()
    found = hashlib.sha256(data).hexdigest()
    if found != FILES[name]:
        raise SystemExit(f"error: {name} has the digest {found}, not the pinned {FILES[name]}")
    return json.loads(data)


def rings(land: Any) -> list[list[int]]:
    out = []
    for feature in land["features"]:
        geometry = feature["geometry"]
        polygons = [geometry["coordinates"]] if geometry["type"] == "Polygon" else geometry["coordinates"]
        for polygon in polygons:
            for ring in polygon:
                points = [(round(lon * 10), round(lat * 10)) for lon, lat, *_ in ring]
                points = [p for i, p in enumerate(points) if i == 0 or p != points[i - 1]]
                flat = [*points[0]]
                for (x0, y0), (x1, y1) in itertools.pairwise(points):
                    flat += [x1 - x0, y1 - y0]
                if len(points) > 3:
                    out.append(flat)
    return out


def distance(a: tuple[str, float, float], b: tuple[str, float, float]) -> float:
    lat_a, lon_a, lat_b, lon_b = map(math.radians, (a[1], a[2], b[1], b[2]))
    cosine = math.sin(lat_a) * math.sin(lat_b) + math.cos(lat_a) * math.cos(lat_b) * math.cos(lon_a - lon_b)
    return EARTH_RADIUS * math.acos(max(-1.0, min(1.0, cosine)))


def cities(places: Any) -> list[tuple[str, float, float]]:
    ranked = []
    for feature in places["features"]:
        properties = feature["properties"]
        lon, lat = feature["geometry"]["coordinates"]
        name = " ".join(properties["name"].split())
        ranked.append((-properties["pop_max"], SPELLING.get(name, name), round(lat, 3), round(lon, 3)))
    ranked.sort()
    by_name = {name: (name, lat, lon) for _, name, lat, lon in ranked}
    chosen: list[tuple[str, float, float]] = []
    for _, name, lat, lon in ranked:
        city = (name, lat, lon)
        if name not in ISLANDS and all(distance(city, other) >= APART for other in chosen):
            chosen.append(city)
    return chosen[: CITIES - len(ISLANDS)] + [by_name[name] for name in ISLANDS]


def generate(sources: Path | None) -> str:
    land = rings(fetch("ne_110m_land.geojson", sources))
    chosen = cities(fetch("ne_110m_populated_places_simple.geojson", sources))
    lines = [
        "{",
        f'"source": "Natural Earth {RELEASE}, 1:110m land and populated places, public domain; scripts/earth_data.py",',
        '"cities": [',
        ",\n".join(json.dumps(list(city), ensure_ascii=False) for city in chosen),
        "],",
        '"land": [',
        ",\n".join(json.dumps(ring, separators=(",", ":")) for ring in land),
        "]",
        "}",
    ]
    return "\n".join(lines) + "\n"


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--sources", type=Path, help="directory that holds the two Natural Earth files")
    ap.add_argument("--check", action="store_true", help="fail unless the committed file is up to date")
    args = ap.parse_args(argv)
    text = generate(args.sources)
    if args.check:
        if not OUT.is_file() or OUT.read_text(encoding="utf-8") != text:
            print(f"error: {OUT} is not what the sources give; run python scripts/earth_data.py", file=sys.stderr)
            return 1
        print(f"{OUT} is up to date")
        return 0
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(text, encoding="utf-8", newline="\n")
    print(f"wrote {OUT} ({len(text.encode())} bytes)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
