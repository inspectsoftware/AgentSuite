// The brain map's data: `/api/graph` as a graphology graph, filters, neighbourhoods, layout cache.

import Graph from 'graphology';

/** A node as `/api/graph` sends it: an entity (`e7`) or, when asked for, a memory (`m42`). */
export interface GNode {
	id: string;
	kind: string;
	label: string;
	importance: number;
	/** Display size from the daemon (entities grow with importance and memory count). */
	size: number;
	agent: string | null;
	updated_at: string;
	/** Entities: how many memories are filed under it. */
	memories?: number;
	/** Memories saved from untrusted content. */
	untrusted?: boolean;
}

export interface GEdge {
	id: string;
	src: string;
	dst: string;
	rel: string;
}

export interface GraphData {
	nodes: GNode[];
	edges: GEdge[];
	truncated?: boolean;
}

/** What the map stores on each node (sigma reads x, y, size, color, label). */
export interface NodeAttrs {
	x: number;
	y: number;
	size: number;
	color: string;
	label: string;
	kind: string;
	memory: boolean;
	agent: string | null;
	updated: string;
	importance: number;
}

export interface EdgeAttrs {
	rel: string;
	size: number;
	color: string;
	/** An edge of a memory (to its entity or a linked item), drawn thinner. */
	filed: boolean;
}

export type BrainGraph = Graph<NodeAttrs, EdgeAttrs>;

export const isMemory = (id: string): boolean => /^m\d+$/.test(id);

/** The daemon's size, kept between 1 and 24 (a missing one: 2 for memories, 4 for entities). */
export function nodeSize(n: GNode): number {
	const s = Number.isFinite(n.size) && n.size > 0 ? n.size : isMemory(n.id) ? 2 : 4;
	return Math.max(1, Math.min(24, s));
}

/** A spot for node `i` of `n` on a sunflower spiral, for nodes with no position yet. */
export function seed(i: number, n: number): { x: number; y: number } {
	const r = Math.sqrt((i + 0.5) / Math.max(1, n)) * Math.sqrt(n) * 10;
	const a = i * 2.399963229728653;
	return { x: r * Math.cos(a), y: r * Math.sin(a) };
}

/** A node's attributes from its API row (its position is set elsewhere). */
export function nodeAttrs(n: GNode, color: (kind: string, memory: boolean) => string): Omit<NodeAttrs, 'x' | 'y'> {
	const memory = isMemory(n.id);
	return { size: nodeSize(n), color: color(n.kind, memory), label: n.label, kind: n.kind, memory, agent: n.agent, updated: n.updated_at, importance: n.importance };
}

/**
 * Makes `graph` match `data`: drops what is gone, updates what changed, adds what is new (on a
 * spiral) and returns the added node ids. Edges with a missing end or a self loop are skipped.
 */
export function sync(graph: BrainGraph, data: GraphData, color: (kind: string, memory: boolean) => string): string[] {
	const nodes = new Set(data.nodes.map((n) => n.id));
	for (const id of graph.filterNodes((id) => !nodes.has(id))) graph.dropNode(id);
	const edges = new Set(data.edges.map((e) => e.id));
	for (const id of graph.filterEdges((id) => !edges.has(id))) graph.dropEdge(id);
	const added: string[] = [];
	data.nodes.forEach((n, i) => {
		if (graph.hasNode(n.id)) return void graph.mergeNodeAttributes(n.id, nodeAttrs(n, color));
		graph.addNode(n.id, { ...seed(i, data.nodes.length), ...nodeAttrs(n, color) });
		added.push(n.id);
	});
	for (const e of data.edges) {
		if (e.src === e.dst || !graph.hasNode(e.src) || !graph.hasNode(e.dst) || graph.hasEdge(e.id)) continue;
		const filed = isMemory(e.src) || isMemory(e.dst);
		graph.addDirectedEdgeWithKey(e.id, e.src, e.dst, { rel: e.rel, size: filed ? 0.5 : 1, color: '', filed });
	}
	return added;
}

/**
 * The graph for `data`. Positions come from `cache` when known; the rest are seeded by
 * {@link placeNew}. `placed`: how many came from the cache.
 */
export function build(data: GraphData, color: (kind: string, memory: boolean) => string, cache?: Map<string, [number, number]>): { graph: BrainGraph; placed: number } {
	const graph: BrainGraph = new Graph({ multi: true, type: 'directed', allowSelfLoops: false });
	sync(graph, data, color);
	let placed = 0;
	graph.updateEachNodeAttributes((id, a) => {
		const p = cache?.get(id);
		if (p) {
			placed++;
			a.x = p[0];
			a.y = p[1];
		}
		return a;
	});
	placeNew(graph, (id) => !cache?.has(id));
	return { graph, placed };
}

