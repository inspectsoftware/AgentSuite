import { describe, expect, it } from 'vitest';
import { group, leaseLeft, normTask, rebase, shift, taskIds, toForm } from './board';
import { parseArray, readArray, readKey, setArray } from './config';
import { changedFields, diff, lineDiff, sides, tokens, wordDiff, type Seg } from './diff';
import { buildTree, fileUrl, imageType, parents, slug, visibleRows } from './files';
import { build, dayRange, kindsOf, loadLayout, matches, neighbourhood, NO_FILTERS, nodeSize, placeNew, saveLayout, sync, visible, type GraphData } from './graph';
import { merge, parse, rank, score, type Item } from './palette';

const join = (segs: Seg[], skip: Seg['op']) =>
	segs
		.filter((s) => s.op !== skip)
		.map((s) => s.text)
		.join('');

describe('diff', () => {
	it('word diff keeps both texts and marks only the change', () => {
		const a = 'Sync is single-writer per device.';
		const b = 'Sync is single-writer per brain, always.';
		const segs = wordDiff(a, b);
		expect(join(segs, 'add')).toBe(a);
		expect(join(segs, 'del')).toBe(b);
		expect(segs.filter((s) => s.op === 'del').map((s) => s.text)).toEqual(['device']);
		expect(segs.filter((s) => s.op === 'add').map((s) => s.text)).toEqual(['brain, always']);
		expect(wordDiff('same', 'same')).toEqual([{ op: 'eq', text: 'same' }]);
		expect(wordDiff('', 'new')).toEqual([{ op: 'add', text: 'new' }]);
		expect(wordDiff('old', '')).toEqual([{ op: 'del', text: 'old' }]);
	});

	it('finds the shortest script for scattered edits and gives up cleanly past the cap', () => {
		const a = 'a b c d e f g'.split(' ');
		const b = 'a x c d y f g z'.split(' ');
		const segs = diff(a, b);
		expect(join(segs, 'add')).toBe(a.join(''));
		expect(join(segs, 'del')).toBe(b.join(''));
		expect(segs.filter((s) => s.op !== 'eq').length).toBe(5);
		const capped = diff(['p', 'q', 'r'], ['x', 'y', 'z'], 1);
		expect(capped).toEqual([
			{ op: 'del', text: 'pqr' },
			{ op: 'add', text: 'xyz' }
		]);
	});

	it('tokens split words, spaces and punctuation, unicode included', () => {
		expect(tokens('héllo, wörld  42')).toEqual(['héllo', ',', ' ', 'wörld', '  ', '42']);
	});

	it('line diff numbers both sides', () => {
		const rows = lineDiff('one\ntwo\nthree\n', 'one\n2\nthree\nfour\n');
		expect(rows.map((r) => [r.op, r.text, r.a, r.b])).toEqual([
			['eq', 'one', 1, 1],
			['del', 'two', 2, null],
			['add', '2', null, 2],
			['eq', 'three', 3, 3],
			['add', 'four', null, 4]
		]);
	});

	it('sides and changed fields', () => {
		const { before, after } = sides(wordDiff('a b', 'a c'));
		expect(before.map((s) => s.op)).toEqual(['eq', 'del']);
		expect(after.map((s) => s.op)).toEqual(['eq', 'add']);
		const ch = changedFields({ title: 'T', tags: ['x'], importance: 3, text: 'same' }, { title: 'T2', tags: ['x', 'y'], importance: 3, text: 'same' }, ['title', 'text', 'tags', 'importance']);
		expect(ch.map((c) => c.field)).toEqual(['title', 'tags']);
		// SQLite's 0/1 in a stored version equals the live row's false/true.
		expect(changedFields({ pinned: 0 }, { pinned: false }, ['pinned'])).toEqual([]);
		expect(changedFields({ pinned: 1 }, { pinned: false }, ['pinned'])[0].segs).toEqual([
			{ op: 'del', text: 'yes' },
			{ op: 'add', text: 'no' }
		]);
	});
});

