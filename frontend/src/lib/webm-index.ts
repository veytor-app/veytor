/** A false result keeps the original Blob for upload and calls for the limited-seeking notice. */
export type WebmIndexResult = { indexed: boolean; blob: Blob };

interface Element {
  id: number;
  start: number;
  data: number;
  end: number;
}

const segmentId = 0x18538067;
const infoId = 0x1549a966;
const tracksId = 0x1654ae6b;
const cuesId = 0x1c53bb6b;
const clusterId = 0x1f43b675;
const maxBytes = 64 * 1024 * 1024;

function requireValid(condition: unknown): asserts condition {
  if (!condition) throw new Error("Unsupported WebM recording");
}

// The marker is part of an EBML ID, but excluded from a size or block track number.
function vint(view: DataView, offset: number, keepMarker = false) {
  const first = view.getUint8(offset);
  requireValid(first);
  const width = Math.clz32(first) - 23;
  let value = keepMarker ? first : first & (0xff >> width);
  let unknown = !keepMarker && value === 0xff >> width;
  for (let i = 1; i < width; i++) {
    const byte = view.getUint8(offset + i);
    unknown = unknown && byte === 255;
    value = value * 256 + byte;
  }
  requireValid(unknown || Number.isSafeInteger(value));
  return { width, value, unknown };
}

function readElement(view: DataView, start: number, end: number) {
  const id = vint(view, start, true);
  requireValid(id.width <= 4);
  const size = vint(view, start + id.width);
  const data = start + id.width + size.width;
  const next = size.unknown ? end : data + size.value;
  requireValid(data <= next && next <= end);
  return { id: id.value, start, data, end: next, unknown: size.unknown };
}

function* elements(view: DataView, offset: number, end: number) {
  let start = offset;
  while (start < end) {
    const item = readElement(view, start, end);
    if (item.unknown && item.id === clusterId) {
      // Chromium streams unknown-size clusters. Only inspect element boundaries,
      // since a packet can contain the same bytes as a Cluster ID.
      let cursor = item.data;
      while (cursor < end) {
        const child = readElement(view, cursor, end);
        if (child.id === clusterId || child.id === cuesId) break;
        requireValid(!child.unknown);
        cursor = child.end;
      }
      item.end = cursor;
    } else {
      requireValid(!item.unknown || item.id === segmentId);
    }
    yield item;
    start = item.end;
  }
}

function children(view: DataView, parent: Element) {
  return elements(view, parent.data, parent.end);
}

function uint(view: DataView, element: Element) {
  requireValid(element.end > element.data && element.end - element.data <= 8);
  let value = 0;
  for (let i = element.data; i < element.end; i++) value = value * 256 + view.getUint8(i);
  requireValid(Number.isSafeInteger(value));
  return value;
}

function hasText(view: DataView, element: Element, text: string) {
  return (
    element.end - element.data === text.length &&
    Array.from(text).every((char, i) => view.getUint8(element.data + i) === char.charCodeAt(0))
  );
}

function audioTrack(view: DataView, tracks: Element) {
  let number = 0;
  for (const entry of children(view, tracks)) {
    if (entry.id !== 0xae) continue;
    requireValid(!number);
    let type = 0;
    let opus = false;
    for (const field of children(view, entry)) {
      if (field.id === 0xd7) number = uint(view, field);
      if (field.id === 0x83) type = uint(view, field);
      if (field.id === 0x86) opus = hasText(view, field, "A_OPUS");
    }
    requireValid(number && type === 2 && opus);
  }
  requireValid(number);
  return number;
}

// Opus TOC (RFC 6716 §3). A block timestamp marks the start of its packet.
function packetMs(view: DataView, start: number, end: number) {
  requireValid(start < end);
  const toc = view.getUint8(start);
  const config = toc >> 3;
  const frameMs =
    config < 12
      ? ([10, 20, 40, 60][config % 4] ?? 0)
      : config < 16
        ? ([10, 20][config % 2] ?? 0)
        : 2.5 * 2 ** (config % 4);
  const code = toc & 3;
  requireValid(code !== 3 || start + 1 < end);
  const count = code === 0 ? 1 : code === 3 ? view.getUint8(start + 1) & 63 : 2;
  const duration = frameMs * count;
  requireValid(duration > 0 && duration <= 120);
  return duration;
}

function clusterTime(view: DataView, cluster: Element, track: number, scale: number) {
  let time: number | undefined;
  let end = 0;
  for (const field of children(view, cluster)) {
    if (field.id === 0xe7) {
      requireValid(time === undefined);
      time = uint(view, field);
      continue;
    }
    if (field.id !== 0xa3 && field.id !== 0xa0) continue;
    requireValid(time !== undefined);
    let block = field;
    let duration: number | undefined;
    if (field.id === 0xa0) {
      for (const child of children(view, field)) {
        if (child.id === 0xa1) block = child;
        if (child.id === 0x9b) duration = uint(view, child);
      }
      requireValid(block.id === 0xa1);
    }
    const id = vint(view, block.data);
    const offset = block.data + id.width;
    requireValid(id.value === track && offset + 3 < block.end);
    // MediaRecorder writes one packet per block. Laced packets need separate parsing.
    requireValid(!(view.getUint8(offset + 2) & 6));
    const start = time + view.getInt16(offset);
    requireValid(start >= 0);
    end = Math.max(end, start + (duration ?? (packetMs(view, offset + 3, block.end) * 1e6) / scale));
  }
  requireValid(time !== undefined && end > time);
  return { time, end };
}

