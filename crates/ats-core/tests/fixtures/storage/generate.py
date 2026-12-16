#!/usr/bin/env python3
"""Writes the object storage test samples next to this script.

Every sample is built here from scratch (no third-party content) and is as small as its
format allows while still being a valid file:

- sample.pdf   a one-page PDF with a correct cross-reference table;
- sample.docx  a minimal WordprocessingML document;
- sample.png   a 1x1 PNG;
- sample.jpg   an 8x8 grey baseline JPEG;
- sample.ogg   an Ogg stream with an Opus identification page and a comment page;
- sample.xlsx  a minimal SpreadsheetML workbook (must be rejected);
- sample.docm  a macro-enabled Word document with a VBA project part (must be rejected);
- no-document.zip   a ZIP with [Content_Types].xml but no word/document.xml (must be rejected);
- lying.docx   sample.docx whose ZIP headers claim 1.5 GiB of uncompressed data per entry
               (must be classified from the central directory without decompressing).

Run it from anywhere: python3 generate.py. The output is deterministic.
"""

import os
import struct
import zipfile
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))


def write(name, data):
    with open(os.path.join(HERE, name), "wb") as f:
        f.write(data)


def pdf():
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Contents 4 0 R /Resources << >> >>",
    ]
    stream = b"0 0 m 72 72 l S"
    objects.append(b"<< /Length %d >>\nstream\n%s\nendstream" % (len(stream), stream))
    out = bytearray(b"%PDF-1.4\n")
    offsets = []
    for number, body in enumerate(objects, start=1):
        offsets.append(len(out))
        out += b"%d 0 obj\n%s\nendobj\n" % (number, body)
    xref = len(out)
    out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objects) + 1)
    for offset in offsets:
        out += b"%010d 00000 n \n" % offset
    out += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objects) + 1, xref)
    return bytes(out)


def png():
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    header = struct.pack(">IIBBBBB", 1, 1, 8, 0, 0, 0, 0)  # 1x1, 8-bit greyscale
    pixels = zlib.compress(b"\x00\x80", 9)  # filter byte 0, one grey pixel
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", pixels) + chunk(b"IEND", b"")


def jpeg():
    def segment(marker, payload):
        return b"\xff" + bytes([marker]) + struct.pack(">H", len(payload) + 2) + payload

    jfif = segment(0xE0, b"JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00")
    quantization = segment(0xDB, b"\x00" + bytes([1] * 64))
    frame = segment(0xC0, b"\x08" + struct.pack(">HH", 8, 8) + b"\x01" + b"\x01\x11\x00")
    # One code of length 1 in each table: DC category 0, and AC end-of-block.
    counts = bytes([1] + [0] * 15)
    dc_table = segment(0xC4, b"\x00" + counts + b"\x00")
    ac_table = segment(0xC4, b"\x10" + counts + b"\x00")
    scan = segment(0xDA, b"\x01" + b"\x01\x00" + b"\x00\x3f\x00")
    # One 8x8 block: DC difference 0 (code "0"), then end-of-block (code "0"), padded with ones.
    entropy = b"\x3f"
    return b"\xff\xd8" + jfif + quantization + frame + dc_table + ac_table + scan + entropy + b"\xff\xd9"


def ogg_crc(data):
    crc = 0
    for byte in data:
        crc ^= byte << 24
        for _ in range(8):
            crc = ((crc << 1) ^ 0x04C11DB7) if crc & 0x80000000 else (crc << 1)
            crc &= 0xFFFFFFFF
    return crc


def ogg_page(header_type, sequence, payload):
    assert len(payload) < 255
    page = bytearray(b"OggS")
    page += struct.pack("<BBqIIIB", 0, header_type, 0, 0x54A1, sequence, 0, 1)
    page += bytes([len(payload)]) + payload
    struct.pack_into("<I", page, 22, ogg_crc(page))
    return bytes(page)


def ogg():
    head = b"OpusHead" + struct.pack("<BBHIhB", 1, 1, 312, 48000, 0, 0)
    vendor = b"talvoro-fixture"
    tags = b"OpusTags" + struct.pack("<I", len(vendor)) + vendor + struct.pack("<I", 0)
    return ogg_page(0x02, 0, head) + ogg_page(0x04, 1, tags)


CONTENT_TYPES = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
<Default Extension="xml" ContentType="application/xml"/>
{extra}<Override PartName="{main}" ContentType="{main_type}"/>
</Types>"""

RELS = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="{main}"/>
</Relationships>"""

DOCUMENT = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
<w:body><w:p><w:r><w:t>Veytor test document.</w:t></w:r></w:p></w:body>
</w:document>"""

WORKBOOK = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
 xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
<sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets>
</workbook>"""

WORD_MAIN = "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"
WORD_MACRO_MAIN = "application/vnd.ms-word.document.macroEnabled.main+xml"
SHEET_MAIN = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"


def zip_bytes(entries):
    path = os.path.join(HERE, ".tmp.zip")
    with zipfile.ZipFile(path, "w") as archive:
        for name, data in entries:
            info = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            info.create_system = 0
            info.external_attr = 0
            archive.writestr(info, data)
    with open(path, "rb") as f:
        data = f.read()
    os.remove(path)
    return data


def docx():
    return zip_bytes([
        ("[Content_Types].xml", CONTENT_TYPES.format(extra="", main="/word/document.xml", main_type=WORD_MAIN)),
        ("_rels/.rels", RELS.format(main="word/document.xml")),
        ("word/document.xml", DOCUMENT),
    ])


def docm():
    extra = '<Default Extension="bin" ContentType="application/vnd.ms-office.vbaProject"/>\n'
    return zip_bytes([
        ("[Content_Types].xml", CONTENT_TYPES.format(extra=extra, main="/word/document.xml", main_type=WORD_MACRO_MAIN)),
        ("_rels/.rels", RELS.format(main="word/document.xml")),
        ("word/document.xml", DOCUMENT),
        ("word/vbaProject.bin", b"\xd0\xcf\x11\xe0 not a real VBA project"),
    ])


def xlsx():
    return zip_bytes([
        ("[Content_Types].xml", CONTENT_TYPES.format(extra="", main="/xl/workbook.xml", main_type=SHEET_MAIN)),
        ("_rels/.rels", RELS.format(main="xl/workbook.xml")),
        ("xl/workbook.xml", WORKBOOK),
    ])


def no_document_zip():
    return zip_bytes([
        ("[Content_Types].xml", CONTENT_TYPES.format(extra="", main="/word/other.xml", main_type=WORD_MAIN)),
        ("word/other.xml", DOCUMENT),
    ])


def lying_docx():
    """sample.docx with every local and central header claiming 1.5 GiB uncompressed."""
    data = bytearray(docx())
    claim = struct.pack("<I", 3 * 512 * 1024 * 1024)
    position = 0
    while True:
        local = data.find(b"PK\x03\x04", position)
        if local < 0:
            break
        data[local + 22:local + 26] = claim
        position = local + 4
    position = 0
    while True:
        central = data.find(b"PK\x01\x02", position)
        if central < 0:
            break
        data[central + 24:central + 28] = claim
        position = central + 4
    return bytes(data)


if __name__ == "__main__":
    write("sample.pdf", pdf())
    write("sample.png", png())
    write("sample.jpg", jpeg())
    write("sample.ogg", ogg())
    write("sample.docx", docx())
    write("sample.docm", docm())
    write("sample.xlsx", xlsx())
    write("no-document.zip", no_document_zip())
    write("lying.docx", lying_docx())
