import { expect, test } from "vitest";

import { jsonLd } from "./json-ld";

test("no value can close the script element, and every value parses back", () => {
  const value = { title: "</SCRIPT><!-- & \u2028 \u2029 -->", pay: ["<", ">"] };
  const written = jsonLd(value);
  expect(written).not.toMatch(/[<>&\u2028\u2029]/);
  expect(JSON.parse(written)).toEqual(value);
});