function bytes(input: number, minimum = 1): Uint8Array<ArrayBuffer> {
  let value = input;
  let width = minimum;
  while (value >= 256 ** width) width++;
  const result = new Uint8Array(width);
  for (let i = width - 1; i >= 0; i--) {
    result[i] = value % 256;
    value = Math.floor(value / 256);
  }
  return result;
}

function size(length: number) {
  let width = 1;
  while (length >= 2 ** (7 * width) - 1) width++;
  return bytes(length + 2 ** (7 * width), width);
}

function element(id: number, ...parts: BlobPart[]) {
  const payload = new Blob(parts);
  return new Blob([bytes(id), size(payload.size), payload]);
}

function seek(id: number, position: number) {
  return element(0x4dbb, element(0x53ab, bytes(id)), element(0x53ac, bytes(position, 4)));
}

function cue(time: number, track: number, position: number) {
  return element(
    0xbb,
    element(0xb3, bytes(time)),
    element(0xb7, element(0xf7, bytes(track)), element(0xf1, bytes(position, 4))),
  );
}

function rewrite(blob: Blob, view: DataView) {
  const [header, segment, extra] = elements(view, 0, view.byteLength);
  requireValid(header?.id === 0x1a45dfa3 && segment?.id === segmentId && !extra);
  requireValid(Array.from(children(view, header)).some((field) => field.id === 0x4282 && hasText(view, field, "webm")));
  let info: Element | undefined;
  let tracks: Element | undefined;
  const clusters: Element[] = [];
  for (const item of children(view, segment)) {
    if (item.id === infoId) {
      requireValid(!info);
      info = item;
    } else if (item.id === tracksId) {
      requireValid(!tracks);
      tracks = item;
    } else if (item.id === clusterId) {
      clusters.push(item);
    } else {
      // Rebuild stale seek entries and cues. Ignore padding.
      requireValid([0x114d9b74, cuesId, 0xec].includes(item.id));
    }
  }
  requireValid(info && tracks && clusters.length);
  const track = audioTrack(view, tracks);
  const fields: Blob[] = [];
  let scale = 1_000_000;
  for (const field of children(view, info)) {
    if (field.id === 0x2ad7b1) scale = uint(view, field);
    if (field.id !== 0x4489) fields.push(blob.slice(field.start, field.end));
  }
  requireValid(scale > 0);
  let duration = 0;
  let previous = -1;
  const points = clusters.map((cluster) => {
    const { time, end } = clusterTime(view, cluster, track, scale);
    requireValid(time > previous);
    previous = time;
    duration = Math.max(duration, end);
    return time;
  });
  const float = new DataView(new ArrayBuffer(8));
  float.setFloat64(0, duration);
  const metadata = element(infoId, ...fields, element(0x4489, float.buffer));
  const trackBytes = blob.slice(tracks.start, tracks.end);

  // Fixed-width positions keep both tables the same size when their offsets change.
  const seekHead = (start: number) =>
    element(
      0x114d9b74,
      seek(infoId, start),
      seek(tracksId, start + metadata.size),
      seek(cuesId, start + metadata.size + trackBytes.size),
    );
  const head = seekHead(seekHead(0).size);
  const table = (start: number) => {
    let position = start;
    return element(
      cuesId,
      ...clusters.map((cluster, i) => {
        const time = points[i];
        requireValid(time !== undefined);
        const point = cue(time, track, position);
        position += cluster.end - cluster.start;
        return point;
      }),
    );
  };
  const cues = table(head.size + metadata.size + trackBytes.size + table(0).size);
  const payload = new Blob([head, metadata, trackBytes, cues, ...clusters.map((c) => blob.slice(c.start, c.end))]);
  // Keep the eight-byte Segment size field used by Chromium, with a finite length.
  return new Blob([blob.slice(0, header.end), bytes(segmentId), bytes(1), bytes(payload.size, 7), payload], {
    type: "audio/webm",
  });
}

/** Index an official Opus recording. Duration and cue times use the file's TimestampScale. */
export async function indexWebm(blob: Blob): Promise<WebmIndexResult> {
  if (blob.size > maxBytes) return { indexed: false, blob };
  try {
    const indexed = rewrite(blob, new DataView(await blob.arrayBuffer()));
    if (indexed.size <= maxBytes) return { indexed: true, blob: indexed };
  } catch {
    // Unreadable or unsupported input can still be uploaded unchanged.
  }
  return { indexed: false, blob };
}
