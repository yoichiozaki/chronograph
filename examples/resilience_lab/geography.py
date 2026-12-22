"""Geography of the synthetic network: Japan's 47 prefectures.

Coordinates are approximate positions of the prefectural capitals and of a few other towns per
prefecture (used to place depots and delivery points on land); populations are rounded figures in
millions (about 2020). Every capacity, transit time, demand and cost derived from them is
synthetic: the lab demonstrates the analysis, it does not describe a real logistics network.
"""

from __future__ import annotations

import math
from dataclasses import dataclass


@dataclass(frozen=True)
class Prefecture:
    """One prefecture: its capital (the regional hub) and other towns (depot sites)."""

    name: str
    lat: float
    lon: float
    population: float
    towns: tuple[tuple[str, float, float], ...] = ()


PREFECTURES: tuple[Prefecture, ...] = (
    Prefecture(
        "Hokkaido",
        43.06,
        141.35,
        5.22,
        (
            ("Asahikawa", 43.77, 142.37),
            ("Hakodate", 41.77, 140.73),
            ("Kushiro", 42.98, 144.38),
            ("Obihiro", 42.92, 143.20),
            ("Kitami", 43.80, 143.90),
            ("Muroran", 42.32, 140.97),
        ),
    ),
    Prefecture("Aomori", 40.82, 140.74, 1.24, (("Hachinohe", 40.51, 141.49), ("Hirosaki", 40.60, 140.46))),
    Prefecture(
        "Iwate",
        39.70,
        141.15,
        1.21,
        (("Ichinoseki", 38.93, 141.13), ("Kitakami", 39.29, 141.11), ("Miyako", 39.64, 141.95)),
    ),
    Prefecture("Miyagi", 38.27, 140.87, 2.30, (("Ishinomaki", 38.43, 141.30), ("Osaki", 38.58, 140.96))),
    Prefecture("Akita", 39.72, 140.10, 0.96, (("Yokote", 39.31, 140.57), ("Odate", 40.27, 140.56))),
    Prefecture("Yamagata", 38.24, 140.36, 1.07, (("Sakata", 38.91, 139.84), ("Yonezawa", 37.92, 140.12))),
    Prefecture(
        "Fukushima",
        37.75,
        140.47,
        1.83,
        (("Koriyama", 37.40, 140.38), ("Iwaki", 37.05, 140.89), ("Aizu", 37.49, 139.93)),
    ),
    Prefecture("Ibaraki", 36.34, 140.45, 2.87, (("Tsukuba", 36.08, 140.11), ("Hitachi", 36.60, 140.65))),
    Prefecture("Tochigi", 36.57, 139.88, 1.93, (("Oyama", 36.31, 139.80), ("Nikko", 36.72, 139.70))),
    Prefecture("Gunma", 36.39, 139.06, 1.94, (("Takasaki", 36.32, 139.00), ("Ota", 36.29, 139.38))),
    Prefecture("Saitama", 35.86, 139.65, 7.34, (("Kumagaya", 36.15, 139.39), ("Kawagoe", 35.93, 139.49))),
    Prefecture(
        "Chiba",
        35.61,
        140.12,
        6.28,
        (("Kisarazu", 35.38, 139.92), ("Choshi", 35.73, 140.83), ("Narita", 35.78, 140.32)),
    ),
    Prefecture("Tokyo", 35.69, 139.69, 14.0, (("Hachioji", 35.66, 139.32), ("Koto", 35.67, 139.82))),
    Prefecture("Kanagawa", 35.45, 139.64, 9.24, (("Odawara", 35.26, 139.16), ("Atsugi", 35.44, 139.36))),
    Prefecture("Niigata", 37.90, 139.02, 2.20, (("Nagaoka", 37.45, 138.85), ("Joetsu", 37.15, 138.24))),
    Prefecture("Toyama", 36.70, 137.21, 1.03, (("Takaoka", 36.75, 137.02),)),
    Prefecture("Ishikawa", 36.59, 136.63, 1.13, (("Wajima", 37.39, 136.90), ("Komatsu", 36.40, 136.45))),
    Prefecture("Fukui", 36.07, 136.22, 0.77, (("Tsuruga", 35.65, 136.06),)),
    Prefecture("Yamanashi", 35.66, 138.57, 0.81, (("Fujiyoshida", 35.49, 138.81),)),
    Prefecture("Nagano", 36.65, 138.18, 2.05, (("Matsumoto", 36.24, 137.97), ("Iida", 35.51, 137.82))),
    Prefecture("Gifu", 35.39, 136.72, 1.98, (("Takayama", 36.15, 137.25), ("Ogaki", 35.36, 136.62))),
    Prefecture("Shizuoka", 34.98, 138.38, 3.63, (("Hamamatsu", 34.71, 137.73), ("Numazu", 35.10, 138.86))),
    Prefecture("Aichi", 35.18, 136.91, 7.54, (("Toyota", 35.08, 137.16), ("Toyohashi", 34.77, 137.39))),
    Prefecture("Mie", 34.73, 136.51, 1.77, (("Yokkaichi", 34.97, 136.62), ("Ise", 34.49, 136.71))),
    Prefecture("Shiga", 35.00, 135.87, 1.41, (("Hikone", 35.27, 136.26),)),
    Prefecture("Kyoto", 35.02, 135.76, 2.58, (("Fukuchiyama", 35.30, 135.13),)),
    Prefecture("Osaka", 34.69, 135.52, 8.84, (("Sakai", 34.57, 135.48), ("Hirakata", 34.81, 135.65))),
    Prefecture("Hyogo", 34.69, 135.18, 5.47, (("Himeji", 34.82, 134.69), ("Toyooka", 35.54, 134.82))),
    Prefecture("Nara", 34.69, 135.83, 1.32, (("Gojo", 34.35, 135.69),)),
    Prefecture("Wakayama", 34.23, 135.17, 0.92, (("Tanabe", 33.73, 135.38), ("Shingu", 33.72, 135.99))),
    Prefecture("Tottori", 35.50, 134.24, 0.55, (("Yonago", 35.43, 133.33),)),
    Prefecture("Shimane", 35.47, 133.05, 0.67, (("Hamada", 34.90, 132.08), ("Masuda", 34.67, 131.84))),
    Prefecture("Okayama", 34.66, 133.93, 1.89, (("Kurashiki", 34.59, 133.77), ("Tsuyama", 35.07, 134.00))),
    Prefecture("Hiroshima", 34.40, 132.46, 2.80, (("Fukuyama", 34.49, 133.36), ("Miyoshi", 34.80, 132.85))),
    Prefecture("Yamaguchi", 34.19, 131.47, 1.34, (("Shimonoseki", 33.96, 130.94), ("Iwakuni", 34.17, 132.22))),
    Prefecture("Tokushima", 34.07, 134.56, 0.72, (("Anan", 33.92, 134.66),)),
    Prefecture("Kagawa", 34.34, 134.04, 0.95, (("Marugame", 34.29, 133.80),)),
    Prefecture(
        "Ehime",
        33.84,
        132.77,
        1.33,
        (("Imabari", 34.07, 133.00), ("Niihama", 33.96, 133.28), ("Uwajima", 33.22, 132.56)),
    ),
    Prefecture("Kochi", 33.56, 133.53, 0.69, (("Nankoku", 33.58, 133.64), ("Shimanto", 32.99, 132.93))),
    Prefecture("Fukuoka", 33.61, 130.42, 5.14, (("Kitakyushu", 33.88, 130.88), ("Kurume", 33.32, 130.51))),
    Prefecture("Saga", 33.25, 130.30, 0.81, (("Karatsu", 33.45, 129.97),)),
    Prefecture("Nagasaki", 32.74, 129.87, 1.31, (("Sasebo", 33.18, 129.72),)),
    Prefecture("Kumamoto", 32.79, 130.74, 1.74, (("Yatsushiro", 32.51, 130.60), ("Aso", 32.95, 131.10))),
    Prefecture("Oita", 33.24, 131.61, 1.12, (("Nakatsu", 33.60, 131.19), ("Saiki", 32.96, 131.90))),
    Prefecture("Miyazaki", 31.91, 131.42, 1.07, (("Nobeoka", 32.58, 131.67), ("Miyakonojo", 31.72, 131.06))),
    Prefecture("Kagoshima", 31.56, 130.56, 1.59, (("Kanoya", 31.38, 130.85), ("Satsumasendai", 31.81, 130.30))),
    Prefecture("Okinawa", 26.21, 127.68, 1.47, (("Nago", 26.59, 127.98),)),
)