describe('palette', () => {
	it('parses prefixes', () => {
		expect(parse('>snap')).toEqual({ mode: 'actions', q: 'snap' });
		expect(parse('  @ claude')).toEqual({ mode: 'agents', q: 'claude' });
		expect(parse('#AgentSuite')).toEqual({ mode: 'entities', q: 'AgentSuite' });
		expect(parse('?why did sync fail')).toEqual({ mode: 'ask', q: 'why did sync fail' });
		expect(parse('sync')).toEqual({ mode: 'all', q: 'sync' });
	});

	it('scores exact > prefix > word start > substring > fuzzy, none for no match', () => {
		const s = (t: string) => score('sync', t);
		expect(s('Sync')).toBeGreaterThan(s('Sync now'));
		expect(s('Sync now')).toBeGreaterThan(s('Device sync'));
		expect(s('Device sync')).toBeGreaterThan(s('Resync'));
		expect(s('Resync')).toBeGreaterThan(s('save your nice copy'));
		expect(s('save your nice copy')).toBeGreaterThan(0);
		expect(s('Snapshot now')).toBe(0);
		expect(s('Settings')).toBe(0);
		expect(score('', 'anything')).toBeGreaterThan(0);
	});

	it('ranks by score, keeps order on ties, and puts memories after strong local matches', () => {
		const items: Item[] = [
			{ kind: 'action', id: 'snapshot', label: 'Snapshot now' },
			{ kind: 'action', id: 'sync', label: 'Sync now', keywords: 'push pull git' },
			{ kind: 'entity', id: 'e1', label: 'AgentSuite', hint: 'project' },
			{ kind: 'agent', id: 'claude-code', label: 'claude-code' }
		];
		expect(rank(items, 'sync').map((i) => i.id)).toEqual(['sync']);
		expect(rank(items, 'now').map((i) => i.id)).toEqual(['sync', 'snapshot']);
		expect(rank(items, 'git').map((i) => i.id)).toEqual(['sync', 'e1']);
		expect(rank(items, '', 2).map((i) => i.id)).toEqual(['snapshot', 'sync']);
		const mems: Item[] = [{ kind: 'memory', id: 'm4', label: 'How sync works' }];
		const local = rank([...items, { kind: 'task', id: 'k1', label: 'Resync the mirror' }], 'sync');
		expect(merge(local, mems, 'sync').map((i) => i.id)).toEqual(['sync', 'm4', 'k1']);
	});
});

