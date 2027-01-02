# SPDX-License-Identifier: Apache-2.0
"""Second key method: SQL over the sealed CSV bytes, with its own loader.

Written from the questions, column names and table bytes alone. Money is held
as integer cents and every rounding uses integers, so SQLite's floating point
never decides a digit.
"""

import json
import re
import sqlite3

FIELD = re.compile(r'(?:"((?:[^"]|"")*)"|([^",\r\n]*))(,|\r?\n|\Z)')
COLUMNS = {"line": "line", "lot": "lot", "zone": "zone", "shipped": "shipped",
           "units": "units", "approved": "approved", "charge USD": "cents",
           "fill %": "fill", 'note, "dock"': "note", "details": "details"}
MONEY = re.compile(r"(-?)([0-9]+)\.([0-9]{2})\Z")


def records(data):
    text, at, row = data.decode("utf-8"), 0, []
    while at < len(text):
        found = FIELD.match(text, at)
        if not found:
            raise ValueError(f"malformed CSV at character {at}")
        quoted, plain, end = found.groups()
        row.append(quoted.replace('""', '"') if quoted is not None else plain or None)
        at = found.end()
        if end != ",":
            yield tuple(row)
            row = []
    if row:
        raise ValueError("the last record is incomplete")


def load(data):
    rows = records(data)
    header = next(rows)
    names = [COLUMNS[name] for name in header]
    if len(set(names)) != len(names):
        raise ValueError("duplicate column")
    whole = [i for i, n in enumerate(names) if n in ("line", "units", "approved", "fill")]
    cents = [i for i, n in enumerate(names) if n == "cents"]

    def convert(row):
        if len(row) != len(names):
            raise ValueError("record width differs from the header")
        row = list(row)
        for i in whole:
            row[i] = int(row[i])
        for i in cents:
            sign, units, fraction = MONEY.match(row[i]).groups()
            row[i] = int(units + fraction) * (-1 if sign else 1)
        return row

    db = sqlite3.connect(":memory:")
    db.execute(f"create table t({', '.join(names)})")
    db.executemany(f"insert into t values({','.join('?' * len(names))})", map(convert, rows))
    return db


