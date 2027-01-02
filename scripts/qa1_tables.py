# SPDX-License-Identifier: Apache-2.0
"""The fictional lantern depot exports. No keys or grading logic here."""

from datetime import date, timedelta
from hashlib import sha256
import json
from pathlib import Path

BUNDLE = Path(__file__).resolve().parents[1] / "docs/benchmark"
QUESTIONS = BUNDLE / "codemode/questions.json"
SIZES = {"small": 240, "medium": 5000, "large": 100000, "wide": 27}
SEED = 170007
NAMES = ("line", "lot", "zone", "shipped", "units", "approved", "charge USD",
         "fill %", 'note, "dock"', "details")
TYPES = ("int64", "string", "string", "date", "int64", "int64", "decimal",
         "int64", "string", "json")


WIDE = (
    "shift id", "depot", "work date", "shift", "dispatch",
    *(f"Bay {bay:02} {metric}" for bay in range(1, 49)
      for metric in ("picks", "packs", "returns", "holds", "damage", "rechecks")),
    "pallets planned", "pallets loaded", "pallets returned",
    "cases planned", "cases loaded", "cases returned", "shift notes",
)


def names(name):
    return WIDE if name == "wide" else NAMES


def columns(name="small"):
    if name == "wide":
        types = {1: "string", 2: "date", 3: "string", 4: "string", 299: "string"}
        return [dict(id=f"c{i}", name=label, type=types.get(i, "int64"), nullable=False, key=i == 0)
                for i, label in enumerate(WIDE)]
    fields = [dict(id=f"c{i}", name=name, type=ty, nullable=i == 8, key=i == 0)
              for i, (name, ty) in enumerate(zip(NAMES, TYPES))]
    fields[6].update(scale=2, unit="USD", additivity="additive")
    fields[7].update(unit="percent", additivity="non_additive")
    return fields


def _csv(row):
    # canon@1 distinguishes an unquoted empty cell from quoted empty text.
    return ",".join('"' + v.replace('"', '""') + '"' if v is not None else ""
                    for v in row) + "\n"


def shifts():
    """One record per depot shift. Paired counts share the same underlying activity."""
    state = SEED
    for i in range(100000):
        state = (1664525 * state + 1013904223) % 2**32
        row = [str(i + 1), ("Alder", "Birch", "Cedar", "Elm")[i % 4],
               (date(2024, 1, 1) + timedelta(days=i // 8)).isoformat(),
               ("day", "night")[i // 4 % 2], "held" if state % 5 == 0 else "released"]
        for _ in range(48):
            state = (1664525 * state + 1013904223) % 2**32
            picks = 12 + (state >> 16) % 86
            holds, damage = (state >> 8) % 6, (state >> 5) % 3
            row.extend(map(str, (picks, picks - holds - damage, (state >> 4) % 8,
                                 holds, damage, (state >> 25) % 7)))
        loaded = sum(map(int, row[6::6]))
        planned = loaded + state % 119
        row.extend(map(str, ((planned + 39) // 40, (loaded + 39) // 40, (state >> 3) % 9,
                             planned, loaded, (state >> 12) % 75)))
        row.append("awaiting release" if row[4] == "held" else "complete")
        yield tuple(row)


def wide_limit():
    """Free reference run only. Pad the last quoted note to the exact byte limit."""
    limit = 32 * 1024**2
    data = bytearray(_csv(WIDE), "utf-8")
    for count, row in enumerate(shifts()):
        encoded = _csv(row).encode()
        if len(data) + len(encoded) > limit:
            data[-2:-2] = b" " * (limit - len(data))
            return bytes(data), count
        data.extend(encoded)
    raise ValueError("wide reference did not reach the byte limit")


def records(name):
    count = SIZES[name]
    if name == "wide":
        from itertools import islice
        yield from islice(shifts(), count)
        return
    state = SEED + count
    exceptions = {count - offset: rank for rank, offset in enumerate((3, 16, 21, 78, 91))}
    first_day, last_day = count - 17, count - 13
    if count >= 5000:
        exceptions = {count * pct // 100 + 7: rank
                      for rank, pct in enumerate((52, 37, 44, 71, 61))}
        first_day, last_day = count * 47 // 100, count * 69 // 100
    for line in range(1, count + 1):
        state = (1664525 * state + 1013904223) % 2**32
        zone = ("east", "west", "south", "north")[state >> 30]
        shipped = date(2024, 2, 19) + timedelta(days=state % 40)
        if line == first_day:
            shipped = date(2024, 2, 1)
        if line == last_day:
            shipped = date(2024, 4, 3)
        units = 1 + state % 37
        approved = max(0, units + (state // 37) % 8 - 2)
        if line in exceptions:
            units, approved = 41 + exceptions[line], 20
        cents = 9007199254740993 if line == 1 else state % 99999
        note = (None, "", 'pier "A",\nlevel 2', " ", "clear")[(state >> 9) % 5]
        detail = {"bay": state % 11, "fragile": state % 3 == 0,
                  "tag": f"pilot-{line:06d}"}
        if line in (2, 14, 21):
            detail["memo"] = "lamp " * (600 + line) + "end"
        lot = state % 2100 if name == "medium" else (line - 1) // 3
        row = (str(line), f"L{lot:05d}", zone, shipped.isoformat(),
               str(units), str(approved), f"{cents // 100}.{cents % 100:02d}",
               str(state % 101), note, json.dumps(detail, sort_keys=True, separators=(",", ":")))
        yield row


def table(name):
    data = bytearray(_csv(names(name)), "utf-8")
    for row in records(name):
        data.extend(_csv(row).encode("utf-8"))
    return bytes(data)


def identity(data):
    return {"artifact_hash": "sha256:" + sha256(data).hexdigest(), "bytes_len": len(data)}
