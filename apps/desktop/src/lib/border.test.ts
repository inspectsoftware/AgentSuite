import { describe, expect, it } from 'vitest';
import {
	assignSlots,
	borders,
	buildTerrain,
	clampCamera,
	contributions,
	gridFor,
	heightfield,
	joinSegments,
	landingXY,
	levelMatrix,
	marchingSquares,
	peaksFrom,
	pick,
	placePins,
	placePoints,
	project,
	sampleHeight,
	unprojectGround,
	PITCH_MAX,
	PITCH_MIN,
	type AgentRow,
	type Camera,
	type Grid,
	type Peak
} from './border';
import type { GEdge, GNode, GraphData } from './graph';

const agent = (id: string, memories: number): AgentRow => ({ id, model: 'm', memories, sessions_open: 0 });
const mem = (n: number, agent: string | null, importance = 3): GNode => ({ id: `m${n}`, kind: 'fact', label: `memory ${n}`, importance, size: 1, agent, updated_at: '2026-11-01T00:00:00Z' });
const proj = (n: number): GNode => ({ id: `e${n}`, kind: 'project', label: `project ${n}`, importance: 3, size: 4, agent: 'codex', updated_at: '2026-11-01T00:00:00Z', memories: 0 });
const about = (m: number, e: number): GEdge => ({ id: `m${m}>e${e}`, src: `m${m}`, dst: `e${e}`, rel: 'about' });

/** A peak by hand, for the field and placement tests. */
const peak = (id: string, x: number, y: number, amp = 1, sigma = 0.35): Peak => ({
	id,
	slot: 0,
	x,
	y,
	memories: 10,
	atLeast: false,
	sampled: 0,
	tag: null,
	registered: true,
	model: null,
	projects: 0,
	amp,
	sigma
});

describe('slots', () => {
	it('keeps the slots it had and gives new ids the lowest free one, whatever the order', () => {
		const a = assignSlots({ codex: 0, gemini: 2 }, ['gemini', 'claude-code', 'codex', 'zed']);
		expect(a).toEqual({ codex: 0, gemini: 2, 'claude-code': 1, zed: 3 });
		expect(assignSlots({ codex: 0, gemini: 2 }, ['zed', 'codex', 'claude-code', 'gemini'])).toEqual(a);
	});

	it('moves no one when an agent leaves', () => {
		expect(assignSlots({ a: 0, b: 1, c: 2 }, ['a', 'c'])).toEqual({ a: 0, c: 2 });
	});
});

describe('peaks', () => {
	it('merges the daemon’s agents with the authors in the sample, without the daemon itself', () => {
		const g: GraphData = { nodes: [mem(1, 'human'), mem(2, 'human'), mem(3, 'atoma'), mem(4, null), mem(5, 'codex')], edges: [], truncated: true };
		const peaks = peaksFrom([agent('codex', 40), agent('key-ci', 0)], g, assignSlots({}, ['codex', 'key-ci', 'human']));
		const by = Object.fromEntries(peaks.map((p) => [p.id, p]));
		expect(Object.keys(by).sort()).toEqual(['codex', 'human', 'key-ci']);
		expect(by.codex).toMatchObject({ memories: 40, registered: true, atLeast: false, sampled: 1, tag: null });
		expect(by.human).toMatchObject({ memories: 2, registered: false, atLeast: true, tag: 'human' });
		expect(by['key-ci']).toMatchObject({ memories: 0, amp: 0, tag: 'key' });
		expect(by.codex.amp).toBe(1);
		expect(by.human.amp).toBeGreaterThanOrEqual(0.22);
	});
});

describe('the ground', () => {
	it('is flat with no peaks', () => {
		const grid: Grid = { n: 8, x0: -1, y0: -1, step: 2 / 7 };
		const f = heightfield([], [], grid);
		expect(f.max).toBe(0);
		expect([...f.owner].every((o) => o === -1)).toBe(true);
	});

	it('rises to one summit and falls the same way all round', () => {
		const p = [peak('a', 0, 0)];
		const grid = gridFor(p, 41);
		const f = heightfield(p, [], grid);
		const t = { h: f.h, grid };
		expect(sampleHeight(t, 0, 0)).toBeCloseTo(1, 2);
		const r = 0.3;
		const round = [0, 1, 2, 3].map((k) => sampleHeight(t, r * Math.cos((k * Math.PI) / 2), r * Math.sin((k * Math.PI) / 2)));
		for (const v of round) expect(v).toBeCloseTo(round[0], 2);
		expect(round[0]).toBeLessThan(1);
	});

	it('draws the border between two equal peaks on the line halfway between them', () => {
		const p = [peak('a', -0.5, 0), peak('b', 0.5, 0)];
		const grid = gridFor(p, 61);
		const f = heightfield(p, [], grid);
		const segs = borders(f.owner, f.lead, grid);
		expect(segs.length).toBeGreaterThan(0);
		for (let i = 0; i < segs.length; i += 2) expect(Math.abs(segs[i])).toBeLessThan(1e-4);
	});

	it('has no border for a lone peak', () => {
		const p = [peak('a', 0, 0)];
		const grid = gridFor(p, 41);
		const f = heightfield(p, [], grid);
		expect(borders(f.owner, f.lead, grid).length).toBe(0);
	});
});