#: Trunk links between prefectural hubs: (prefecture, prefecture, kind). Kinds: ``road``
#: (expressway), ``fixed`` (a tunnel or bridge that is the only fixed link of its strait) and
#: ``sea`` (ferry or RoRo service).
TRUNK: tuple[tuple[str, str, str], ...] = (
    ("Hokkaido", "Aomori", "fixed"),
    ("Hokkaido", "Ibaraki", "sea"),
    ("Hokkaido", "Niigata", "sea"),
    ("Aomori", "Iwate", "road"),
    ("Aomori", "Akita", "road"),
    ("Iwate", "Akita", "road"),
    ("Iwate", "Miyagi", "road"),
    ("Miyagi", "Akita", "road"),
    ("Miyagi", "Yamagata", "road"),
    ("Miyagi", "Fukushima", "road"),
    ("Akita", "Yamagata", "road"),
    ("Yamagata", "Fukushima", "road"),
    ("Yamagata", "Niigata", "road"),
    ("Fukushima", "Ibaraki", "road"),
    ("Fukushima", "Tochigi", "road"),
    ("Fukushima", "Niigata", "road"),
    ("Ibaraki", "Tochigi", "road"),
    ("Ibaraki", "Saitama", "road"),
    ("Ibaraki", "Chiba", "road"),
    ("Tochigi", "Gunma", "road"),
    ("Tochigi", "Saitama", "road"),
    ("Gunma", "Saitama", "road"),
    ("Gunma", "Niigata", "road"),
    ("Gunma", "Nagano", "road"),
    ("Saitama", "Chiba", "road"),
    ("Saitama", "Tokyo", "road"),
    ("Chiba", "Tokyo", "road"),
    ("Chiba", "Kanagawa", "fixed"),
    ("Tokyo", "Kanagawa", "road"),
    ("Tokyo", "Yamanashi", "road"),
    ("Tokyo", "Okinawa", "sea"),
    ("Kanagawa", "Yamanashi", "road"),
    ("Kanagawa", "Shizuoka", "road"),
    ("Niigata", "Toyama", "road"),
    ("Niigata", "Nagano", "road"),
    ("Toyama", "Ishikawa", "road"),
    ("Toyama", "Gifu", "road"),
    ("Ishikawa", "Fukui", "road"),
    ("Fukui", "Shiga", "road"),
    ("Yamanashi", "Nagano", "road"),
    ("Yamanashi", "Shizuoka", "road"),
    ("Nagano", "Gifu", "road"),
    ("Nagano", "Aichi", "road"),
    ("Gifu", "Aichi", "road"),
    ("Gifu", "Shiga", "road"),
    ("Shizuoka", "Aichi", "road"),
    ("Aichi", "Mie", "road"),
    ("Mie", "Shiga", "road"),
    ("Mie", "Nara", "road"),
    ("Shiga", "Kyoto", "road"),
    ("Kyoto", "Osaka", "road"),
    ("Kyoto", "Hyogo", "road"),
    ("Kyoto", "Nara", "road"),
    ("Osaka", "Hyogo", "road"),
    ("Osaka", "Nara", "road"),
    ("Osaka", "Wakayama", "road"),
    ("Osaka", "Fukuoka", "sea"),
    ("Nara", "Wakayama", "road"),
    ("Hyogo", "Tottori", "road"),
    ("Hyogo", "Okayama", "road"),
    ("Hyogo", "Tokushima", "fixed"),
    ("Tottori", "Shimane", "road"),
    ("Tottori", "Okayama", "road"),
    ("Shimane", "Hiroshima", "road"),
    ("Shimane", "Yamaguchi", "road"),
    ("Okayama", "Hiroshima", "road"),
    ("Okayama", "Kagawa", "fixed"),
    ("Hiroshima", "Yamaguchi", "road"),
    ("Hiroshima", "Ehime", "fixed"),
    ("Yamaguchi", "Fukuoka", "fixed"),
    ("Tokushima", "Kagawa", "road"),
    ("Tokushima", "Kochi", "road"),
    ("Kagawa", "Ehime", "road"),
    ("Ehime", "Kochi", "road"),
    ("Ehime", "Oita", "sea"),
    ("Fukuoka", "Saga", "road"),
    ("Fukuoka", "Kumamoto", "road"),
    ("Fukuoka", "Oita", "road"),
    ("Saga", "Nagasaki", "road"),
    ("Kumamoto", "Oita", "road"),
    ("Kumamoto", "Miyazaki", "road"),
    ("Kumamoto", "Kagoshima", "road"),
    ("Oita", "Miyazaki", "road"),
    ("Miyazaki", "Kagoshima", "road"),
    ("Kagoshima", "Okinawa", "sea"),
)

