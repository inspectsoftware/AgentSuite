// Draws The Border on a 2D canvas: line art seen through (no hidden lines), like a contour
// plot lifted into 3D. Every contour is flat, so each level is a world-space Path2D placed with
// one matrix per frame; only points, borders and pins are projected one by one.

import { levelMatrix, project, sampleHeight, type Camera, type Terrain } from './border';

/** The theme's colours, read once from the CSS tokens (literal hex). */
export interface Colors {
	ground: string;
	grid: string;
	dim: string;
	hover: string;
	lit: string;
	lit2: string;
	border: string;
	point: string;
	pin: string;
	danger: string;
	text: string;
	faint: string;
}

export function readColors(el: Element): Colors {
	const s = getComputedStyle(el);
	const v = (name: string, fallback: string) => s.getPropertyValue(name).trim() || fallback;
	return {
		ground: v('--ground', '#111111'),
		grid: v('--grid', '#191919'),
		dim: v('--control', '#474747'),
		hover: v('--faint', '#8f8f8f'),
		lit: v('--accent', '#4fe08f'),
		lit2: v('--accent-3', '#a6e3bf'),
		border: v('--accent-dim', '#2b3a30'),
		point: v('--faint', '#8f8f8f'),
		pin: v('--k-tool', '#d6c08a'),
		danger: v('--danger', '#ff6b6b'),
		text: v('--text', '#ededed'),
		faint: v('--faint', '#8f8f8f')
	};
}

/** The contour paths in ground units, split by what is lit: rebuilt when the selection changes. */
export interface Paths {
	dim: Path2D[];
	hover: Path2D[];
	lit: Path2D[];
	floor: Path2D;
}

export function buildPaths(t: Terrain, selected: number, hovered: number): Paths {
	const make = () => t.levels.map(() => new Path2D());
	const dim = make();
	const hover = make();
	const lit = make();
	t.levels.forEach((l, i) => {
		for (let s = 0; s < l.own.length; s++) {
			const o = l.own[s];
			const p = o >= 0 && o === selected ? lit[i] : o >= 0 && o === hovered ? hover[i] : dim[i];
			p.moveTo(l.segs[s * 4], l.segs[s * 4 + 1]);
			p.lineTo(l.segs[s * 4 + 2], l.segs[s * 4 + 3]);
		}
	});
	// The floor: a ground grid every half unit, the blueprint the terrain stands on.
	const floor = new Path2D();
	const { x0, y0, n, step } = t.grid;
	const x1 = x0 + (n - 1) * step;
	const y1 = y0 + (n - 1) * step;
	for (let x = Math.ceil(x0 * 2) / 2; x <= x1; x += 0.5) {
		floor.moveTo(x, y0);
		floor.lineTo(x, y1);
	}
	for (let y = Math.ceil(y0 * 2) / 2; y <= y1; y += 0.5) {
		floor.moveTo(x0, y);
		floor.lineTo(x1, y);
	}
	return { dim, hover, lit, floor };
}

/** A ring that spreads from where something happened: a write lands, a call fails. */
export interface Pulse {
	x: number;
	y: number;
	z: number;
	start: number;
	ms: number;
	bad: boolean;
}

export interface Scene {
	t: Terrain;
	cam: Camera;
	/** Stage size in device pixels, and pixels per CSS pixel. */
	w: number;
	h: number;
	dpr: number;
	paths: Paths;
	colors: Colors;
	selected: number;
	hovered: number;
	hoverPoint: number;
	hoverPin: number;
	/** Points of a live write not yet in the terrain (drawn like the rest, lit). */
	extra: { x: number; y: number; z: number }[];
	pulses: Pulse[];
	now: number;
	dimmed: boolean;
}

/** Where things landed on the stage, in CSS pixels: for picking and the HTML labels. */
export interface Placed {
	summits: Float32Array;
	bases: Float32Array;
	points: Float32Array;
	pins: Float32Array;
	/** The selected peak's frame: x y w h, or null. */
	box: [number, number, number, number] | null;
}

const matrix = (m: [number, number, number, number, number, number]) => new DOMMatrix(m);

