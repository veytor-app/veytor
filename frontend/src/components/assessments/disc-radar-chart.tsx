import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import type { DiscVector } from "@/lib/disc";

export const axes = ["d", "i", "s", "c"] as const;
const directions = [
  [0, -1],
  [1, 0],
  [0, 1],
  [-1, 0],
] as const;
const tones = ["stroke-primary fill-primary/10", "stroke-ember-foreground fill-ember/10"];

function vertex(index: number, share: number) {
  const [x, y] = directions[index] ?? [0, 0];
  return [(12000 + x * share) / 100, (12000 + y * share) / 100];
}

export function DiscRadarChart({ profiles }: { profiles: readonly { label: string; vector: DiscVector }[] }) {
  return (
    <figure className="grid items-center gap-4 sm:grid-cols-2" data-testid="disc-radar">
      <svg viewBox="0 0 240 240" className="w-full max-w-xs justify-self-center" aria-hidden="true">
        {[2500, 5000, 7500, 10000].map((share) => (
          <polygon
            key={share}
            className="stroke-border fill-none"
            points={axes.map((_, index) => vertex(index, share).join(",")).join(" ")}
          />
        ))}
        {axes.map((axis, index) => {
          const [x, y] = vertex(index, 10000);
          const [labelX, labelY] = vertex(index, 11200);
          return (
            <g key={axis}>
              <line x1={120} y1={120} x2={x} y2={y} className="stroke-muted-foreground" />
              <text x={labelX} y={labelY} textAnchor="middle" dominantBaseline="middle" className="fill-foreground">
                {axis.toUpperCase()}
              </text>
            </g>
          );
        })}
        {profiles.map(({ label, vector }, index) => (
          <polygon
            key={label}
            data-testid={`disc-polygon-${index}`}
            data-d={vector.d}
            data-i={vector.i}
            data-s={vector.s}
            data-c={vector.c}
            className={tones[index % tones.length]}
            strokeWidth={2}
            strokeDasharray={index ? `${index * 4} 3` : undefined}
            points={axes.map((axis, position) => vertex(position, vector[axis]).join(",")).join(" ")}
          />
        ))}
      </svg>
      <Table>
        <TableHeader>
          <TableRow>
            <TableHead />
            {axes.map((axis) => (
              <TableHead key={axis}>{axis.toUpperCase()}</TableHead>
            ))}
          </TableRow>
        </TableHeader>
        <TableBody>
          {profiles.map(({ label, vector }, index) => (
            <TableRow key={label}>
              <th scope="row" className="text-left font-medium">
                <svg viewBox="0 0 24 8" className="mr-2 inline-block w-6" aria-hidden="true">
                  <line
                    x1={0}
                    y1={4}
                    x2={24}
                    y2={4}
                    className={tones[index % tones.length]}
                    strokeWidth={2}
                    strokeDasharray={index ? `${index * 4} 3` : undefined}
                  />
                </svg>
                {label}
              </th>
              {axes.map((axis) => (
                <TableCell key={axis} className="tabular-nums" data-testid={`disc-value-${index}-${axis}`}>
                  {(vector[axis] / 100).toFixed(2)}%
                </TableCell>
              ))}
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </figure>
  );
}