/**
 * Gives every node `fresh` says has no position yet a starting one, so ForceAtlas2 starts near
 * its answer: a node with placed neighbours goes by them (a leaf next to its best-connected
 * neighbour, a hub at their centre); a node with none goes on a spiral outside what is placed,
 * spaced for the leaves that will gather around it. In a bulk start (most nodes fresh), hubs go
 * on the spiral even when linked, so linked hubs do not pile up on the first one.
 */
export function placeNew(graph: BrainGraph, fresh: (id: string) => boolean): void {
	const todo = graph.filterNodes(fresh).sort((a, b) => graph.degree(b) - graph.degree(a));
	if (!todo.length) return;
	const known = new Set(graph.filterNodes((id) => !fresh(id)));
	const bulk = todo.length > graph.order * 0.5;
	let extent = 0;
	for (const id of known) {
		const a = graph.getNodeAttributes(id);
		extent = Math.max(extent, Math.hypot(a.x, a.y));
	}
	const hubs = todo.filter((id) => graph.degree(id) > 3).length || 1;
	const spacing = 10 * Math.max(1, Math.sqrt(graph.order / hubs));
	let ring = 0;
	for (const id of todo) {
		const near = graph.neighbors(id).filter((o) => known.has(o));
		const leaf = graph.degree(id) <= 3;
		let x: number;
		let y: number;
		if (near.length && (leaf || !bulk)) {
			const best = leaf ? near.reduce((p, o) => (graph.degree(o) > graph.degree(p) ? o : p)) : null;
			const pts = (best ? [best] : near.slice(0, 12)).map((o) => graph.getNodeAttributes(o));
			const cx = pts.reduce((s, p) => s + p.x, 0) / pts.length;
			const cy = pts.reduce((s, p) => s + p.y, 0) / pts.length;
			// In a bulk start leaves fill a disc well inside the spiral's spacing; later ones stay close.
			const r = pts[0].size + 4 + (bulk ? spacing * 0.4 * Math.sqrt(Math.random()) : (pts[0].size + 4) * Math.random());
			const angle = Math.random() * Math.PI * 2;
			x = cx + r * Math.cos(angle);
			y = cy + r * Math.sin(angle);
		} else {
			const r = extent + spacing * Math.sqrt(ring + 0.5);
			const angle = ring++ * 2.399963229728653;
			x = r * Math.cos(angle);
			y = r * Math.sin(angle);
		}
		graph.mergeNodeAttributes(id, { x, y });
		known.add(id);
	}
}

/** Nodes within `hops` links of `start` (itself included), either direction. */
export function neighbourhood(graph: BrainGraph, start: string, hops: number): Set<string> {
	const seen = new Set<string>();
	if (!graph.hasNode(start)) return seen;
	seen.add(start);
	let frontier = [start];
	for (let h = 0; h < hops && frontier.length; h++) {
		const next: string[] = [];
		for (const n of frontier)
			for (const o of graph.neighbors(n))
				if (!seen.has(o)) {
					seen.add(o);
					next.push(o);
				}
		frontier = next;
	}
	return seen;
}

/** The map's filters. Empty `kinds` shows every kind; dates are local `YYYY-MM-DD` days, inclusive. */
export interface Filters {
	kinds: string[];
	agent: string;
	from: string;
	to: string;
	/** A project's neighbourhood: its id and how many hops. */
	project: string;
	hops: number;
	/** "Focus": only this node's neighbourhood. */
	focus: string | null;
}

export const NO_FILTERS: Filters = { kinds: [], agent: '', from: '', to: '', project: '', hops: 2, focus: null };

/**
 * The From and To days (local calendar days, as `<input type=date>` gives them) as RFC 3339
 * instants: `since` is From's local midnight, `until` the local midnight after To (exclusive),
 * '' for a day not set. Timestamps are UTC, so comparing them with the bare days would put
 * the hours between local and UTC midnight on the wrong day.
 */
export function dayRange(f: Pick<Filters, 'from' | 'to'>): { since: string; until: string } {
	const at = (day: string, add: number) => {
		const d = new Date(`${day}T00:00`);
		d.setDate(d.getDate() + add);
		return Number.isNaN(d.getTime()) ? '' : d.toISOString();
	};
	return { since: f.from ? at(f.from, 0) : '', until: f.to ? at(f.to, 1) : '' };
}

