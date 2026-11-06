// The Border: the brain as a terrain. Each agent is a peak (its memories raise it), the
// projects sit on the ridges between the agents that wrote about them, and each memory is a
// point on its author's slope, higher the more important it is. Where one agent's ground meets
// another's runs a border. Pure math (no DOM, tested in Node); borderDraw.ts draws it.

import { isMemory, type GraphData } from './graph';

const GOLDEN = 2.399963229728653;
/** Below this share of the tallest peak the ground belongs to no one (the sea). */
const SEA = 0.035;

/** FNV-1a, the same hash agentColor uses: stable angles and jitter per id. */
export function hash32(s: string): number {
	let h = 0x811c9dc5;
	for (let i = 0; i < s.length; i++) {
		h ^= s.charCodeAt(i);
		h = Math.imul(h, 0x01000193);
	}
	return h >>> 0;
}

/** A number in [0, 1) from an id (and a salt, for a second independent one). */
const unit = (s: string) => hash32(s) / 4294967296;

/** What `/api/agents` says about an agent (the fields The Border uses). */
export interface AgentRow {
	id: string;
	model: string | null;
	memories: number;
	sessions_open: number;
}

export interface Peak {
	id: string;
	slot: number;
	x: number;
	y: number;
	/** Memories it wrote: `/api/agents`' count, or what the sample shows for an unregistered author. */
	memories: number;
	/** The count is a floor: an unregistered author in a cut sample. */
	atLeast: boolean;
	/** Its memories among the points drawn. */
	sampled: number;
	tag: 'human' | 'key' | null;
	registered: boolean;
	model: string | null;
	/** Projects it wrote about. */
	projects: number;
	/** Summit height (0: no memories, drawn as a marker) and spread. */
	amp: number;
	sigma: number;
}

export interface Pin {
	id: string;
	label: string;
	x: number;
	y: number;
	/** Memories about it among the points, and who wrote them, most first. */
	count: number;
	owners: string[];
	/** Only one agent wrote about it: it sits on that agent's slope, not on a ridge. */
	spur: boolean;
}

export interface Point {
	id: string;
	peak: number;
	pin: string | null;
	x: number;
	y: number;
	z: number;
	importance: number;
	kind: string;
	label: string;
}

/** The square sampling grid: value `k` of a field is at (x0 + (k % n) * step, y0 + ⌊k / n⌋ * step). */
export interface Grid {
	n: number;
	x0: number;
	y0: number;
	step: number;
}

export interface Level {
	z: number;
	/** Segments x1 y1 x2 y2 …, and the territory (peak index, -1 for the sea) each lies in. */
	segs: Float32Array;
	own: Int16Array;
}

export interface Terrain {
	peaks: Peak[];
	pins: Pin[];
	points: Point[];
	grid: Grid;
	h: Float32Array;
	owner: Int16Array;
	max: number;
	levels: Level[];
	/** Borders between territories, draped on the ground: x y z x y z … per polyline. */
	borders: Float32Array[];
	slots: Record<string, number>;
	/** Memories in the sample with no author, and how many memories the brain has in all. */
	orphans: number;
	total: number;
	truncated: boolean;
}

// ─── Places ────────────────────────────────────────────────────────────────────────────────

/**
 * A slot for each id: the ones in `prev` keep theirs, new ones take the lowest free slot (in id
 * order), so a peak never moves when another agent arrives or leaves.
 */
export function assignSlots(prev: Record<string, number>, ids: string[]): Record<string, number> {
	const sorted = [...new Set(ids)].sort();
	const out: Record<string, number> = {};
	const used = new Set<number>();
	for (const id of sorted) {
		const s = prev[id];
		if (Number.isInteger(s) && s >= 0 && !used.has(s)) {
			out[id] = s;
			used.add(s);
		}
	}
	let next = 0;
	for (const id of sorted) {
		if (out[id] !== undefined) continue;
		while (used.has(next)) next++;
		out[id] = next;
		used.add(next);
	}
	return out;
}