describe('projects', () => {
	const two = [peak('a', -1, 0), peak('b', 1, 0)];

	it('sits halfway between two agents that wrote as much about it', () => {
		const pins = placePins(two, new Map([['e1', new Map([['a', 2], ['b', 2]])]]), new Map());
		expect(pins[0]).toMatchObject({ x: 0, y: 0, spur: false, count: 4 });
	});

	it('leans towards the one that wrote more', () => {
		const pins = placePins(two, new Map([['e1', new Map([['a', 3], ['b', 1]])]]), new Map());
		expect(pins[0].x).toBeCloseTo(-0.5);
		expect(pins[0].owners).toEqual(['a', 'b']);
	});

	it('with one writer, sits on its slope, not on its summit', () => {
		const pins = placePins(two, new Map([['e1', new Map([['a', 3]])]]), new Map());
		const d = Math.hypot(pins[0].x + 1, pins[0].y);
		expect(pins[0].spur).toBe(true);
		expect(d).toBeCloseTo(0.35 * 0.85, 5);
	});

	it('counts memories per project per author from the about edges', () => {
		const g: GraphData = { nodes: [mem(1, 'a'), mem(2, 'a'), mem(3, 'b'), proj(7)], edges: [about(1, 7), about(2, 7), about(3, 7)] };
		expect(contributions(g).get('e7')).toEqual(new Map([['a', 2], ['b', 1]]));
	});
});

describe('contours', () => {
	/** A cone of height 1 at the origin. */
	const cone = (n: number) => {
		const grid: Grid = { n, x0: -1, y0: -1, step: 2 / (n - 1) };
		const h = new Float32Array(n * n);
		for (let j = 0; j < n; j++) for (let i = 0; i < n; i++) h[j * n + i] = Math.max(0, 1 - Math.hypot(grid.x0 + i * grid.step, grid.y0 + j * grid.step));
		return { grid, h };
	};

	it('draws one closed ring around a cone, at the right radius', () => {
		const { grid, h } = cone(41);
		// 0.47: no grid value sits exactly on the level, which would pinch the ring at a corner.
		const lines = joinSegments(marchingSquares(h, grid, 0.47));
		expect(lines).toHaveLength(1);
		const l = lines[0];
		expect(l[0]).toBeCloseTo(l[l.length - 2], 5);
		expect(l[1]).toBeCloseTo(l[l.length - 1], 5);
		for (let i = 0; i < l.length; i += 2) expect(Math.hypot(l[i], l[i + 1])).toBeCloseTo(0.53, 1);
	});

	it('draws nothing above the summit', () => {
		const { grid, h } = cone(21);
		expect(marchingSquares(h, grid, 1.5).length).toBe(0);
	});

	it('decides saddles the same way every time', () => {
		const grid: Grid = { n: 2, x0: 0, y0: 0, step: 1 };
		// a and c above, b and d below (the grid is row by row: a b, then d c).
		const f = new Float32Array([1, 0, 0, 1]);
		const a = [...marchingSquares(f, grid, 0.5)];
		expect(a).toHaveLength(8);
		expect([...marchingSquares(f, grid, 0.5)]).toEqual(a);
	});

	it('joins shuffled segments into one loop', () => {
		const { grid, h } = cone(31);
		const segs = marchingSquares(h, grid, 0.3);
		const order = Array.from({ length: segs.length / 4 }, (_, i) => i).reverse();
		const shuffled = new Float32Array(segs.length);
		order.forEach((s, i) => {
			// Every other segment reversed too.
			const r = i % 2 === 0;
			shuffled.set(r ? [segs[s * 4 + 2], segs[s * 4 + 3], segs[s * 4], segs[s * 4 + 1]] : segs.subarray(s * 4, s * 4 + 4), i * 4);
		});
		expect(joinSegments(shuffled)).toHaveLength(1);
	});
});

