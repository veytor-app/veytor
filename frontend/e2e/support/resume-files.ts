// Synthetic resume files, in the fake AI provider's fixture format: one fact per line, after the
// marker line.

import { crc32 } from "node:zlib";

export const RESUME_MARKER = "VEYTOR-RESUME-FIXTURE 1";

/**
 * A one-page PDF with `lines` as visible text and `hidden` as `#FEFEFE` text on the white page.
 * The lines hold no parenthesis or backslash.
 */
export function pdfResume(lines: string[], hidden?: string): Buffer {
  const show = (line: string, index: number) => `BT /F1 12 Tf 72 ${720 - index * 20} Td (${line}) Tj ET`;
  const content = [...lines.map(show), ...(hidden ? [`0.996 0.996 0.996 rg ${show(hidden, lines.length)}`] : [])].join(
    "\n",
  );
  const objects = [
    "<< /Type /Catalog /Pages 2 0 R >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
    `<< /Length ${content.length} >>\nstream\n${content}\nendstream`,
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
  ];
  let pdf = "%PDF-1.4\n";
  const offsets = objects.map((object, index) => {
    const offset = pdf.length;
    pdf += `${index + 1} 0 obj\n${object}\nendobj\n`;
    return offset;
  });
  const start = pdf.length;
  pdf += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
  pdf += offsets.map((offset) => `${String(offset).padStart(10, "0")} 00000 n \n`).join("");
  pdf += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${start}\n%%EOF\n`;
  return Buffer.from(pdf, "latin1");
}

const WORD = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const RELATIONSHIPS = "http://schemas.openxmlformats.org/package/2006/relationships";
const OFFICE_DOCUMENT = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument";

const DRAWING = "http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing";
const GRAPHICS = "http://schemas.openxmlformats.org/drawingml/2006/main";
const SHAPE = "http://schemas.microsoft.com/office/word/2010/wordprocessingShape";

/** English Metric Units per twip, the unit of a DOCX drawing. */
const EMU = 635;

/**
 * An opaque white rectangle in front of the text, over the first line of the default page: from the
 * top margin, the whole text width, one line high.
 */
function cover(): string {
  const [x, y, width, height] = [1000, 1440, 10_000, 260].map((twips) => twips * EMU);
  return (
    '<w:p><w:r><w:drawing><wp:anchor behindDoc="0" relativeHeight="1">' +
    `<wp:positionH relativeFrom="page"><wp:posOffset>${x}</wp:posOffset></wp:positionH>` +
    `<wp:positionV relativeFrom="page"><wp:posOffset>${y}</wp:posOffset></wp:positionV>` +
    `<wp:extent cx="${width}" cy="${height}"/><wp:wrapNone/><a:graphic><a:graphicData><wps:wsp><wps:spPr>` +
    '<a:solidFill><a:srgbClr val="FFFFFF"/></a:solidFill></wps:spPr><wps:bodyPr/></wps:wsp>' +
    "</a:graphicData></a:graphic></wp:anchor></w:drawing></w:r></w:p>"
  );
}

/**
 * A DOCX with `lines` as visible paragraphs and `hidden` as text nobody sees: white text on the white
 * page after them, or, with `shape`, black text before them under an opaque shape.
 */
export function docxResume(lines: string[], hidden: string, under: "white-text" | "shape" = "white-text"): Buffer {
  const run = (text: string, properties = "") =>
    `<w:p><w:r><w:rPr>${properties}</w:rPr><w:t xml:space="preserve">${text}</w:t></w:r></w:p>`;
  const visible = lines.map((line) => run(line)).join("");
  const body = under === "shape" ? run(hidden) + visible + cover() : visible + run(hidden, '<w:color w:val="FFFFFF"/>');
  return zip({
    "[Content_Types].xml":
      '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">' +
      '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>' +
      '<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>' +
      "</Types>",
    "_rels/.rels": `<Relationships xmlns="${RELATIONSHIPS}"><Relationship Id="rId1" Type="${OFFICE_DOCUMENT}" Target="word/document.xml"/></Relationships>`,
    "word/document.xml": `<w:document xmlns:w="${WORD}" xmlns:wp="${DRAWING}" xmlns:a="${GRAPHICS}" xmlns:wps="${SHAPE}"><w:body>${body}</w:body></w:document>`,
  });
}

/** An uncompressed zip archive. */
function zip(files: Record<string, string>): Buffer {
  const entries: Buffer[] = [];
  const directory: Buffer[] = [];
  let offset = 0;
  for (const [path, content] of Object.entries(files)) {
    const name = Buffer.from(path);
    const data = Buffer.from(content);
    // Version 20, no flags, stored, no time, then the checksum, both sizes, and the name's length.
    const fields = Buffer.alloc(26);
    fields.writeUInt16LE(20, 0);
    fields.writeUInt32LE(crc32(data), 10);
    fields.writeUInt32LE(data.length, 14);
    fields.writeUInt32LE(data.length, 18);
    fields.writeUInt16LE(name.length, 22);
    const local = Buffer.concat([Buffer.from("PK\x03\x04"), fields, name, data]);
    const central = Buffer.alloc(46);
    central.write("PK\x01\x02");
    central.writeUInt16LE(20, 4);
    fields.copy(central, 6);
    central.writeUInt32LE(offset, 42);
    entries.push(local);
    directory.push(central, name);
    offset += local.length;
  }
  const size = directory.reduce((total, part) => total + part.length, 0);
  const end = Buffer.alloc(22);
  end.write("PK\x05\x06");
  const count = Object.keys(files).length;
  end.writeUInt16LE(count, 8);
  end.writeUInt16LE(count, 10);
  end.writeUInt32LE(size, 12);
  end.writeUInt32LE(offset, 16);
  return Buffer.concat([...entries, ...directory, end]);
}