#: Share of national production by prefecture (plants); the total is 1. The islands produce less
#: than they consume, so they depend on links to Honshu.
PLANTS: tuple[tuple[str, float], ...] = (
    ("Aichi", 0.22),
    ("Saitama", 0.19),
    ("Osaka", 0.17),
    ("Ibaraki", 0.10),
    ("Hyogo", 0.08),
    ("Hiroshima", 0.07),
    ("Miyagi", 0.06),
    ("Fukuoka", 0.05),
    ("Hokkaido", 0.03),
    ("Niigata", 0.03),
)

#: Display shift (degrees of latitude, longitude) that moves Okinawa into an inset just south-west
#: of Kyushu, as many maps of Japan do. Hazards always use the true coordinates.
OKINAWA_INSET = (4.6, 1.6)

BY_NAME: dict[str, Prefecture] = {p.name: p for p in PREFECTURES}

#: The nine regions of Japan (Okinawa on its own), north to south, with their prefectures.
REGIONS: dict[str, tuple[str, ...]] = {
    "Hokkaido": ("Hokkaido",),
    "Tohoku": ("Aomori", "Iwate", "Miyagi", "Akita", "Yamagata", "Fukushima"),
    "Kanto": ("Ibaraki", "Tochigi", "Gunma", "Saitama", "Chiba", "Tokyo", "Kanagawa"),
    "Chubu": ("Niigata", "Toyama", "Ishikawa", "Fukui", "Yamanashi", "Nagano", "Gifu", "Shizuoka", "Aichi"),
    "Kinki": ("Mie", "Shiga", "Kyoto", "Osaka", "Hyogo", "Nara", "Wakayama"),
    "Chugoku": ("Tottori", "Shimane", "Okayama", "Hiroshima", "Yamaguchi"),
    "Shikoku": ("Tokushima", "Kagawa", "Ehime", "Kochi"),
    "Kyushu": ("Fukuoka", "Saga", "Nagasaki", "Kumamoto", "Oita", "Miyazaki", "Kagoshima"),
    "Okinawa": ("Okinawa",),
}
REGION_OF: dict[str, str] = {p: region for region, prefs in REGIONS.items() for p in prefs}