export function draw(ctx: CanvasRenderingContext2D, s: Scene): Placed {
	const { t, cam, w, h, dpr, colors: c } = s;
	const lw = Math.max(1, Math.round(dpr));
	ctx.setTransform(1, 0, 0, 1, 0, 0);
	ctx.globalAlpha = 1;
	ctx.fillStyle = c.ground;
	ctx.fillRect(0, 0, w, h);
	ctx.lineCap = 'butt';
	ctx.lineJoin = 'miter';
	ctx.globalAlpha = s.dimmed ? 0.45 : 1;

	const stroke = (paths: Path2D[] | Path2D, z: (i: number) => number, color: string, width: number, dash: number[] = []) => {
		const frame = new Path2D();
		if (Array.isArray(paths)) paths.forEach((p, i) => frame.addPath(p, matrix(levelMatrix(cam, w, h, z(i)))));
		else frame.addPath(paths, matrix(levelMatrix(cam, w, h, z(0))));
		ctx.strokeStyle = color;
		ctx.lineWidth = width;
		ctx.setLineDash(dash);
		ctx.stroke(frame);
		ctx.setLineDash([]);
	};
	const zOf = (i: number) => t.levels[i].z;

	stroke(s.paths.floor, () => 0, c.grid, lw);
	stroke(s.paths.dim, zOf, c.dim, lw);
	if (s.hovered >= 0) stroke(s.paths.hover, zOf, c.hover, lw);

	// The borders, draped on the ground, dashed.
	ctx.beginPath();
	for (const line of t.borders) {
		for (let p = 0; p < line.length / 3; p++) {
			const [x, y] = project(cam, w, h, line[p * 3], line[p * 3 + 1], line[p * 3 + 2]);
			if (p === 0) ctx.moveTo(x, y);
			else ctx.lineTo(x, y);
		}
	}
	ctx.strokeStyle = c.lit2;
	ctx.globalAlpha = (s.dimmed ? 0.45 : 1) * 0.55;
	ctx.lineWidth = lw;
	ctx.setLineDash([3 * dpr, 4 * dpr]);
	ctx.stroke();
	ctx.globalAlpha = s.dimmed ? 0.45 : 1;
	ctx.setLineDash([]);

	const sel = s.selected >= 0 ? t.peaks[s.selected] : null;
	if (sel) {
		stroke(s.paths.lit, zOf, c.lit, Math.max(1, Math.round(1.6 * dpr)));
		// An orbit on the ground around it, dashed.
		const orbit = new Path2D();
		orbit.arc(sel.x, sel.y, sel.sigma * 2.1, 0, Math.PI * 2);
		stroke(orbit, () => 0, c.border, lw, [6 * dpr, 5 * dpr]);
	}

	// Points: the memories, two device pixels each; the selected peak's in the accent's sage.
	const points = new Float32Array(t.points.length * 2);
	const sz = Math.max(2, Math.round(1.6 * dpr));
	const lit: number[] = [];
	ctx.fillStyle = c.point;
	ctx.globalAlpha = (s.dimmed ? 0.45 : 1) * 0.8;
	t.points.forEach((p, i) => {
		const [x, y] = project(cam, w, h, p.x, p.y, p.z);
		points[i * 2] = x / dpr;
		points[i * 2 + 1] = y / dpr;
		if (p.peak === s.selected) lit.push(i);
		else ctx.fillRect(x - sz / 2, y - sz / 2, sz, sz);
	});
	ctx.globalAlpha = s.dimmed ? 0.45 : 1;
	ctx.fillStyle = c.lit2;
	const big = sz + lw;
	for (const i of lit) ctx.fillRect(points[i * 2] * dpr - big / 2, points[i * 2 + 1] * dpr - big / 2, big, big);
	ctx.fillStyle = c.lit;
	for (const p of s.extra) {
		const [x, y] = project(cam, w, h, p.x, p.y, p.z);
		ctx.fillRect(x - big / 2, y - big / 2, big, big);
	}
	if (s.hoverPoint >= 0) {
		const x = points[s.hoverPoint * 2] * dpr;
		const y = points[s.hoverPoint * 2 + 1] * dpr;
		ctx.strokeStyle = c.lit;
		ctx.lineWidth = lw;
		ctx.strokeRect(x - 5 * dpr, y - 5 * dpr, 10 * dpr, 10 * dpr);
	}

	// Pins: the projects, as small open squares on the ridges.
	const pins = new Float32Array(t.pins.length * 2);
	t.pins.forEach((p, i) => {
		const z = sampleHeight(t, p.x, p.y);
		const [x, y] = project(cam, w, h, p.x, p.y, z);
		pins[i * 2] = x / dpr;
		pins[i * 2 + 1] = y / dpr;
		const on = sel ? p.owners.includes(sel.id) : false;
		const r = (i === s.hoverPin ? 5 : 3.5) * dpr;
		ctx.strokeStyle = on || i === s.hoverPin ? c.pin : c.dim;
		ctx.lineWidth = lw;
		ctx.strokeRect(Math.round(x - r) + 0.5, Math.round(y - r) + 0.5, Math.round(2 * r), Math.round(2 * r));
	});

	// Summits and the stems that rise from them to their labels; agents with no memories get a cross.
	const summits = new Float32Array(t.peaks.length * 2);
	const bases = new Float32Array(t.peaks.length * 2);
	const stem = 34 * dpr;
	t.peaks.forEach((p, i) => {
		const [bx, by] = project(cam, w, h, p.x, p.y, 0);
		const [x, y] = project(cam, w, h, p.x, p.y, p.amp > 0 ? sampleHeight(t, p.x, p.y) : 0);
		bases[i * 2] = bx / dpr;
		bases[i * 2 + 1] = by / dpr;
		summits[i * 2] = x / dpr;
		summits[i * 2 + 1] = (y - stem) / dpr;
		const on = i === s.selected;
		ctx.strokeStyle = on ? c.lit : i === s.hovered ? c.hover : c.dim;
		ctx.lineWidth = lw;
		ctx.beginPath();
		if (p.amp === 0) {
			const r = 4 * dpr;
			ctx.moveTo(x - r, y - r);
			ctx.lineTo(x + r, y + r);
			ctx.moveTo(x + r, y - r);
			ctx.lineTo(x - r, y + r);
		}
		ctx.moveTo(Math.round(x) + 0.5, y);
		ctx.lineTo(Math.round(x) + 0.5, y - stem);
		ctx.stroke();
		ctx.fillStyle = on ? c.lit : c.hover;
		ctx.fillRect(Math.round(x) - 1.5 * lw, Math.round(y) - 1.5 * lw, 3 * lw, 3 * lw);
	});

	// Ripples where writes landed, red where a call failed.
	for (const pl of s.pulses) {
		const k = Math.min(1, (s.now - pl.start) / pl.ms);
		const ring = new Path2D();
		ring.arc(pl.x, pl.y, 0.04 + k * 0.32, 0, Math.PI * 2);
		ctx.globalAlpha = (s.dimmed ? 0.45 : 1) * (1 - k);
		stroke(ring, () => pl.z, pl.bad ? c.danger : c.lit, Math.max(1, Math.round(1.5 * dpr)));
	}
	ctx.globalAlpha = s.dimmed ? 0.45 : 1;

	// The selected peak's frame, with its corners' coordinates, like an instrument's HUD.
	let box: Placed['box'] = null;
	if (sel) {
		let x0 = Infinity;
		let y0 = Infinity;
		let x1 = -Infinity;
		let y1 = -Infinity;
		const r = sel.sigma * 1.7;
		for (let k = 0; k < 24; k++) {
			const a = (k / 24) * Math.PI * 2;
			for (const z of [0, sel.amp > 0 ? sampleHeight(t, sel.x, sel.y) : 0]) {
				const [x, y] = project(cam, w, h, sel.x + Math.cos(a) * r * (z ? 0.15 : 1), sel.y + Math.sin(a) * r * (z ? 0.15 : 1), z);
				x0 = Math.min(x0, x);
				y0 = Math.min(y0, y);
				x1 = Math.max(x1, x);
				y1 = Math.max(y1, y);
			}
		}
		const pad = 10 * dpr;
		x0 -= pad;
		y0 -= pad;
		x1 += pad;
		y1 += pad;
		ctx.strokeStyle = c.faint;
		ctx.lineWidth = lw;
		ctx.globalAlpha = 0.7;
		ctx.strokeRect(Math.round(x0) + 0.5, Math.round(y0) + 0.5, Math.round(x1 - x0), Math.round(y1 - y0));
		ctx.globalAlpha = 1;
		ctx.fillStyle = c.faint;
		ctx.font = `${11 * dpr}px 'JetBrains Mono', ui-monospace, monospace`;
		// The coordinates under the frame, or over it when the frame reaches the stage's foot.
		const below = y1 + 18 * dpr < h;
		ctx.textBaseline = below ? 'top' : 'bottom';
		const ty = below ? y1 + 4 * dpr : y0 - 4 * dpr;
		ctx.fillText(`x ${Math.round(x0 / dpr)} y ${Math.round(y0 / dpr)}`, Math.max(4 * dpr, x0), ty);
		ctx.textAlign = 'right';
		ctx.fillText(`x ${Math.round(x1 / dpr)} y ${Math.round(y1 / dpr)}`, Math.min(w - 4 * dpr, x1), ty);
		ctx.textAlign = 'left';
		box = [x0 / dpr, y0 / dpr, (x1 - x0) / dpr, (y1 - y0) / dpr];
	}
	ctx.globalAlpha = 1;
	return { summits, bases, points, pins, box };
}