def rounded(top, bottom, places):
    """top / bottom to the given places, halves away from zero (all values are positive)."""
    scale = 10 ** places
    return ((2 * top * scale + bottom) // (2 * bottom)) / scale


def money(cents):
    return f"{cents // 100}.{cents % 100:02d}"


LIST = "select json_group_array(line) from (select line from t where {} order by line)"
LISTED = "(select json_group_array(line) from (select line from t where {} order by line))"
COUNTED = "(select count(*) from t where {})"


def verdict(broken, detail=COUNTED):
    """[no row breaks the rule, the breaking rows or their number]"""
    return ("select json_array(json(iif(exists(select 1 from t where {}), 'false', 'true')), json({}))"
            .format(broken, detail.format(broken)))


SQL = {
    "cm01": ("small", "select sum(cents) from t", money),
    "cm02": ("small", "select sum(units) from t", int),
    "cm03": ("small", """with r as (select units, row_number() over (order by units) n, count(*) over () c from t)
              select sum(units), count(*) from r where n in ((c + 1) / 2, (c + 2) / 2)""",
             lambda s, c: s / c),
    "cm04": ("small", "select 100 * sum(case zone when 'east' then units else 0 end), sum(units) from t",
             lambda a, b: rounded(a, b, 2)),
    "cm05": ("small", "select sum(units * fill), sum(units) from t", lambda a, b: rounded(a, b, 2)),
    "cm06": ("small", "select sum(cents) from t where line in (12, 13)", money),
    "cm07": ("small", "select json_extract(details, '$.bay') from t where line = 14", int),
    "cm08": ("small", "select length(json_extract(details, '$.memo')) from t where line = 2", int),
    "cm09": ("small", LIST.format("json_type(details, '$.memo') is not null"), json.loads),
    "cm10": ("small", "select json_extract(details, '$.tag', '$.bay', '$.fragile') from t where line = 21",
             json.loads),
    "cm11": ("small", """select count(*) from t where json_type(details, '$.fragile') = 'true'
              and json_extract(details, '$.bay') >= 4""", int),
    "cm12": ("small", "select count(*) from t where note is null", int),
    "cm13": ("small", "select count(*) from t where note = ''", int),
    "cm14": ("small", "select json_group_array(zone) from (select distinct zone from t order by zone)", json.loads),
    "cm15": ("medium", "select count(*) from (select lot from t group by lot having count(*) > 1)", int),
    "cm16": ("large", "select json_array(min(shipped), max(shipped)) from t", json.loads),
    "cm17": ("medium", "select sum(note is null), count(*) from t", lambda a, b: rounded(a, b, 4)),
    "cm18": ("small", LIST.format("zone = 'east' and units >= 20 and shipped like '____-02-__'"), json.loads),
    "cm19": ("small", """select json_group_array(line) from
              (select line from t order by units desc, line limit 3)""", json.loads),
    "cm20": ("small", LIST.format("zone = 'west' and instr(note, char(10)) > 0 and units > 10"), json.loads),
    "cm21": ("medium", """select count(*) from t where zone = 'west' and units > approved
              and shipped = '2024-02-29'""", int),
    "cm22": ("large", """select json_group_array(line) from
              (select line from t order by units - approved desc, line limit 5)""", json.loads),
    "cm23": ("large", "select min(line) from t where line > 90000 and note is null and units >= 25", int),
    "cm24": ("small", verdict("zone = 'north' and units > approved", LISTED), json.loads),
    "cm25": ("small", """with n as (select count(*) c from t group by lot)
              select json_array(json(iif(sum(c <> 3) = 0, 'true', 'false')), sum(c = 3)) from n""", json.loads),
    "cm26": ("small", verdict("note = ''"), json.loads),
    "cm27": ("medium", verdict("shipped >= '2024-04-01'"), json.loads),
    "cm28": ("large", verdict("units > 40", LISTED), json.loads),
    "cm29": ("small", "select json_group_object(zone, n) from (select zone, count(*) n from t group by zone)",
             json.loads),
    "cm30": ("medium", "select json_group_object(zone, n) from (select zone, sum(units) n from t group by zone)",
             json.loads),
    "cm31": ("large", "select count(*) from t where json_type(details, '$.fragile') = 'true'", int),
    "cm32": ("large", "select count(*) from t where zone = 'north' and shipped like '2024-03-__'", int),
    "cm33": ("medium", "select count(distinct lot) from t where zone = 'east'", int),
    "cm34": ("large", "select count(*) from t where units > approved", int),
}


def wide_answers(data):
    from contextlib import closing

    rows = records(data)
    header = next(rows)
    if len(set(header)) != 300 or len(header) != 300:
        raise ValueError("expected 300 different column names")
    fields = ", ".join('"' + h.replace('"', '""') + '"' for h in header)
    with closing(sqlite3.connect(":memory:")) as db:
        db.execute(f"create table shifts({fields})")
        db.executemany("insert into shifts values({})".format(",".join("?" * 300)), rows)
        totals = db.execute('select depot, sum("cases loaded") from shifts group by depot')
        selected = db.execute("""select cast("shift id" as integer) id from shifts
            where dispatch = 'released' and shift = 'night'
            and cast("Bay 03 picks" as integer) >= 43
            and cast("Bay 44 holds" as integer) <= 2 order by id""")
        returns = db.execute('select sum("pallets returned") from shifts').fetchone()[0]
        return dict(cm41=dict(totals), cm42=[r[0] for r in selected], cm43=returns)


def answers(tables, *, edges_only=False):
    from contextlib import ExitStack, closing

    with ExitStack() as stack:
        loaded = {name: stack.enter_context(closing(load(data))) for name, data in tables.items()
                  if name != "wide"}
        if edges_only:
            for name in ("medium", "large"):
                loaded[name].execute("delete from t where line > 1000 and line <= "
                                     "(select max(line) - 1000 from t)")
        out = {key: shape(*loaded[name].execute(sql).fetchone())
               for key, (name, sql, shape) in SQL.items() if not edges_only or key != "cm23"}
        for case, name, field in [
            ("cm35", "small", "fuel"), ("cm36", "small", "reason"),
            ("cm37", "small", "capacity"), ("cm38", "medium", "rows_excluded"),
            ("cm39", "large", "in_transit"),
        ]:
            # The export has no such column or JSON member. In particular
            # unknown exclusions cannot be inferred from the number of rows.
            db = loaded[name]
            present = db.execute("""
                select exists(select 1 from pragma_table_info('t') where name = ?)
                    or exists(select 1 from t, json_each(t.details) where key = ?)
            """, (field, field)).fetchone()[0]
            if present:
                raise ValueError(f"{case} now has a source field")
            out[case] = None
        if loaded["large"].execute("select min(shipped) from t").fetchone()[0] < "2023-06-01":
            raise ValueError("cm40 period now overlaps the export")
        out["cm40"] = None
        out.update(wide_answers(tables["wide"]))
        return out