/** A slot's place on a sunflower spiral: slot 0 in the middle, about one unit between peaks. */
export function slotXY(slot: number): [number, number] {
	const r = Math.sqrt(slot);
	return [r * Math.cos(slot * GOLDEN), r * Math.sin(slot * GOLDEN)];
}

/** Memories per project per author, from the sample's `about` edges. */
export function contributions(g: GraphData): Map<string, Map<string, number>> {
	const author = new Map<string, string>();
	for (const n of g.nodes) if (isMemory(n.id) && n.agent) author.set(n.id, n.agent);
	const projects = new Set(g.nodes.filter((n) => !isMemory(n.id) && n.kind === 'project').map((n) => n.id));
	const out = new Map<string, Map<string, number>>();
	for (const e of g.edges) {
		const a = author.get(e.src);
		if (!a || a === 'atoma' || !projects.has(e.dst)) continue;
		const m = out.get(e.dst) ?? new Map<string, number>();
		m.set(a, (m.get(a) ?? 0) + 1);
		out.set(e.dst, m);
	}
	return out;
}

/** The peaks: every agent the daemon knows and every author in the sample, but the daemon itself. */
export function peaksFrom(agents: AgentRow[], g: GraphData, slots: Record<string, number>, contrib = contributions(g)): Peak[] {
	const sampled = new Map<string, number>();
	for (const n of g.nodes) if (isMemory(n.id) && n.agent) sampled.set(n.agent, (sampled.get(n.agent) ?? 0) + 1);
	const rows = new Map(agents.map((a) => [a.id, a]));
	const ids = [...new Set([...rows.keys(), ...sampled.keys()])].filter((id) => id && id !== 'atoma');
	const projects = new Map<string, number>();
	for (const m of contrib.values()) for (const a of m.keys()) projects.set(a, (projects.get(a) ?? 0) + 1);
	const peaks = ids.map((id): Peak => {
		const row = rows.get(id);
		const seen = sampled.get(id) ?? 0;
		const [x, y] = slotXY(slots[id] ?? 0);
		return {
			id,
			slot: slots[id] ?? 0,
			x,
			y,
			memories: Math.max(row?.memories ?? 0, seen),
			atLeast: !row && !!g.truncated,
			sampled: seen,
			tag: id === 'human' ? 'human' : id.startsWith('key-') ? 'key' : null,
			registered: !!row,
			model: row?.model ?? null,
			projects: projects.get(id) ?? 0,
			amp: 0,
			sigma: 0
		};
	});
	peaks.sort((a, b) => a.slot - b.slot);
	shape(peaks);
	return peaks;
}

/**
 * Heights and spreads: the tallest peak is 1 and every peak with memories stands at least 0.22
 * (two contour rings beside a giant); a peak spreads with the projects it wrote about but stays
 * within 0.45 of the way to its nearest neighbour, so territories never swallow each other.
 */
function shape(peaks: Peak[]): void {
	const most = Math.max(1, ...peaks.map((p) => p.memories));
	for (const p of peaks) {
		let nn = 2.2;
		for (const q of peaks) if (q !== p) nn = Math.min(nn, Math.hypot(p.x - q.x, p.y - q.y));
		p.amp = p.memories > 0 ? 0.22 + (0.78 * Math.log1p(p.memories)) / Math.log1p(most) : 0;
		p.sigma = Math.max(0.16, Math.min(0.3 + 0.035 * Math.sqrt(p.projects), 0.45 * nn));
	}
}

/**
 * Where each project sits: between the agents that wrote about it (weighted by how much each
 * wrote), or, with one writer, on that writer's slope in a direction of its own.
 */