def distance_km(lat1: float, lon1: float, lat2: float, lon2: float) -> float:
    """Great-circle distance in kilometres (haversine, spherical Earth)."""
    p1, p2 = math.radians(lat1), math.radians(lat2)
    dp, dl = p2 - p1, math.radians(lon2 - lon1)
    a = math.sin(dp / 2) ** 2 + math.cos(p1) * math.cos(p2) * math.sin(dl / 2) ** 2
    return 2 * 6371.0 * math.asin(math.sqrt(min(1.0, a)))


def _project(p: tuple[float, float], k: float) -> tuple[float, float]:
    """A ``(lat, lon)`` point in kilometres of a local equirectangular projection whose reference
    latitude has the cosine ``k``."""
    return p[1] * 111.32 * k, p[0] * 110.57


def _point_segment(p: tuple[float, float], a: tuple[float, float], b: tuple[float, float]) -> float:
    """Distance from ``p`` to the segment ``a``–``b`` in the plane."""
    dx, dy = b[0] - a[0], b[1] - a[1]
    length2 = dx * dx + dy * dy
    t = 0.0 if length2 == 0 else max(0.0, min(1.0, ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / length2))
    return math.hypot(p[0] - (a[0] + t * dx), p[1] - (a[1] + t * dy))


def _orientation(a: tuple[float, float], b: tuple[float, float], c: tuple[float, float]) -> float:
    """Positive if ``a``, ``b``, ``c`` turn counter-clockwise, negative if clockwise, zero if
    collinear."""
    return (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])


def _within(p: tuple[float, float], a: tuple[float, float], b: tuple[float, float]) -> bool:
    """Whether ``p``, collinear with ``a`` and ``b``, lies on the segment ``a``–``b``."""
    return min(a[0], b[0]) <= p[0] <= max(a[0], b[0]) and min(a[1], b[1]) <= p[1] <= max(a[1], b[1])


def segment_distance_km(lat: float, lon: float, a: tuple[float, float], b: tuple[float, float]) -> float:
    """Distance from a point to the segment ``a``–``b`` (local equirectangular projection)."""
    k = math.cos(math.radians((a[0] + b[0] + 2 * lat) / 4))
    return _point_segment(_project((lat, lon), k), _project(a, k), _project(b, k))


def segments_distance_km(
    a: tuple[float, float], b: tuple[float, float], c: tuple[float, float], d: tuple[float, float]
) -> float:
    """Distance between the segments ``a``–``b`` and ``c``–``d`` of ``(lat, lon)`` points, in one
    local equirectangular projection of all four: zero if they cross, touch or overlap, otherwise
    the smallest distance from an endpoint of one segment to the other (where the minimum of two
    disjoint segments lies)."""
    k = math.cos(math.radians((a[0] + b[0] + c[0] + d[0]) / 4))
    pa, pb, pc, pd = _project(a, k), _project(b, k), _project(c, k), _project(d, k)
    o1, o2 = _orientation(pa, pb, pc), _orientation(pa, pb, pd)
    o3, o4 = _orientation(pc, pd, pa), _orientation(pc, pd, pb)
    if (o1 > 0 > o2 or o1 < 0 < o2) and (o3 > 0 > o4 or o3 < 0 < o4):
        return 0.0
    if (
        (o1 == 0 and _within(pc, pa, pb))
        or (o2 == 0 and _within(pd, pa, pb))
        or (o3 == 0 and _within(pa, pc, pd))
        or (o4 == 0 and _within(pb, pc, pd))
    ):
        return 0.0
    return min(
        _point_segment(pa, pc, pd), _point_segment(pb, pc, pd), _point_segment(pc, pa, pb), _point_segment(pd, pa, pb)
    )
