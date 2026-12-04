# SPDX-License-Identifier: Apache-2.0
"""Create passive Office files from already-authorized export data."""

from __future__ import annotations

import re
import textwrap
from collections.abc import Iterator
from datetime import datetime
from importlib import import_module
from io import BytesIO
from typing import Any
from unicodedata import east_asian_width
from zipfile import ZipFile

from ._format import OfficeExtraRequired, write_member
from ._reads import Evidence, Table

_XML_CONTROLS = re.compile(r"[\x00-\x08\x0b\x0c\x0e-\x1f\ufffe\uffff]")
_CELL_MAX = 32767


def office_modules() -> tuple[Any, Any, Any]:
    try:
        return import_module("docx"), import_module("openpyxl"), import_module("pptx")
    except ImportError:
        raise OfficeExtraRequired(
            'Office output requires the extra: pip install "munarium-client[office]"'
        ) from None


def _office_text(text: str) -> str:
    return _XML_CONTROLS.sub("\ufffd", text)


def _normalize_zip(buffer: BytesIO, timestamp: datetime) -> bytes:
    """Normalize OOXML member timestamps and openpyxl's save-time core property."""
    out = BytesIO()
    modified = timestamp.isoformat(timespec="seconds").replace("+00:00", "Z").encode()
    with ZipFile(buffer) as source, ZipFile(out, "w") as dest:
        for name in sorted(source.namelist()):
            data = source.read(name)
            if name == "docProps/core.xml":
                data = re.sub(
                    rb"(<dcterms:modified\b[^>]*>)[^<]*(</dcterms:modified>)",
                    rb"\g<1>" + modified + rb"\g<2>",
                    data,
                )
            write_member(dest, name, data)
    return out.getvalue()


def _save(document: Any, timestamp: datetime) -> bytes:
    buffer = BytesIO()
    document.save(buffer)
    return _normalize_zip(buffer, timestamp)


def _word(docx: Any, evidence: Evidence, timestamp: datetime) -> bytes:
    doc = docx.Document()
    doc.core_properties.created = doc.core_properties.modified = timestamp
    doc.add_heading("Evidence report", 0)
    doc.add_paragraph(f"Status: {_office_text(evidence.status)}")
    if evidence.answer is not None:
        doc.add_heading("Answer", level=1)
        doc.add_paragraph(_office_text(evidence.answer))
    doc.add_heading("Citations", level=1)
    if not evidence.citations:
        doc.add_paragraph("The Server returned no cited passages.")
    for citation in evidence.citations:
        doc.add_heading(_office_text(f"[{citation.id}] {citation.path}"), level=2)
        doc.add_paragraph(_office_text(citation.location_text))
        doc.add_paragraph(_office_text(citation.text))
    return _save(doc, timestamp)


def _spreadsheet(
    openpyxl: Any, evidence: Evidence, tables: list[Table], timestamp: datetime
) -> bytes:
    styles = import_module("openpyxl.styles")
    header = styles.Font(bold=True)
    wrap = styles.Alignment(wrap_text=True, vertical="top")

    def write_row(sheet: Any, number: int, row: list[str]) -> None:
        for col, value in enumerate(row, 1):
            value = _office_text(value)
            suffix = " [continued in evidence.json]"
            if len(value) > _CELL_MAX:
                value = value[: _CELL_MAX - len(suffix)] + suffix
            cell = sheet.cell(row=number, column=col)
            cell.value = value
            # Keep headers and values literal when opened or edited in Excel.
            # quotePrefix does not add an apostrophe to the stored value.
            cell.data_type = "s"
            cell.number_format = "@"
            cell.quotePrefix = True
            if number == 1:
                cell.font = header
            cell.alignment = wrap

    book = openpyxl.Workbook()
    book.properties.created = book.properties.modified = timestamp
    citations = book.active
    citations.title = "Citations"
    citations.freeze_panes = "A2"
    write_row(citations, 1, ["Citation", "Source", "Chunk location", "Excerpt"])
    for number, ref in enumerate(evidence.citations, 2):
        write_row(citations, number, [ref.id, ref.path, ref.location_text, ref.text])
    for column, width in zip("ABCD", (14, 42, 38, 80), strict=True):
        citations.column_dimensions[column].width = width
    index = book.create_sheet("Matrix evidence")
    write_row(index, 1, ["Worksheet", "Evidence ID", "Export status", "Sealed result truncated"])
    for column, width in zip("ABCD", (16, 34, 32, 28), strict=True):
        index.column_dimensions[column].width = width
    italics = styles.Font(italic=True)
    column_letter = import_module("openpyxl.utils").get_column_letter
    for number, table in enumerate(tables, 1):
        title = f"Table {number}"
        truncated = table.provenance["completeness"].get("truncated")
        write_row(
            index,
            number + 1,
            [
                title if table.rows is not None else "",
                table.evidence_id,
                table.status,
                str(truncated).lower() if truncated is not None else "unknown",
            ],
        )
        if table.rows is None:
            continue
        sheet = book.create_sheet(title)
        sheet.freeze_panes = "A2"
        write_row(sheet, 1, table.columns)
        for col, name in enumerate(table.columns, 1):
            sheet.column_dimensions[column_letter(col)].width = max(20, min(50, len(name) + 4))
        nullable = [col["nullable"] for col in table.provenance["schema"]["columns"]]
        for row_num, row in enumerate(table.rows, 2):
            displayed = []
            for col, value in enumerate(row):
                if value is None:
                    displayed.append("[null]")
                elif value == "":
                    unknown = table.csv_file is None and nullable[col]
                    displayed.append("[null or empty]" if unknown else "[empty string]")
                else:
                    displayed.append(value)
            write_row(sheet, row_num, displayed)
            for col, value in enumerate(row, 1):
                if value is None or value == "":
                    sheet.cell(row=row_num, column=col).font = italics
    return _save(book, timestamp)


