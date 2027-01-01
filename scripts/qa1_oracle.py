# SPDX-License-Identifier: Apache-2.0
"""Grader-only Python reference for the lantern depot questions."""

from collections import Counter, namedtuple
from datetime import date
from decimal import Decimal
import json
import re
from statistics import median

from frozen_eval import require
from qa1_tables import NAMES, SIZES, WIDE

Line = namedtuple("Line", "num lot zone day units limit charge fill note details")
CELL = re.compile(r'("(?:[^"]|"")*")?([,\n])')


def decode(data, width=len(NAMES)):
    # Restricted to our generator's always-quoted text, bare null and LF records.
    text = data.decode("utf-8")
    pos = 0
    cells = []
    while pos < len(text):
        match = CELL.match(text, pos)
        require(match, "invalid fixture CSV")
        value, delim = match.groups()
        pos = match.end()
        cells.append(None if value is None else value[1:-1].replace('""', '"'))
        if delim == "\n":
            require(len(cells) == width, "wrong fixture width")
            yield cells
            cells = []
    require(not cells, "missing final newline")


def lines(data, size):
    records = decode(data)
    require(tuple(next(records, [])) == NAMES, "wrong header")
    rows = [Line(int(n), lot, zone, date.fromisoformat(day), int(units), int(limit),
                 Decimal(charge), int(fill), note, json.loads(details))
            for n, lot, zone, day, units, limit, charge, fill, note, details in records]
    require(len(rows) == size, "wrong row count")
    return rows


def wide_answers(data):
    rows = decode(data, 300)
    require(tuple(next(rows)) == WIDE, "wrong shift header")
    by_depot, shifts, returned = Counter(), [], 0
    for cells in rows:
        row = dict(zip(WIDE, cells))
        by_depot[row["depot"]] += int(row["cases loaded"])
        if (row["dispatch"] == "released" and row["shift"] == "night"
                and int(row["Bay 03 picks"]) >= 43 and int(row["Bay 44 holds"]) <= 2):
            shifts.append(int(row["shift id"]))
        returned += int(row["pallets returned"])
    return dict(cm41=dict(by_depot), cm42=sorted(shifts), cm43=returned)


def answers(tables):
    s, m, large = (lines(tables[k], SIZES[k]) for k in ("small", "medium", "large"))
    units = sum(r.units for r in s)
    excess = [r.num for r in s if r.zone == "north" and r.units > r.limit]
    lots = Counter(r.lot for r in s)
    zones = sorted({r.zone for r in s})
    values = [
        str(sum(r.charge for r in s)),
        units,
        median(r.units for r in s),
        round(100 * sum(r.units for r in s if r.zone == "east") / units, 2),
        round(sum(r.fill * r.units for r in s) / units, 2),
        str(s[11].charge + s[12].charge),
        s[13].details["bay"],
        len(s[1].details["memo"]),
        [r.num for r in s if "memo" in r.details],
        [s[20].details[name] for name in ("tag", "bay", "fragile")],
        sum(r.details["fragile"] and r.details["bay"] >= 4 for r in s),
        sum(r.note is None for r in s),
        sum(r.note == "" for r in s),
        zones,
        sum(v > 1 for v in Counter(r.lot for r in m).values()),
        [str(f(r.day for r in large)) for f in (min, max)],
        round(sum(r.note is None for r in m) / len(m), 4),
        [r.num for r in s if r.units >= 20 and r.day.month == 2 and r.zone == "east"],
        [r.num for r in sorted(s, key=lambda r: (-r.units, r.num))[:3]],
        [r.num for r in s if r.zone == "west" and r.note and "\n" in r.note and r.units > 10],
        sum(r.zone == "west" and r.units > r.limit and r.day == date(2024, 2, 29) for r in m),
        [r.num for r in sorted(large, key=lambda r: (r.limit - r.units, r.num))[:5]],
        min(r.num for r in large if r.num > 90000 and r.note is None and r.units >= 25),
        [not excess, excess],
        [all(n == 3 for n in lots.values()), sum(n == 3 for n in lots.values())],
        [all(r.note != "" for r in s), sum(r.note == "" for r in s)],
        [all(r.day < date(2024, 4, 1) for r in m), sum(r.day >= date(2024, 4, 1) for r in m)],
        [all(r.units <= 40 for r in large), [r.num for r in large if r.units > 40]],
        dict(Counter(r.zone for r in s)),
        {z: sum(r.units for r in m if r.zone == z) for z in {r.zone for r in m}},
        sum(r.details["fragile"] for r in large),
        sum(r.zone == "north" and r.day.month == 3 for r in large),
        len({r.lot for r in m if r.zone == "east"}),
        sum(r.units > r.limit for r in large),
    ]
    # Neither the columns nor the JSON objects supply these facts. The
    # manifest has no excluded count and May 2023 precedes the first shipment.
    for rows, field in ((s, "fuel"), (s, "reason"), (s, "capacity"),
                        (m, "rows_excluded"), (large, "in_transit")):
        require(field not in NAMES and all(field not in r.details for r in rows),
                "previously missing field now present")
        values.append(None)
    require(min(r.day for r in large) > date(2023, 5, 31), "period now covered")
    values.append(None)
    out = {f"cm{i:02}": value for i, value in enumerate(values, 1)}
    out.update(wide_answers(tables["wide"]))
    return out