describe('task board', () => {
	const raw = [
		{ id: 'k3', title: 'Low', status: 'open', priority: 4 },
		{ id: 'k12', title: 'Urgent', status: 'open', priority: 1, project: 'AgentSuite', claimed_by: 'codex', claim_expires_at: '2026-10-24T10:30:00Z' },
		{ id: 'k2', title: 'Also urgent', status: 'open', priority: 1, project: { id: 'e1', name: 'AgentSuite' }, claim: { by: 'claude', session: 's4', expires_at: '2026-10-24T10:00:00Z' } },
		{ id: 'k5', title: 'Stuck', status: 'blocked', priority: 2, waits_for: ['k3'], depends_on: ['k3'] },
		{ id: 'k6', title: 'Gone', status: 'cancelled', priority: 2 }
	].map(normTask);

	it('normalizes both task shapes', () => {
		expect(raw[1]).toMatchObject({ project: { id: 'AgentSuite', name: 'AgentSuite' }, claim: { by: 'codex', expires_at: '2026-10-24T10:30:00Z' } });
		expect(raw[2]).toMatchObject({ project: { id: 'e1' }, claim: { by: 'claude', session: 's4' } });
		expect(raw[0]).toMatchObject({ claim: null, assignee: null, depends_on: [] });
	});

	it('groups by status, priority first then oldest, cancelled left out', () => {
		const g = group(raw);
		expect(g.open.map((t) => t.id)).toEqual(['k2', 'k12', 'k3']);
		expect(g.blocked.map((t) => t.id)).toEqual(['k5']);
		expect(g.in_progress).toEqual([]);
		expect(Object.values(g).flat().some((t) => t.id === 'k6')).toBe(false);
	});

	it('lease countdown, column moves and ids from text', () => {
		const now = new Date('2026-10-24T10:20:00Z').getTime();
		expect(leaseLeft(raw[1], now)).toBe(600);
		expect(leaseLeft(raw[2], now)).toBe(-1200);
		expect(leaseLeft(raw[0], now)).toBeNull();
		expect(shift('open', 1)).toBe('in_progress');
		expect(shift('open', -1)).toBe('open');
		expect(shift('done', 1)).toBe('done');
		expect(taskIds('k3, K12 k3 and m4')).toEqual(['k3', 'k12']);
	});

	it('rebases the edit form on a task an agent changed meanwhile', () => {
		const old = normTask({ id: 'k3', title: 'Fix login', body: 'old', status: 'open', priority: 3, version: 1 });
		const fresh = normTask({ id: 'k3', title: 'Fix login', body: 'agent body', status: 'in_progress', priority: 3, assignee: 'codex', version: 2 });
		const r = rebase({ ...toForm(old), title: 'Fix the login loop', status: 'blocked' }, old, fresh);
		// The human's edits stay; what only the agent changed is taken; both changed: the human's wins on Save.
		expect(r.form).toMatchObject({ title: 'Fix the login loop', body: 'agent body', status: 'blocked', assignee: 'codex', priority: 3 });
		expect(r.taken).toEqual(['details', 'assignee']);
		expect(r.clash).toEqual(['status']);
		expect(rebase(toForm(old), old, old)).toEqual({ form: toForm(old), taken: [], clash: [] });
	});
});

describe('files', () => {
	it('builds a sorted tree with implied folders', () => {
		const tree = buildTree([
			{ path: 'src/b.rs', kind: 'file', size: 2 },
			{ path: 'README.md', kind: 'file' },
			{ path: 'src\\a.rs', kind: 'file' },
			{ path: 'docs', kind: 'dir' },
			{ path: 'src/deep/x.txt', kind: 'file' }
		]);
		expect(tree.map((n) => n.name)).toEqual(['docs', 'src', 'README.md']);
		expect(tree[1].children.map((n) => n.path)).toEqual(['src/deep', 'src/a.rs', 'src/b.rs']);
		const rows = visibleRows(tree, new Set(['src']));
		expect(rows.map((r) => `${r.depth}:${r.node.name}`)).toEqual(['0:docs', '0:src', '1:deep', '1:a.rs', '1:b.rs', '0:README.md']);
		expect(parents('a/b/c.md')).toEqual(['a', 'a/b']);
	});

	it('encodes URLs, knows images and slugs like the daemon', () => {
		expect(fileUrl('Agent Suite', 'docs/a b#1.md')).toBe('/api/files/Agent%20Suite/docs/a%20b%231.md');
		expect(fileUrl('p')).toBe('/api/files/p');
		expect(imageType('x/Logo.PNG')).toBe('image/png');
		expect(imageType('icon.svg')).toBeNull();
		expect(slug('  Claude Code (Opus) ')).toBe('claude-code-opus');
		expect(slug('llama.cpp')).toBe('llama-cpp');
	});
});