describe('memories on the slopes', () => {
	it('land in the same place every time, higher the more important', () => {
		const p = peak('a', 0, 0);
		const low = landingXY(p, null, 'm1', 1);
		const high = landingXY(p, null, 'm1', 5);
		expect(landingXY(p, null, 'm1', 1)).toEqual(low);
		expect(Math.hypot(...high)).toBeLessThan(Math.hypot(...low));
	});

	it('land where a live write was drawn, at the default importance', () => {
		const p = peak('a', 0, 0);
		expect(landingXY(p, { x: 1, y: 0 }, 'm9')).toEqual(landingXY(p, { x: 1, y: 0 }, 'm9', 3));
	});

	it('stay inside their author’s ground, on it', () => {
		const p = [peak('a', -0.5, 0), peak('b', 0.5, 0)];
		const grid = gridFor(p, 81);
		const f = heightfield(p, [], grid);
		const g: GraphData = { nodes: Array.from({ length: 40 }, (_, i) => mem(i, i % 2 ? 'a' : 'b', (i % 5) + 1)), edges: [] };
		const pts = placePoints(p, [], g, { h: f.h, grid });
		expect(pts).toHaveLength(40);
		for (const pt of pts) {
			expect(pt.x < 0).toBe(p[pt.peak].id === 'a');
			expect(pt.z).toBeCloseTo(sampleHeight({ h: f.h, grid }, pt.x, pt.y), 6);
		}
	});
});

describe('the camera', () => {
	const cam: Camera = { yaw: -0.7, pitch: 0.6, scale: 120, cx: 0.3, cy: -0.2, zs: 1.1 };

	it('draws a whole level with one matrix, the same as projecting each point', () => {
		const [a, b, c, d, e, f] = levelMatrix(cam, 900, 600, 0.4);
		for (const [x, y] of [[0, 0], [1.2, -0.7], [-2, 3]]) {
			const [sx, sy] = project(cam, 900, 600, x, y, 0.4);
			expect(a * x + c * y + e).toBeCloseTo(sx, 6);
			expect(b * x + d * y + f).toBeCloseTo(sy, 6);
		}
	});

	it('finds the ground point under the pointer', () => {
		const [sx, sy] = project(cam, 900, 600, 1.5, -0.25, 0);
		const [x, y] = unprojectGround(cam, 900, 600, sx, sy);
		expect(x).toBeCloseTo(1.5, 6);
		expect(y).toBeCloseTo(-0.25, 6);
	});

	it('keeps the tilt between grazing and straight down, where heights vanish', () => {
		expect(clampCamera({ ...cam, pitch: -1 }).pitch).toBe(PITCH_MIN);
		expect(clampCamera({ ...cam, pitch: 3 }).pitch).toBe(PITCH_MAX);
		const top = { ...cam, pitch: PITCH_MAX };
		expect(project(top, 900, 600, 1, 1, 0)[1]).toBeCloseTo(project(top, 900, 600, 1, 1, 0.8)[1], 6);
	});

	it('picks the nearest point within reach, and nothing beyond it', () => {
		const xy = [10, 10, 50, 50, 54, 50];
		expect(pick(xy, 53, 51, 6)).toBe(2);
		expect(pick(xy, 200, 200, 6)).toBe(-1);
	});
});

describe('the whole terrain', () => {
	it('stays within the drawing budget with 50 agents, 60 projects and 4000 memories', () => {
		const agents = Array.from({ length: 50 }, (_, i) => agent(`agent-${i}`, ((i * 37) % 900) + 5));
		const projects = Array.from({ length: 60 }, (_, i) => proj(i));
		const memories = Array.from({ length: 4000 }, (_, i) => mem(i, `agent-${(i * 7) % 50}`, (i % 5) + 1));
		const edges = memories.map((m, i) => about(i, (i * 11) % 60));
		const t0 = performance.now();
		const t = buildTerrain(agents, { nodes: [...projects, ...memories], edges, truncated: true }, {});
		const ms = performance.now() - t0;
		const segments = t.levels.reduce((s, l) => s + l.segs.length / 4, 0);
		expect(t.peaks).toHaveLength(50);
		expect(t.pins.length).toBeLessThanOrEqual(60);
		expect(t.points).toHaveLength(4000);
		expect(segments).toBeLessThan(20000);
		expect(t.borders.length).toBeGreaterThan(0);
		// A loose bound for slow CI machines; the app measures the real cost.
		expect(ms).toBeLessThan(1000);
	});

	it('is empty but sound with no one in it', () => {
		const t = buildTerrain([], { nodes: [], edges: [] }, {});
		expect(t.peaks).toHaveLength(0);
		expect(t.levels).toHaveLength(0);
		expect(t.borders).toHaveLength(0);
	});
});