def _slide_chunks(text: str) -> Iterator[str]:
    lines = [
        segment
        for line in _office_text(text).split("\n")
        for segment in (
            textwrap.wrap(
                line,
                width=32 if any(east_asian_width(char) in {"W", "F"} for char in line) else 52,
                replace_whitespace=False,
            )
            or [""]
        )
    ]
    for start in range(0, len(lines), 11):
        yield "\n".join(lines[start : start + 11])


def _preview_text(text: str, width: int) -> str:
    suffix = " [see report.docx]"
    if len(text) <= width:
        return text
    return text[: width - len(suffix)] + suffix


def _slides(pptx: Any, evidence: Evidence, tables: list[Table], timestamp: datetime) -> bytes:
    units = import_module("pptx.util")
    deck = pptx.Presentation()
    deck.core_properties.created = deck.core_properties.modified = timestamp

    def add_slide(title: str, body: str) -> None:
        for page, chunk in enumerate(_slide_chunks(body), 1):
            slide = deck.slides.add_slide(deck.slide_layouts[5])
            slide.shapes.title.text = _office_text(title + (f" ({page})" if page > 1 else ""))
            box = slide.shapes.add_textbox(
                units.Inches(0.65), units.Inches(1.6), units.Inches(8.7), units.Inches(5.4)
            )
            box.text_frame.word_wrap = True
            for number, line in enumerate(chunk.split("\n")):
                paragraph = (
                    box.text_frame.paragraphs[0]
                    if number == 0
                    else (box.text_frame.add_paragraph())
                )
                paragraph.text = line
                paragraph.font.size = units.Pt(18)
                paragraph.space_after = units.Pt(5)

    preview = evidence.citations[:4]
    add_slide(
        "Evidence summary",
        f"Status: {_office_text(evidence.status)}\n"
        f"Citations shown: {len(preview)} of {len(evidence.citations)}\n"
        f"Matrix artifacts: {len(tables)}",
    )
    if evidence.answer:
        add_slide("Answer", _preview_text(evidence.answer, 1200))
    for i, ref in enumerate(preview, 1):
        excerpt = _preview_text(ref.text, 350)
        add_slide(f"Citation {i}", f"[{ref.id}] {ref.path}\n{ref.location_text}\n\n{excerpt}")
    return _save(deck, timestamp)


def render_office(
    modules: tuple[Any, Any, Any],
    evidence: Evidence,
    tables: list[Table],
    timestamp: datetime,
) -> dict[str, bytes]:
    docx, openpyxl, pptx = modules
    return {
        "report.docx": _word(docx, evidence, timestamp),
        "tables.xlsx": _spreadsheet(openpyxl, evidence, tables, timestamp),
        "summary.pptx": _slides(pptx, evidence, tables, timestamp),
    }