export function placePins(peaks: Peak[], contrib: Map<string, Map<string, number>>, labels: Map<string, string>, max = 60): Pin[] {
	const at = new Map(peaks.map((p) => [p.id, p]));
	const pins: Pin[] = [];
	for (const [id, by] of contrib) {
		const owners = [...by.entries()].filter(([a]) => at.has(a)).sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
		if (!owners.length) continue;
		const count = owners.reduce((s, [, n]) => s + n, 0);
		let x = 0;
		let y = 0;
		if (owners.length === 1) {
			const p = at.get(owners[0][0])!;
			const a = unit(id) * Math.PI * 2;
			x = p.x + Math.cos(a) * p.sigma * 0.85;
			y = p.y + Math.sin(a) * p.sigma * 0.85;
		} else {
			for (const [a, n] of owners) {
				x += (at.get(a)!.x * n) / count;
				y += (at.get(a)!.y * n) / count;
			}
		}
		pins.push({ id, label: labels.get(id) ?? id, x, y, count, owners: owners.map(([a]) => a), spur: owners.length === 1 });
	}
	return pins.sort((a, b) => b.count - a.count || a.id.localeCompare(b.id)).slice(0, max);
}

// ─── The ground ────────────────────────────────────────────────────────────────────────────

/** A grid of `n` × `n` that holds every peak with three spreads of room around it. */
export function gridFor(peaks: Peak[], n: number): Grid {
	let r = 1.2;
	for (const p of peaks) r = Math.max(r, Math.hypot(p.x, p.y) + 3 * Math.max(p.sigma, 0.2));
	return { n, x0: -r, y0: -r, step: (2 * r) / (n - 1) };
}

/**
 * The height of the ground, who owns each spot (the peak that raises it most, or -1 for the
 * sea) and by how much (its height over the runner-up's, for drawing borders).
 */
export function heightfield(peaks: Peak[], pins: Pin[], grid: Grid): { h: Float32Array; owner: Int16Array; lead: Float32Array; max: number } {
	const { n, x0, y0, step } = grid;
	const h = new Float32Array(n * n);
	const owner = new Int16Array(n * n).fill(-1);
	const lead = new Float32Array(n * n);
	const tall = Math.max(0.0001, ...peaks.map((p) => p.amp));
	const most = Math.max(1, ...pins.map((p) => p.count));
	const bumps = pins.map((p) => ({ x: p.x, y: p.y, amp: tall * (0.05 + (0.07 * Math.log1p(p.count)) / Math.log1p(most)), s2: 2 * 0.13 * 0.13 }));
	const hills = peaks.map((p, i) => ({ i, x: p.x, y: p.y, amp: p.amp, s2: 2 * p.sigma * p.sigma, reach: 16 * p.sigma * p.sigma })).filter((p) => p.amp > 0);
	let max = 0;
	for (let j = 0; j < n; j++) {
		const y = y0 + j * step;
		for (let i = 0; i < n; i++) {
			const x = x0 + i * step;
			let sum = 0;
			let best = 0;
			let second = 0;
			let who = -1;
			for (const p of hills) {
				const d2 = (x - p.x) ** 2 + (y - p.y) ** 2;
				if (d2 > p.reach) continue;
				const c = p.amp * Math.exp(-d2 / p.s2);
				sum += c;
				if (c > best) {
					second = best;
					best = c;
					who = p.i;
				} else if (c > second) second = c;
			}
			for (const b of bumps) {
				const d2 = (x - b.x) ** 2 + (y - b.y) ** 2;
				if (d2 < 0.2) sum += b.amp * Math.exp(-d2 / b.s2);
			}
			const k = j * n + i;
			h[k] = sum;
			if (best > SEA * tall) {
				owner[k] = who;
				lead[k] = best - second;
			}
			if (sum > max) max = sum;
		}
	}
	return { h, owner, lead, max };
}

/** `k` contour heights, evenly spaced under `max` (the top one under the summit). */
export function levels(max: number, k: number): number[] {
	return Array.from({ length: k }, (_, i) => ((i + 1) * max) / (k + 1));
}

