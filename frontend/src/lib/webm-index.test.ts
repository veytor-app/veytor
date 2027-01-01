import { expect, it, vi } from "vitest";

import { indexWebm } from "./webm-index";

// Unknown-size segment, 1 ms ticks, Opus track 2. Each final packet is 20 ms.
const header = "1a45dfa3874282847765626d1853806701ffffffffffffff";
const info = "1549a966872ad7b1830f4240";
const tracks = "1654ae6b90ae8ed781028381028686415f4f505553";
const first = "1f43b6758ce78100a38782000080f8fffe";
const second = "1f43b6758de78203e8a38782000a80f8fffe";
const recording = new Blob([Buffer.from(header + info + tracks + first + second, "hex")], { type: "audio/webm" });

it("writes duration and segment-relative cues before unchanged clusters", async () => {
  const result = await indexWebm(recording);
  expect(result.indexed).toBe(true);
  const output = Buffer.from(await result.blob.arrayBuffer());
  const segment = output.indexOf(Buffer.from("18538067", "hex"));
  const start = segment + 12;
  const cluster = output.indexOf(Buffer.from(first, "hex"));
  expect(output.subarray(cluster).toString("hex")).toBe(first + second);
  const duration = output.indexOf(Buffer.from("448988", "hex"));
  expect(output.readDoubleBE(duration + 3)).toBe(1030);
  const cues = output.lastIndexOf(Buffer.from("1c53bb6b", "hex"));
  expect(cues).toBeGreaterThan(duration);
  expect(cues).toBeLessThan(cluster);
  const index = output.subarray(cues, cluster);
  const positions = [...index.toString("hex").matchAll(/b3(81|82)(00|03e8)b789f78102f184([0-9a-f]{8})/g)];
  expect(positions.map((m) => [parseInt(m[2] ?? "", 16), parseInt(m[3] ?? "", 16)])).toEqual([
    [0, cluster - start],
    [1000, cluster - start + 17],
  ]);
});

it.each([
  "",
  "bad",
  header + info + tracks,
  header + info + tracks + first + second.slice(0, -2),
  header + info + tracks.replace("838102", "838101") + first,
])("keeps the original on invalid input %s", async (hex) => {
  const blob = new Blob([Buffer.from(hex, "hex")]);
  expect(await indexWebm(blob)).toEqual({ indexed: false, blob });
});

it("keeps the original if reading fails", async () => {
  const blob = recording.slice();
  vi.spyOn(blob, "arrayBuffer").mockRejectedValue(new Error("Unreadable"));
  const result = await indexWebm(blob);
  expect(result.indexed).toBe(false);
  expect(result.blob).toBe(blob);
});

it("indexes Chromium's unknown-size clusters without splitting packet bytes", async () => {
  const live = "1f43b67501ffffffffffffff";
  const packet = `${live}e78100a38b82000080f81f43b675fffe`;
  const tail = live + second.slice(10);
  const blob = new Blob([Buffer.from(header + info + tracks + packet + tail, "hex")]);
  const result = await indexWebm(blob);
  expect(result.indexed).toBe(true);
  const output = Buffer.from(await result.blob.arrayBuffer());
  expect(output.toString("hex").endsWith(packet + tail)).toBe(true);
  expect(output.readDoubleBE(output.indexOf(Buffer.from("448988", "hex")) + 3)).toBe(1030);
});
