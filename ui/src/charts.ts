import { esc } from "./dom";

/** Tiny SVG chart renderer — no dependencies. */

export interface Point {
  label: string;
  value: number;
}

export function barChart(points: Point[], opts: { height?: number; unit?: string } = {}): string {
  const h = opts.height ?? 120;
  if (!points.length) {
    return `<div class="chart-empty muted">no data yet</div>`;
  }
  const max = Math.max(...points.map(p => p.value), 0.0001);
  const n = points.length;
  const gap = n > 1 ? 2 : 0;
  const width = 100 / n;
  let bars = "";
  let labels = "";
  points.forEach((p, i) => {
    const bh = Math.max(2, (p.value / max) * (h - 24));
    const x = i * width;
    const title = esc(`${p.label}: ${opts.unit === "$" ? "$" + p.value.toFixed(4) : p.value}`);
    bars += `<rect x="${(x * 100 / 100) + gap / 2}%" y="${h - 18 - bh}" width="${width - gap}%" height="${bh}" rx="2" class="bar"><title>${title}</title></rect>`;
    if (n <= 12 || i % Math.ceil(n / 10) === 0) {
      labels += `<text x="${x + width / 2}%" y="${h - 4}" text-anchor="middle" class="axis">${esc(p.label)}</text>`;
    }
  });
  return `<svg viewBox="0 0 100 ${h}" preserveAspectRatio="none" class="chart">
    <line x1="0" y1="${h - 18}" x2="100" y2="${h - 18}" class="axis-line"/>
    ${bars}${labels}
  </svg>`;
}

export function sparkline(values: number[], w = 240, h = 48): string {
  if (values.length < 2) return "";
  const min = Math.min(...values);
  const max = Math.max(...values);
  const range = max - min || 1;
  const pts = values
    .map((v, i) => `${(i / (values.length - 1)) * w},${h - ((v - min) / range) * (h - 4) - 2}`)
    .join(" ");
  return `<svg viewBox="0 0 ${w} ${h}" class="spark"><polyline points="${pts}" fill="none"/></svg>`;
}