/**
 * The segments where a cell's corners cross `level` (a b c d: bottom-left, bottom-right,
 * top-right, top-left). Saddles are decided by the cell's centre, so the result is stable.
 */
function cell(a: number, b: number, c: number, d: number, level: number, x: number, y: number, s: number, out: number[]): void {
	const idx = (a > level ? 1 : 0) | (b > level ? 2 : 0) | (c > level ? 4 : 0) | (d > level ? 8 : 0);
	if (idx === 0 || idx === 15) return;
	const e = (k: number): [number, number] => {
		switch (k) {
			case 0:
				return [x + ((level - a) / (b - a)) * s, y];
			case 1:
				return [x + s, y + ((level - b) / (c - b)) * s];
			case 2:
				return [x + ((level - d) / (c - d)) * s, y + s];
			default:
				return [x, y + ((level - a) / (d - a)) * s];
		}
	};
	const seg = (p: number, q: number) => {
		const [x1, y1] = e(p);
		const [x2, y2] = e(q);
		out.push(x1, y1, x2, y2);
	};
	const centre = (a + b + c + d) / 4 > level;
	switch (idx) {
		case 1:
		case 14:
			return seg(3, 0);
		case 2:
		case 13:
			return seg(0, 1);
		case 3:
		case 12:
			return seg(3, 1);
		case 4:
		case 11:
			return seg(1, 2);
		case 6:
		case 9:
			return seg(0, 2);
		case 7:
		case 8:
			return seg(3, 2);
		case 5:
			if (centre) {
				seg(0, 1);
				seg(2, 3);
			} else {
				seg(3, 0);
				seg(1, 2);
			}
			return;
		case 10:
			if (centre) {
				seg(3, 0);
				seg(1, 2);
			} else {
				seg(0, 1);
				seg(2, 3);
			}
	}
}

/** The contour of field `f` at `level` as segments x1 y1 x2 y2 … in ground units. */
export function marchingSquares(f: Float32Array, grid: Grid, level: number): Float32Array {
	const { n, x0, y0, step } = grid;
	const out: number[] = [];
	for (let j = 0; j < n - 1; j++) {
		for (let i = 0; i < n - 1; i++) {
			const k = j * n + i;
			cell(f[k], f[k + 1], f[k + n + 1], f[k + n], level, x0 + i * step, y0 + j * step, step, out);
		}
	}
	return new Float32Array(out);
}

/** The grid value nearest to (x, y). */
function at<T extends ArrayLike<number>>(f: T, grid: Grid, x: number, y: number): number {
	const i = Math.max(0, Math.min(grid.n - 1, Math.round((x - grid.x0) / grid.step)));
	const j = Math.max(0, Math.min(grid.n - 1, Math.round((y - grid.y0) / grid.step)));
	return f[j * grid.n + i];
}

/** Whose ground (x, y) is: a peak's index, or -1 for the sea. */
export function ownerAt(t: { owner: Int16Array; grid: Grid }, x: number, y: number): number {
	const { n, x0, y0, step } = t.grid;
	const i = Math.round((x - x0) / step);
	const j = Math.round((y - y0) / step);
	return i < 0 || j < 0 || i >= n || j >= n ? -1 : t.owner[j * n + i];
}

/** Every contour, each segment tagged with the territory it lies in (the selected one lights up). */
export function contours(h: Float32Array, owner: Int16Array, grid: Grid, heights: number[]): Level[] {
	return heights.map((z) => {
		const segs = marchingSquares(h, grid, z);
		const own = new Int16Array(segs.length / 4);
		for (let s = 0; s < own.length; s++) own[s] = at(owner, grid, (segs[s * 4] + segs[s * 4 + 2]) / 2, (segs[s * 4 + 1] + segs[s * 4 + 3]) / 2);
		return { z, segs, own };
	});
}