describe('brain map graph', () => {
	const data: GraphData = {
		nodes: [
			{ id: 'e1', kind: 'project', label: 'AgentSuite', importance: 5, size: 18.5, agent: 'claude-code', updated_at: '2026-10-23T10:00:00Z' },
			{ id: 'e2', kind: 'person', label: 'Ana', importance: 3, size: 7.7, agent: 'human', updated_at: '2026-10-20T10:00:00Z' },
			{ id: 'e3', kind: 'topic', label: 'Sync', importance: 2, size: 4, agent: 'codex', updated_at: '2026-10-22T10:00:00Z' },
			{ id: 'e4', kind: 'topic', label: 'Island', importance: 1, size: 3, agent: 'codex', updated_at: '2026-10-01T10:00:00Z' },
			{ id: 'm9', kind: 'decision', label: 'Sync is single-writer', importance: 4, size: 2.6, agent: 'codex', updated_at: '2026-10-22T11:00:00Z' }
		],
		edges: [
			{ id: 'l1', src: 'e2', dst: 'e1', rel: 'part_of' },
			{ id: 'l2', src: 'e3', dst: 'e1', rel: 'relates_to' },
			{ id: 'm9>e3', src: 'm9', dst: 'e3', rel: 'about' },
			{ id: 'l4', src: 'e3', dst: 'e9', rel: 'dangling' },
			{ id: 'l5', src: 'e3', dst: 'e3', rel: 'self' }
		]
	};
	const color = (k: string, m: boolean) => (m ? `mem:${k}` : k);

	it('builds nodes and drops broken edges', () => {
		const { graph } = build(data, color);
		expect(graph.order).toBe(5);
		expect(graph.size).toBe(3);
		expect(graph.getNodeAttributes('m9')).toMatchObject({ memory: true, color: 'mem:decision' });
		expect(graph.getEdgeAttribute('m9>e3', 'filed')).toBe(true);
		expect(nodeSize(data.nodes[0])).toBeGreaterThan(nodeSize(data.nodes[1]));
		expect(nodeSize(data.nodes[4])).toBeLessThan(nodeSize(data.nodes[3]));
		expect(nodeSize({ ...data.nodes[0], size: 900 })).toBe(24);
		expect(nodeSize({ ...data.nodes[4], size: NaN })).toBe(2);
		expect(kindsOf(data)).toEqual(['topic', 'project', 'person', 'memory:decision']);
	});

	it('neighbourhoods, filters and focus', () => {
		const { graph } = build(data, color);
		expect([...neighbourhood(graph, 'e2', 1)].sort()).toEqual(['e1', 'e2']);
		expect([...neighbourhood(graph, 'e2', 2)].sort()).toEqual(['e1', 'e2', 'e3']);
		expect(visible(graph, NO_FILTERS)).toBeNull();
		expect([...visible(graph, { ...NO_FILTERS, kinds: ['topic'] })!].sort()).toEqual(['e3', 'e4']);
		expect([...visible(graph, { ...NO_FILTERS, kinds: ['memory'] })!]).toEqual(['m9']);
		expect([...visible(graph, { ...NO_FILTERS, agent: 'codex', from: '2026-10-02' })!].sort()).toEqual(['e3', 'm9']);
		expect([...visible(graph, { ...NO_FILTERS, to: '2026-10-20' })!].sort()).toEqual(['e2', 'e4']);
		expect([...visible(graph, { ...NO_FILTERS, project: 'e1', hops: 1 })!].sort()).toEqual(['e1', 'e2', 'e3']);
		expect([...visible(graph, { ...NO_FILTERS, kinds: ['topic'], focus: 'e3' })!].sort()).toEqual(['e3']);
		expect(matches(graph, 'sync')).toEqual(['e3', 'm9']);
	});

	it('date filters are local days', () => {
		// 01:30 local on the 24th is the 23rd in UTC east of Greenwich; 23:30 local on the 23rd is the 24th west of it.
		const early = new Date('2026-10-24T01:30').toISOString();
		const late = new Date('2026-10-23T23:30').toISOString();
		const { graph } = build({ nodes: [{ ...data.nodes[2], updated_at: early }, { ...data.nodes[3], updated_at: late }], edges: [] }, color);
		expect([...visible(graph, { ...NO_FILTERS, from: '2026-10-24' })!]).toEqual(['e3']);
		expect([...visible(graph, { ...NO_FILTERS, to: '2026-10-23' })!]).toEqual(['e4']);
		expect([...visible(graph, { ...NO_FILTERS, from: '2026-10-23', to: '2026-10-24' })!].sort()).toEqual(['e3', 'e4']);
		expect(dayRange({ from: '2026-10-24', to: '2026-10-24' })).toEqual({ since: new Date('2026-10-24T00:00').toISOString(), until: new Date('2026-10-25T00:00').toISOString() });
		expect(dayRange({ from: '', to: 'nonsense' })).toEqual({ since: '', until: '' });
	});

	it('syncs a live graph: adds, updates and drops', () => {
		const { graph } = build(data, color);
		const next: GraphData = {
			nodes: [...data.nodes.filter((n) => n.id !== 'e4'), { id: 'e5', kind: 'tool', label: 'New', importance: 1, size: 0, agent: null, updated_at: '' }].map((n) => (n.id === 'e2' ? { ...n, label: 'Ana B.' } : n)),
			edges: [...data.edges.filter((e) => e.id !== 'l1'), { id: 'l9', src: 'e5', dst: 'e1', rel: 'used_by' }]
		};
		expect(sync(graph, next, color)).toEqual(['e5']);
		expect(graph.hasNode('e4')).toBe(false);
		expect(graph.getNodeAttribute('e2', 'label')).toBe('Ana B.');
		expect(graph.hasEdge('l1')).toBe(false);
		expect(graph.hasEdge('l9')).toBe(true);
	});

	it('caches positions and places new nodes by a placed neighbour', () => {
		const first = build(data, color).graph;
		const cache = loadLayout(saveLayout(first));
		expect(cache.size).toBe(5);
		cache.delete('m9');
		const { graph, placed } = build(data, color, cache);
		expect(placed).toBe(4);
		const m = graph.getNodeAttributes('m9');
		const e = graph.getNodeAttributes('e3');
		expect(Math.hypot(m.x - e.x, m.y - e.y)).toBeLessThan((e.size + 4) * 2);
		expect(loadLayout('not json').size).toBe(0);
		expect(loadLayout(saveLayout(graph, new Map([['m77', [1, 2]]]))).get('m77')).toEqual([1, 2]);
		expect(loadLayout('{"e1":[1,"x"],"e2":[1,2]}').size).toBe(1);
	});

	it('seeds a first layout with hubs apart and leaves by their hub', () => {
		const nodes: GraphData['nodes'] = [];
		const edges: GraphData['edges'] = [];
		for (let h = 1; h <= 3; h++) {
			nodes.push({ id: `e${h}`, kind: 'project', label: `Hub ${h}`, importance: 5, size: 10, agent: null, updated_at: '' });
			if (h > 1) edges.push({ id: `h${h}`, src: `e${h}`, dst: 'e1', rel: 'relates_to' });
			for (let i = 0; i < 20; i++) {
				const id = `e${h * 100 + i}`;
				nodes.push({ id, kind: 'topic', label: id, importance: 1, size: 3, agent: null, updated_at: '' });
				edges.push({ id: `l${id}`, src: id, dst: `e${h}`, rel: 'part_of' });
			}
		}
		const { graph } = build({ nodes, edges }, color);
		const at = (id: string) => graph.getNodeAttributes(id);
		const dist = (a: string, b: string) => Math.hypot(at(a).x - at(b).x, at(a).y - at(b).y);
		expect(dist('e1', 'e2')).toBeGreaterThan(20);
		expect(dist('e2', 'e3')).toBeGreaterThan(20);
		for (let h = 1; h <= 3; h++)
			for (let i = 0; i < 20; i++) {
				const id = `e${h * 100 + i}`;
				const own = dist(id, `e${h}`);
				for (let o = 1; o <= 3; o++) if (o !== h) expect(own).toBeLessThan(dist(id, `e${o}`));
			}
		// A node added later with placed neighbours starts at their centre, not on the spiral.
		graph.addNode('e999', { ...at('e101'), x: 1e6, y: 1e6 });
		graph.addEdge('e999', 'e1');
		graph.addEdge('e999', 'e2');
		graph.addEdge('e999', 'e3');
		graph.addEdge('e999', 'e101');
		placeNew(graph, (id) => id === 'e999');
		expect(dist('e999', 'e1')).toBeLessThan(dist('e1', 'e2') + 200);
	});
});