/** The ids `f` lets through, or null when it lets every node through. */
export function visible(graph: BrainGraph, f: Filters): Set<string> | null {
	const kinds = new Set(f.kinds);
	const range = dayRange(f);
	const from = range.since ? Date.parse(range.since) : -Infinity;
	const to = range.until ? Date.parse(range.until) : Infinity;
	const dated = from > -Infinity || to < Infinity;
	const own = f.kinds.length || f.agent || f.from || f.to;
	let keep: Set<string> | null = null;
	if (own) {
		keep = new Set();
		graph.forEachNode((id, a) => {
			if (kinds.size && !kinds.has(a.memory ? `memory:${a.kind}` : a.kind) && !(a.memory && kinds.has('memory'))) return;
			if (f.agent && a.agent !== f.agent) return;
			if (dated) {
				const t = Date.parse(a.updated);
				if (!(t >= from && t < to)) return;
			}
			keep!.add(id);
		});
	}
	for (const [start, hops] of [
		[f.project, f.hops],
		[f.focus, 1]
	] as const) {
		if (!start) continue;
		const near = neighbourhood(graph, start, hops);
		keep = keep ? new Set([...keep].filter((id) => near.has(id) || id === start)) : near;
	}
	return keep;
}

/** Up to `limit` node ids whose label contains `q` (case-insensitive), label starts first. */
export function matches(graph: BrainGraph, q: string, limit = 50): string[] {
	const query = q.trim().toLowerCase();
	if (!query) return [];
	const starts: string[] = [];
	const inner: string[] = [];
	graph.forEachNode((id, a) => {
		const l = a.label.toLowerCase();
		if (l.startsWith(query) || id === query) starts.push(id);
		else if (l.includes(query)) inner.push(id);
	});
	return [...starts, ...inner].slice(0, limit);
}

/**
 * Positions as compact JSON (`{"e7":[12.3,-4.1]}`, one decimal) for the per-brain layout cache,
 * over `base` (the positions of nodes not on the map now, such as hidden memories).
 */
export function saveLayout(graph: BrainGraph, base?: Map<string, [number, number]>): string {
	const out: Record<string, [number, number]> = base ? Object.fromEntries(base) : {};
	graph.forEachNode((id, a) => (out[id] = [Math.round(a.x * 10) / 10, Math.round(a.y * 10) / 10]));
	return JSON.stringify(out);
}

/** The cache back as a map; anything unreadable is an empty cache. */
export function loadLayout(text: string | null): Map<string, [number, number]> {
	try {
		const o = JSON.parse(text ?? '{}') as Record<string, unknown>;
		return new Map(Object.entries(o).filter((e): e is [string, [number, number]] => Array.isArray(e[1]) && e[1].length === 2 && e[1].every(Number.isFinite)));
	} catch {
		return new Map();
	}
}

/** Kinds present in the data, entities first (by count), then memory kinds as `memory:<kind>`. */
export function kindsOf(data: GraphData): string[] {
	const counts = new Map<string, number>();
	for (const n of data.nodes) {
		const k = isMemory(n.id) ? `memory:${n.kind}` : n.kind;
		counts.set(k, (counts.get(k) ?? 0) + 1);
	}
	return [...counts.entries()].sort((a, b) => Number(a[0].startsWith('memory:')) - Number(b[0].startsWith('memory:')) || b[1] - a[1]).map(([k]) => k);
}

/** The graph as ForceAtlas2's matrices (10 floats per node, 3 per edge; mass = 1 + degree). */
export function toMatrices(graph: BrainGraph): { nodes: Float32Array; edges: Float32Array } {
	const nodes = new Float32Array(graph.order * 10);
	const edges = new Float32Array(graph.size * 3);
	const at = new Map<string, number>();
	let j = 0;
	graph.forEachNode((id, a) => {
		at.set(id, j);
		nodes.set([a.x, a.y, 0, 0, 0, 0, 1, 1, a.size, 0], j);
		j += 10;
	});
	j = 0;
	graph.forEachEdge((_e, _a, s, t) => {
		const sj = at.get(s)!;
		const tj = at.get(t)!;
		nodes[sj + 6]++;
		nodes[tj + 6]++;
		edges.set([sj, tj, 1], j);
		j += 3;
	});
	return { nodes, edges };
}

/** Writes the worker's positions (x, y per node, in graph order) back to the graph. */
export function applyPositions(graph: BrainGraph, pos: Float32Array): void {
	let i = 0;
	graph.updateEachNodeAttributes((_id, a) => {
		a.x = pos[i++];
		a.y = pos[i++];
		return a;
	});
}