/** Chains segments that share ends into polylines x y x y … (dashes run on along a chain). */
export function joinSegments(segs: Float32Array): Float32Array[] {
	const key = (x: number, y: number) => `${Math.round(x * 1e4)},${Math.round(y * 1e4)}`;
	const count = segs.length / 4;
	const ends = new Map<string, number[]>();
	for (let s = 0; s < count; s++) {
		for (const e of [0, 1]) {
			const k = key(segs[s * 4 + e * 2], segs[s * 4 + e * 2 + 1]);
			const l = ends.get(k);
			if (l) l.push(s * 2 + e);
			else ends.set(k, [s * 2 + e]);
		}
	}
	const used = new Uint8Array(count);
	const lines: Float32Array[] = [];
	/** From end `e` (segment * 2 + side), the next unused segment's end that touches it. */
	const next = (x: number, y: number): number => (ends.get(key(x, y)) ?? []).find((e) => !used[e >> 1]) ?? -1;
	for (let s = 0; s < count; s++) {
		if (used[s]) continue;
		used[s] = 1;
		const pts = [segs[s * 4], segs[s * 4 + 1], segs[s * 4 + 2], segs[s * 4 + 3]];
		// Grow forwards from the second end, then backwards from the first.
		for (const forward of [true, false]) {
			for (;;) {
				const x = forward ? pts[pts.length - 2] : pts[0];
				const y = forward ? pts[pts.length - 1] : pts[1];
				const e = next(x, y);
				if (e < 0) break;
				const t = e >> 1;
				used[t] = 1;
				const o = (e & 1) === 0 ? 1 : 0;
				const px = segs[t * 4 + o * 2];
				const py = segs[t * 4 + o * 2 + 1];
				if (forward) pts.push(px, py);
				else pts.unshift(px, py);
			}
		}
		lines.push(new Float32Array(pts));
	}
	return lines;
}

/**
 * The borders: where the owner changes between two peaks (never at the sea). In each cell whose
 * corners belong to exactly two peaks, the border is where their leads balance.
 */
export function borders(owner: Int16Array, lead: Float32Array, grid: Grid): Float32Array {
	const { n, x0, y0, step } = grid;
	const out: number[] = [];
	for (let j = 0; j < n - 1; j++) {
		for (let i = 0; i < n - 1; i++) {
			const ks = [j * n + i, j * n + i + 1, (j + 1) * n + i + 1, (j + 1) * n + i];
			const os = ks.map((k) => owner[k]);
			if (os.includes(-1)) continue;
			const a = Math.min(...os);
			const b = Math.max(...os);
			if (a === b || os.some((o) => o !== a && o !== b)) continue;
			// The nudge keeps a tie (lead 0, won by the lower index) on its owner's side.
			const v = ks.map((k, c) => (os[c] === a ? lead[k] + 1e-9 : -lead[k] - 1e-9));
			cell(v[0], v[1], v[2], v[3], 0, x0 + i * step, y0 + j * step, step, out);
		}
	}
	return new Float32Array(out);
}

/** The height of the ground at (x, y), between the grid's values. */
export function sampleHeight(t: { h: Float32Array; grid: Grid }, x: number, y: number): number {
	const { n, x0, y0, step } = t.grid;
	const fx = Math.max(0, Math.min(n - 1.001, (x - x0) / step));
	const fy = Math.max(0, Math.min(n - 1.001, (y - y0) / step));
	const i = Math.floor(fx);
	const j = Math.floor(fy);
	const u = fx - i;
	const v = fy - j;
	const k = j * n + i;
	return (t.h[k] * (1 - u) + t.h[k + 1] * u) * (1 - v) + (t.h[k + n] * (1 - u) + t.h[k + n + 1] * u) * v;
}

/**
 * Where a memory lands on its author's slope: towards its project (or the author's unfiled
 * side), nearer the summit the more important it is. A live write lands here at importance 3,
 * the daemon's default, so it does not jump when the brain is read again.
 */
