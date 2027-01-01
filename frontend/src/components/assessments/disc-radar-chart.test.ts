import { createElement } from "react";

import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";

import { DiscRadarChart } from "./disc-radar-chart";

it("plots both profiles and pairs each legend row with its outline and percentages", () => {
  const profiles = [
    { label: "Candidate", vector: { d: 5000, i: 2500, s: 1250, c: 1250 } },
    { label: "Ideal", vector: { d: 1000, i: 2000, s: 3000, c: 4000 } },
  ];
  const html = renderToStaticMarkup(createElement(DiscRadarChart, { profiles }));
  const polygons = html.match(/<polygon [^>]*data-testid="disc-polygon-\d"[^>]*>/g) ?? [];
  expect(polygons).toHaveLength(2);
  expect(polygons[0]).toContain('points="120,70 145,120 120,132.5 107.5,120"');
  expect(polygons[1]).toContain('points="120,110 140,120 120,150 80,120"');
  expect(polygons[1]).toContain("stroke-ember-foreground");
  expect(polygons[1]).toContain('stroke-dasharray="4 3"');
  const rows = html.match(/<tr [^>]*>.*?<\/tr>/g)?.filter((row) => row.includes('scope="row"')) ?? [];
  expect(rows).toHaveLength(2);
  expect(rows[0]).toContain("Candidate");
  expect(rows[0]).toContain("stroke-primary");
  expect(rows[0]).toContain("50.00%");
  expect(rows[1]).toContain("Ideal");
  expect(rows[1]).toContain("stroke-ember-foreground");
  expect(rows[1]).toContain('stroke-dasharray="4 3"');
  expect(rows[1]).toContain("40.00%");
});