export function landingXY(peak: Peak, pin: { x: number; y: number } | null, id: string, importance = 3): [number, number] {
	const toward = pin && Math.hypot(pin.x - peak.x, pin.y - peak.y) > 1e-6 ? Math.atan2(pin.y - peak.y, pin.x - peak.x) : unit(`${peak.id}:unfiled`) * Math.PI * 2;
	const a = toward + (unit(id) - 0.5) * 0.9;
	const imp = Math.max(1, Math.min(5, Math.round(importance) || 3));
	const r = peak.sigma * (0.12 + 0.2 * (5 - imp) + (unit(`${id}:r`) - 0.5) * 0.12);
	return [peak.x + Math.cos(a) * r, peak.y + Math.sin(a) * r];
}

/** The sample's memories as points on their authors' slopes (authorless ones are left out). */
export function placePoints(peaks: Peak[], pins: Pin[], g: GraphData, t: { h: Float32Array; grid: Grid }): Point[] {
	const byId = new Map(peaks.map((p, i) => [p.id, i]));
	const pinAt = new Map(pins.map((p) => [p.id, p]));
	const about = new Map<string, string>();
	for (const e of g.edges) if (e.rel === 'about' && isMemory(e.src)) about.set(e.src, e.dst);
	const points: Point[] = [];
	for (const n of g.nodes) {
		if (!isMemory(n.id) || !n.agent) continue;
		const i = byId.get(n.agent);
		if (i === undefined) continue;
		const pinId = about.get(n.id);
		const pin = pinId ? (pinAt.get(pinId) ?? null) : null;
		const [x, y] = landingXY(peaks[i], pin, n.id, n.importance);
		points.push({ id: n.id, peak: i, pin: pin ? pin.id : null, x, y, z: sampleHeight(t, x, y), importance: n.importance, kind: n.kind, label: n.label });
	}
	return points;
}

/** The whole terrain from the daemon's answers. `slots`: what was stored (the answer's are new). */
export function buildTerrain(agents: AgentRow[], g: GraphData & { total?: number }, prevSlots: Record<string, number>): Terrain {
	const contrib = contributions(g);
	const authors = g.nodes.filter((n) => isMemory(n.id) && n.agent).map((n) => n.agent as string);
	const slots = assignSlots(prevSlots, [...agents.map((a) => a.id), ...authors].filter((id) => id && id !== 'atoma'));
	const peaks = peaksFrom(agents, g, slots, contrib);
	const labels = new Map(g.nodes.filter((n) => !isMemory(n.id)).map((n) => [n.id, n.label]));
	const pins = placePins(peaks, contrib, labels);
	const grid = gridFor(peaks, peaks.length > 16 ? 128 : 96);
	const { h, owner, lead, max } = heightfield(peaks, pins, grid);
	const k = peaks.length > 24 ? 9 : 12;
	const lv = max > 0 ? contours(h, owner, grid, levels(max, k)) : [];
	const t = { h, grid };
	const drape = (line: Float32Array) => {
		const out = new Float32Array((line.length / 2) * 3);
		for (let p = 0; p < line.length / 2; p++) {
			out[p * 3] = line[p * 2];
			out[p * 3 + 1] = line[p * 2 + 1];
			out[p * 3 + 2] = sampleHeight(t, line[p * 2], line[p * 2 + 1]);
		}
		return out;
	};
	const memories = g.nodes.filter((n) => isMemory(n.id));
	return {
		peaks,
		pins,
		points: placePoints(peaks, pins, g, t),
		grid,
		h,
		owner,
		max,
		levels: lv,
		borders: joinSegments(borders(owner, lead, grid)).map(drape),
		slots: { ...prevSlots, ...slots },
		orphans: memories.filter((n) => !n.agent).length,
		total: g.total ?? g.nodes.length,
		truncated: !!g.truncated
	};
}

// ─── The camera ────────────────────────────────────────────────────────────────────────────

/**
 * An orthographic camera over the ground: turned by `yaw`, tilted by `pitch` (0 looks along the
 * ground, π/2 straight down), `scale` pixels per ground unit, looking at (cx, cy). Heights are
 * drawn `zs` times taller than the ground is wide.
 */
export interface Camera {
	yaw: number;
	pitch: number;
	scale: number;
	cx: number;
	cy: number;
	zs: number;
}

export const PITCH_MIN = 0.22;
export const PITCH_MAX = Math.PI / 2;

/** A camera that shows the whole ground in a `w` × `h` stage. */
export function fitCamera(grid: Grid, w: number, h: number): Camera {
	const r = Math.abs(grid.x0);
	return { yaw: -0.62, pitch: 0.62, scale: (0.58 * Math.min(w, h * 1.5)) / Math.max(0.5, r), cx: 0, cy: 0, zs: 1.15 };
}

export function clampCamera(c: Camera, minScale = 8, maxScale = 6000): Camera {
	return { ...c, pitch: Math.max(PITCH_MIN, Math.min(PITCH_MAX, c.pitch)), scale: Math.max(minScale, Math.min(maxScale, c.scale)) };
}

/** Where ground point (x, y) at height z shows in a `w` × `h` stage. */
export function project(c: Camera, w: number, h: number, x: number, y: number, z: number): [number, number] {
	const cos = Math.cos(c.yaw);
	const sin = Math.sin(c.yaw);
	const dx = x - c.cx;
	const dy = y - c.cy;
	const rx = dx * cos - dy * sin;
	const ry = dx * sin + dy * cos;
	return [w / 2 + rx * c.scale, h / 2 - (ry * Math.sin(c.pitch) + z * c.zs * Math.cos(c.pitch)) * c.scale];
}

/**
 * The affine map a b c d e f (DOMMatrix order) that takes ground points at height z to the
 * stage: every contour is flat, so a whole level is drawn with one matrix.
 */
export function levelMatrix(c: Camera, w: number, h: number, z: number): [number, number, number, number, number, number] {
	const cos = Math.cos(c.yaw);
	const sin = Math.sin(c.yaw);
	const sp = Math.sin(c.pitch);
	const s = c.scale;
	return [
		s * cos,
		-s * sp * sin,
		-s * sin,
		-s * sp * cos,
		w / 2 - s * (cos * c.cx - sin * c.cy),
		h / 2 + s * sp * (sin * c.cx + cos * c.cy) - s * z * c.zs * Math.cos(c.pitch)
	];
}

/** The ground point (height 0) under stage point (sx, sy). */
export function unprojectGround(c: Camera, w: number, h: number, sx: number, sy: number): [number, number] {
	const rx = (sx - w / 2) / c.scale;
	const ry = (h / 2 - sy) / c.scale / Math.max(1e-6, Math.sin(c.pitch));
	const cos = Math.cos(c.yaw);
	const sin = Math.sin(c.yaw);
	return [c.cx + rx * cos + ry * sin, c.cy - rx * sin + ry * cos];
}

/** The index of the stage point in `xy` (x y x y …) nearest to (px, py) within `r`, else -1. */
export function pick(xy: ArrayLike<number>, px: number, py: number, r: number): number {
	let best = -1;
	let bd = r * r;
	for (let i = 0; i < xy.length / 2; i++) {
		const d = (xy[i * 2] - px) ** 2 + (xy[i * 2 + 1] - py) ** 2;
		if (d <= bd) {
			bd = d;
			best = i;
		}
	}
	return best;
}

/** Peaks in the order ←/→ walk them: clockwise on the stage around its middle, from the top. */
export function peakOrder(peaks: Peak[], c: Camera): number[] {
	const ang = peaks.map((p) => {
		const [sx, sy] = project(c, 0, 0, p.x, p.y, 0);
		return Math.hypot(sx, sy) < 1e-6 ? -Math.PI : Math.atan2(sx, -sy);
	});
	return peaks.map((_, i) => i).sort((a, b) => ang[a] - ang[b] || peaks[a].slot - peaks[b].slot);
}
