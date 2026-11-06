<script lang="ts" module>
	import type { GraphData } from '../graph';

	// The last answer survives switching views, so coming back paints at once (then refreshes).
	let lastData: GraphData | null = null;
	let lastAsked = '';
	// The whole brain did not fit the map (what the last unfiltered answer said).
	let lastCut = false;
	// Every agent and kind seen on the map: a filtered answer lacks the others, which the
	// human must still be able to pick.
	const seenAgents = new Set<string>();
	const seenKinds = new Set<string>();
</script>

<script lang="ts">
	import Sigma from 'sigma';
	import type { Settings } from 'sigma/settings';
	import type { NodeDisplayData, EdgeDisplayData } from 'sigma/types';
	import { onMount, untrack } from 'svelte';
	import { api, qs, toProblem, type Problem } from '../api';
	import Header from '../components/Header.svelte';
	import Icon from '../components/Icon.svelte';
	import ModeToggle from '../components/ModeToggle.svelte';
	import { agentColor, count, plural } from '../format';
	import {
		applyPositions,
		build,
		dayRange,
		kindsOf,
		loadLayout,
		matches,
		NO_FILTERS,
		placeNew,
		saveLayout,
		sync,
		toMatrices,
		visible,
		type BrainGraph,
		type EdgeAttrs,
		type Filters,
		type NodeAttrs
	} from '../graph';
	import { arrowNav } from '../keys';
	import { store } from '../store';
	import { suite } from '../suite.svelte';

	const LIMIT = 5000;
	const MAX = 50000;
	const KIND_VAR: Record<string, string> = { project: '--k-project', person: '--k-person', topic: '--k-topic', file: '--k-file', tool: '--k-tool', environment: '--k-environment' };
	const MEMORY_VAR: Record<string, string> = {
		decision: '--kind-decision-text',
		fact: '--kind-fact-text',
		lesson: '--kind-lesson-text',
		howto: '--kind-howto-text',
		preference: '--kind-core-text',
		profile: '--kind-core-text'
	};

	let memories = $state(store.get('map.memories') === '1');
	let limit = $state(LIMIT);
	let filters = $state<Filters>({ ...NO_FILTERS });
	let query = $state('');
	let data = $state.raw<GraphData | null>(lastData);
	/** The brain is bigger than the map: filters then go to the daemon, so what they ask for fits. */
	let cut = $state(lastCut);
	let loading = $state(false);
	let problem = $state<Problem | null>(null);
	let layoutRunning = $state(false);
	let selected = $state<string | null>(null);
	let hits = $state.raw<string[]>([]);
	let shownCount = $state(0);
	let container = $state<HTMLDivElement>();

	let graph = $state.raw<BrainGraph | null>(null);
	let sigma: Sigma<NodeAttrs, EdgeAttrs> | null = null;
	let worker: Worker | null = null;
	let shown: Set<string> | null = null;
	let lit: Set<string> | null = null;
	let hovered: string | null = null;
	const colors = new Map<string, string>();
	let reloadTimer: ReturnType<typeof setTimeout> | undefined;
	let searchTimer: ReturnType<typeof setTimeout> | undefined;
	let loadSeq = 0;

	const cacheKey = $derived(`map.layout:${suite.home}`);
	const kinds = $derived(data ? [...new Set([...kindsOf(data), ...seenKinds])].filter((k) => memories || !k.startsWith('memory')) : []);
	const agents = $derived(data ? [...new Set([...seenAgents, ...(filters.agent ? [filters.agent] : [])])].sort() : []);
	const projects = $derived(data ? data.nodes.filter((n) => n.kind === 'project').sort((a, b) => a.label.localeCompare(b.label)) : []);
	const filtered = $derived(JSON.stringify(filters) !== JSON.stringify({ ...NO_FILTERS, hops: filters.hops }));
	const labelOf = (id: string | null) => (id && graph?.hasNode(id) ? graph.getNodeAttribute(id, 'label') : (id ?? ''));

	/** A theme color by CSS variable name, read once per theme. */
	function css(name: string): string {
		let v = colors.get(name);
		if (!v) {
			v = getComputedStyle(document.documentElement).getPropertyValue(name).trim() || '#888888';
			colors.set(name, v);
		}
		return v;
	}

	const colorOf = (kind: string, memory: boolean) => css(memory ? (MEMORY_VAR[kind] ?? '--faint') : (KIND_VAR[kind] ?? '--muted'));
	const swatch = (k: string) => (k.startsWith('memory:') ? colorOf(k.slice(7), true) : colorOf(k, false));

	function nodeReducer(id: string, a: NodeAttrs): Partial<NodeDisplayData> {
		const d: Partial<NodeDisplayData> = { x: a.x, y: a.y, size: a.size, color: a.color, label: a.label };
		if (shown && !shown.has(id)) d.hidden = true;
		else if (lit && !lit.has(id)) {
			d.color = css('--border');
			d.label = null;
		} else if (lit) d.forceLabel = true;
		if (hovered && (id === hovered || graph?.areNeighbors(id, hovered))) d.forceLabel = true;
		if (id === selected) {
			d.highlighted = true;
			d.forceLabel = true;
		}
		return d;
	}

	function edgeReducer(id: string, a: EdgeAttrs): Partial<EdgeDisplayData> {
		const d: Partial<EdgeDisplayData> = { size: a.size, color: css(a.filed ? '--border' : '--line'), label: null };
		if (hovered && graph?.hasExtremity(id, hovered)) {
			d.color = css('--primary');
			d.size = 2;
			d.label = a.rel;
			d.forceLabel = true;
		} else if (lit) d.color = css('--border-soft');
		return d;
	}

	/** The hover box in the theme's colors (sigma's default is a white box). */
	const drawHover: Settings<NodeAttrs, EdgeAttrs>['defaultDrawNodeHover'] = (ctx, d, s) => {
		const label = d.label ?? '';
		ctx.font = `${s.labelWeight} ${s.labelSize}px ${s.labelFont}`;
		const w = ctx.measureText(label).width + 14;
		const h = s.labelSize + 10;
		ctx.fillStyle = css('--raised');
		ctx.strokeStyle = css('--line');
		ctx.lineWidth = 1;
		ctx.beginPath();
		ctx.arc(d.x, d.y, d.size + 3, 0, Math.PI * 2);
		ctx.fill();
		ctx.stroke();
		if (!label) return;
		ctx.beginPath();
		ctx.rect(Math.round(d.x + d.size + 6) + 0.5, Math.round(d.y - h / 2) + 0.5, Math.round(w), Math.round(h));
		ctx.fill();
		ctx.stroke();
		ctx.fillStyle = css('--text');
		ctx.fillText(label, d.x + d.size + 13, d.y + s.labelSize / 3);
	};

	function themed(): Partial<Settings<NodeAttrs, EdgeAttrs>> {
		return {
			labelColor: { color: css('--text-2') },
			edgeLabelColor: { color: css('--muted') },
			defaultDrawNodeHover: drawHover
		};
	}

	function mountSigma() {
		if (!container || !graph || sigma) return;
		performance.mark('map:sigma');
		const big = graph.size > 30000;
		sigma = new Sigma<NodeAttrs, EdgeAttrs>(graph, container, {
			...themed(),
			nodeReducer,
			edgeReducer,
			renderEdgeLabels: true,
			hideEdgesOnMove: big,
			labelFont: "'JetBrains Mono', ui-monospace, monospace",
			labelSize: 11,
			labelWeight: '400',
			edgeLabelFont: "'JetBrains Mono', ui-monospace, monospace",
			edgeLabelSize: 11,
			labelRenderedSizeThreshold: 7,
			zIndex: false
		});
		sigma.once('afterRender', () => performance.mark('map:painted'));
		sigma.on('enterNode', ({ node }) => hover(node));
		sigma.on('leaveNode', () => hover(null));
		sigma.on('clickNode', ({ node }) => open(node));
		sigma.on('doubleClickNode', (e) => {
			e.preventSigmaDefault();
			focusOn(e.node);
		});
		sigma.on('clickStage', () => select(null));
	}

	function hover(id: string | null) {
		if (!graph || !sigma) return;
		const prev = hovered;
		hovered = id;
		// Only the two nodes' neighbourhoods change: refresh just those.
		const nodes = new Set<string>();
		const edges = new Set<string>();
		for (const h of [prev, id]) {
			if (!h || !graph.hasNode(h)) continue;
			nodes.add(h);
			graph.forEachNeighbor(h, (n) => void nodes.add(n));
			graph.forEachEdge(h, (e) => void edges.add(e));
		}
		sigma.refresh({ partialGraph: { nodes: [...nodes], edges: [...edges] }, skipIndexation: true });
		if (container) container.style.cursor = id ? 'pointer' : '';
	}

	function select(id: string | null) {
		selected = id;
		sigma?.refresh({ skipIndexation: true });
	}

	function open(id: string) {
		select(id);
		const a = graph?.getNodeAttributes(id);
		suite.openDrawer({ kind: a?.memory ? 'memory' : 'entity', id, label: a?.label });
	}

	/** Moves the camera to a node (and opens it when asked). */
	function goTo(id: string, openIt = true) {
		if (!sigma || !graph?.hasNode(id)) return;
		if (shown && !shown.has(id)) filters = { ...NO_FILTERS, hops: filters.hops };
		const d = sigma.getNodeDisplayData(id);
		const cam = sigma.getCamera();
		if (d) cam.animate(aim(d.x, d.y, Math.min(cam.getState().ratio, 0.4), openIt), { duration: 350 });
		if (openIt) open(id);
		else select(id);
	}

	/**
	 * The camera that shows framed point (x, y) in the middle of the map, or, with a drawer
	 * opening (`drawer`), in the middle of the part the drawer leaves visible.
	 */
	function aim(x: number, y: number, ratio: number, drawer: boolean) {
		if (!sigma || !container || !drawer) return { x, y, ratio };
		const rect = container.getBoundingClientRect();
		const drawerLeft = innerWidth - Math.min(560, innerWidth - 260);
		const visible = Math.max(rect.width * 0.4, Math.min(rect.width, drawerLeft - rect.left));
		const state = { ...sigma.getCamera().getState(), x, y, ratio };
		const mid = sigma.viewportToFramedGraph({ x: rect.width / 2, y: rect.height / 2 }, { cameraState: state });
		const want = sigma.viewportToFramedGraph({ x: visible / 2, y: rect.height / 2 }, { cameraState: state });
		return { x: x + mid.x - want.x, y: y + mid.y - want.y, ratio };
	}

	function focusOn(id: string | null) {
		filters = { ...filters, focus: id };
		if (id) select(id);
		sigma?.getCamera().animatedReset({ duration: 300 });
	}

	function applyFilters() {
		if (!graph) return;
		shown = visible(graph, filters);
		shownCount = shown ? shown.size : graph.order;
		sigma?.refresh();
	}

	function searchNow() {
		hits = graph && query.trim() ? matches(graph, query, 200) : [];
		lit = hits.length || query.trim() ? new Set(hits) : null;
		sigma?.refresh({ skipIndexation: true });
	}

	function persist() {
		if (graph && suite.home) store.set(cacheKey, saveLayout(graph, loadLayout(store.get(cacheKey))));
	}

	function stopLayout(save = true) {
		worker?.terminate();
		worker = null;
		if (layoutRunning && save) persist();
		layoutRunning = false;
	}

	/** ForceAtlas2 in the worker for at most `ms`, positions streamed back as it runs. */
	function runLayout(ms = graph && graph.order > 10000 ? 12000 : 6000) {
		if (!graph) return;
		stopLayout(false);
		const g = graph;
		const { nodes, edges } = toMatrices(g);
		const w = new Worker(new URL('../fa2.worker.ts', import.meta.url), { type: 'module' });
		worker = w;
		layoutRunning = true;
		w.onmessage = (e: MessageEvent<{ pos: Float32Array; done: boolean }>) => {
			if (worker !== w || graph !== g) return;
			applyPositions(g, e.data.pos);
			if (e.data.done) stopLayout();
		};
		w.onerror = (e) => {
			stopLayout(false);
			suite.toast(`The layout stopped: ${e.message || 'worker error'}`, { error: true });
		};
		w.postMessage({ nodes, edges, ms }, [nodes.buffer, edges.buffer]);
	}

	/** Shows `d`: a new graph (positions from the cache), laid out only when much of it is new. */
	function show(d: GraphData) {
		stopLayout(false);
		const cache = loadLayout(store.get(cacheKey));
		const built = build(d, colorOf, cache);
		graph = built.graph;
		if (sigma) sigma.setGraph(graph);
		else mountSigma();
		applyFilters();
		searchNow();
		if (graph.order && built.placed < graph.order * 0.9) runLayout();
	}

	/** Brings new nodes in from the brain without redrawing the rest; new ones grow in place. */
	function merge(d: GraphData) {
		if (!graph) return show(d);
		const g = graph;
		const added = new Set(sync(g, d, colorOf));
		placeNew(g, (id) => added.has(id));
		applyFilters();
		if (!added.size) return;
		// New nodes grow in, unless motion is reduced.
		if (matchMedia('(prefers-reduced-motion: reduce)').matches) return persist();
		const target = new Map([...added].map((id) => [id, g.getNodeAttribute(id, 'size')]));
		const t0 = performance.now();
		const grow = () => {
			const t = Math.min(1, (performance.now() - t0) / 500);
			for (const [id, size] of target) if (g.hasNode(id)) g.setNodeAttribute(id, 'size', size * (0.2 + 0.8 * t));
			if (t < 1) requestAnimationFrame(grow);
			else persist();
		};
		grow();
	}

	/** What `/api/graph` is asked: once the map is cut, the filters too, so what the human wants fits. */
	function request(): string {
		const range = cut ? dayRange(filters) : { since: '', until: '' };
		return qs({
			memories,
			limit,
			kinds: cut ? filters.kinds.filter((k) => !k.startsWith('memory')).join(',') : '',
			agent: cut ? filters.agent : '',
			...range
		});
	}

	async function load(live = false) {
		const asked = request();
		const n = ++loadSeq;
		loading = !live;
		try {
			const r = await api<GraphData>('GET', `/api/graph${asked}`);
			if (n !== loadSeq) return;
			const same = asked === lastAsked && graph;
			// Only an unfiltered answer tells whether the whole brain fits; a filtered one that is cut means it does not.
			const unfiltered = asked === qs({ memories, limit });
			cut = lastCut = unfiltered ? !!r.truncated : cut || !!r.truncated;
			for (const x of r.nodes) if (x.agent) seenAgents.add(x.agent);
			for (const k of kindsOf(r)) seenKinds.add(k);
			lastData = data = r;
			lastAsked = asked;
			problem = null;
			if (live || same) merge(r);
			else show(r);
			// Learning that the map is cut (or no longer is) changes what the filters ask for.
			if (request() !== asked) return void load();
			takeFocus(true);
		} catch (e) {
			if (n === loadSeq) problem = toProblem(e);
		} finally {
			if (n === loadSeq) loading = false;
		}
	}

	/**
	 * Selects and centres what another view asked to see on the map ({@link suite.mapFocus}).
	 * `final`: the brain was just read, so a node still missing is not on the map at all.
	 */
	function takeFocus(final: boolean) {
		const id = suite.mapFocus;
		if (!id || !graph || !sigma) return;
		if (graph.hasNode(id)) goTo(id, false);
		else if (!final) return;
		else suite.toast(`${id} is not among the ${count(graph.order)} nodes on the map${cut ? ': filter by its kind or agent to bring it in' : ''}.`);
		suite.mapFocus = null;
	}

	function toggleMemories() {
		memories = !memories;
		store.set('map.memories', memories ? '1' : '0');
		load();
	}

	function setKind(k: string) {
		const on = filters.kinds.includes(k);
		filters = { ...filters, kinds: on ? filters.kinds.filter((x) => x !== k) : [...filters.kinds, k] };
	}

	function onkey(e: KeyboardEvent) {
		if (!sigma) return;
		const cam = sigma.getCamera();
		const st = cam.getState();
		const step = 0.12 * st.ratio;
		const moves: Record<string, [number, number]> = { ArrowLeft: [-step, 0], ArrowRight: [step, 0], ArrowUp: [0, step], ArrowDown: [0, -step] };
		if (moves[e.key]) cam.animate({ x: st.x + moves[e.key][0], y: st.y + moves[e.key][1] }, { duration: 120 });
		else if (e.key === '+' || e.key === '=') cam.animatedZoom({ duration: 160 });
		else if (e.key === '-' || e.key === '_') cam.animatedUnzoom({ duration: 160 });
		else if (e.key === '0') cam.animatedReset({ duration: 250 });
		else if (e.key === 'Enter' && selected) open(selected);
		else if (e.key.toLowerCase() === 'f' && selected) focusOn(selected);
		else if (e.key === 'Escape' && (filters.focus || selected)) {
			if (filters.focus) focusOn(null);
			else select(null);
		} else return;
		e.preventDefault();
	}

	onMount(() => {
		performance.mark('map:open');
		if (data) show(data);
		const resize = new ResizeObserver(() => sigma?.resize());
		if (container) resize.observe(container);
		return () => {
			resize.disconnect();
			stopLayout();
			clearTimeout(reloadTimer);
			sigma?.kill();
			sigma = null;
		};
	});

	$effect(() => {
		if (suite.online) untrack(() => load(!!graph));
	});

	// A filter changed: apply it, and ask the daemon again when that changes the request (the map
	// is cut, or a filter it was cut by went away). Not on mount, where the load above runs anyway.
	let lastFilters = untrack(() => JSON.stringify(filters));
	$effect(() => {
		const f = JSON.stringify(filters);
		untrack(() => {
			applyFilters();
			if (f !== lastFilters && request() !== lastAsked) load();
			lastFilters = f;
		});
	});

	// Another view asked to show a node (the entity drawer's "On the map").
	$effect(() => {
		if (suite.mapFocus) untrack(() => takeFocus(false));
	});

	// Agents keep writing: new entities, links and memories grow in, at most every 1.2 s from the
	// first change (a steady stream of writes cannot postpone it).
	$effect(() =>
		suite.onEventAny((e) => {
			if (e.type !== 'event' || !/^(memory|decision|entity|link)\./.test(e.event) || reloadTimer) return;
			reloadTimer = setTimeout(() => {
				reloadTimer = undefined;
				load(true);
			}, 1200);
		})
	);
</script>

<div class="view">
	<Header
		title="The Border"
		search={false}
		subtitle={data
			? `${plural(data.nodes.length, 'node', 'nodes')} · ${plural(data.edges.length, 'link', 'links')}${filtered && graph ? ` · ${count(shownCount)} shown` : ''}`
			: 'Entities, memories and how they link'}
	>
		<div class="search" role="search">
			<Icon name="search" stroke={2} />
			<label class="sr-only" for="map-search">Find on the map</label>
			<input
				id="map-search"
				type="search"
				placeholder="Find on the map"
				autocomplete="off"
				bind:value={query}
				oninput={() => {
					clearTimeout(searchTimer);
					searchTimer = setTimeout(searchNow, 120);
				}}
				onkeydown={(e) => {
					if (e.key === 'Enter' && hits[0]) goTo(hits[0]);
					else if (e.key === 'ArrowDown') {
						e.preventDefault();
						document.querySelector<HTMLButtonElement>('.hits .hit')?.focus();
					}
				}}
			/>
			{#if query.trim()}<span class="n">{hits.length >= 200 ? '200+' : hits.length}</span>{/if}
			{#if query.trim() && hits.length}
				<!-- ↑/↓ only move focus between the match buttons inside. -->
				<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
				<div class="hits" role="group" aria-label="Matches" onkeydown={(e) => arrowNav(e, '.hit')}>
					{#each hits.slice(0, 8) as id (id)}
						<button type="button" class="hit" onclick={() => goTo(id)}>
							<span class="sw" style:background={graph ? graph.getNodeAttribute(id, 'color') : ''}></span>
							<span class="ellipsis">{labelOf(id)}</span>
							<span class="mono faint">{id}</span>
						</button>
					{/each}
				</div>
			{/if}
		</div>
		<button type="button" class="btn" aria-pressed={memories} aria-label="Show memories" onclick={toggleMemories} title="Show memories as small nodes around their entity">
			<Icon name="memories" /><span class="lbl">{memories ? 'Hide memories' : 'Show memories'}</span>
		</button>
		<button type="button" class="btn" disabled={!graph} aria-label={layoutRunning ? 'Stop layout' : 'Lay out again'} title="Run the layout again" onclick={() => (layoutRunning ? stopLayout() : runLayout())}>
			{#if layoutRunning}<span class="spin"></span><span class="lbl">Stop layout</span>{:else}<Icon name="refresh" /><span class="lbl">Lay out again</span>{/if}
		</button>
		<ModeToggle />
	</Header>

	<div class="filters" role="group" aria-label="Filters">
		{#each kinds as k (k)}
			<button type="button" class="chip kchip" aria-pressed={filters.kinds.includes(k)} onclick={() => setKind(k)}>
				<span class="sw" style:background={swatch(k)}></span>{k.replace('memory:', '')}
			</button>
		{/each}
		<span class="sep" aria-hidden="true"></span>
		<label class="sel">
			<span class="sr-only">Agent</span>
			<select class="input" value={filters.agent} onchange={(e) => (filters = { ...filters, agent: e.currentTarget.value })}>
				<option value="">Any agent</option>
				{#each agents as a (a)}<option value={a}>{a}</option>{/each}
			</select>
		</label>
		<label class="date"><span>From</span><input class="input" type="date" value={filters.from} onchange={(e) => (filters = { ...filters, from: e.currentTarget.value })} /></label>
		<label class="date"><span>To</span><input class="input" type="date" value={filters.to} onchange={(e) => (filters = { ...filters, to: e.currentTarget.value })} /></label>
		<label class="sel">
			<span class="sr-only">Project neighbourhood</span>
			<select class="input" value={filters.project} onchange={(e) => (filters = { ...filters, project: e.currentTarget.value })}>
				<option value="">Whole brain</option>
				{#each projects as p (p.id)}<option value={p.id}>Around {p.label}</option>{/each}
			</select>
		</label>
		{#if filters.project}
			<label class="sel hops">
				<span class="sr-only">Hops</span>
				<select class="input" value={String(filters.hops)} onchange={(e) => (filters = { ...filters, hops: Number(e.currentTarget.value) })}>
					{#each [1, 2, 3] as h (h)}<option value={String(h)}>{h} hop{h > 1 ? 's' : ''}</option>{/each}
				</select>
			</label>
		{/if}
		{#if filters.focus}
			<button type="button" class="chip" aria-pressed="true" aria-label="Stop focusing on {labelOf(filters.focus)}" onclick={() => focusOn(null)}>
				<Icon name="focus" size={14} />{labelOf(filters.focus)} ×
			</button>
		{/if}
		{#if filtered}
			<button type="button" class="btn sm outline" onclick={() => (filters = { ...NO_FILTERS, hops: filters.hops })}>Clear filters</button>
		{/if}
	</div>

	{#if data && cut}
		<div class="note" role="status">
			<span
				>{data.truncated
					? `The map shows the ${count(data.nodes.length)} most important nodes of a bigger brain. Filters narrow what the daemon sends.`
					: 'The brain is bigger than the map: it shows what the filters let through.'}</span
			>
			{#if limit < MAX}<button type="button" class="btn sm outline" onclick={() => ((limit = MAX), load())}>Show up to {count(MAX)}</button>{/if}
		</div>
	{/if}

	<section class="stage grid-bg" aria-label="The Border as a graph">
		<!-- The canvas is mouse-first; the keys below and the search box make it usable without one. -->
		<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
		<div
			class="sigma"
			bind:this={container}
			tabindex="0"
			role="application"
			aria-label="The Border as a graph. Arrow keys pan, plus and minus zoom, 0 resets, Enter opens the selected node, F focuses on it, Escape clears. Use Find on the map to pick a node."
			onkeydown={onkey}
		></div>
		{#if !data || !data.nodes.length}
			<div class="empty overlay">
				{#if problem}{problem.offline ? 'Start the daemon to see The Border.' : problem.message}{:else if suite.online === false}Start the daemon to see The Border.{:else if loading || !data}Loading the map…{:else}Nothing to map yet: agents add entities and links as they work.{/if}
			</div>
		{/if}
		<div class="corner">
			{#if selected}
				<span class="ellipsis sel-name">{labelOf(selected)}</span>
				<button type="button" class="btn sm outline" onclick={() => selected && open(selected)}>Open</button>
				<button type="button" class="btn sm outline" onclick={() => focusOn(selected)}><Icon name="focus" size={14} />Focus</button>
			{/if}
			<button type="button" class="btn sm outline" aria-label="Zoom in" onclick={() => sigma?.getCamera().animatedZoom({ duration: 160 })}><Icon name="plus" size={14} /></button>
			<button type="button" class="btn sm outline" aria-label="Zoom out" onclick={() => sigma?.getCamera().animatedUnzoom({ duration: 160 })}>−</button>
			<button type="button" class="btn sm outline" onclick={() => sigma?.getCamera().animatedReset({ duration: 250 })}>Fit</button>
		</div>
		{#if filters.agent}
			<div class="agentnote"><span class="sw" style:background={agentColor(filters.agent)}></span>Written by {filters.agent}</div>
		{/if}
	</section>
</div>

<style>
	.view {
		display: flex;
		flex-direction: column;
		gap: 12px;
		height: 100%;
		min-height: 0;
	}

	.search {
		position: relative;
		display: flex;
		align-items: center;
		gap: 8px;
		background: var(--panel);
		border: 1px solid var(--line);
		padding: 0 10px;
		height: 36px;
		flex: 0 1 260px;
		min-width: 160px;
		color: var(--faint);
	}

	/* Below ~1100px of header the two map buttons keep only their icons (their titles say the rest). */
	@container (max-width: 1100px) {
		.lbl {
			display: none;
		}
	}

	.search:focus-within {
		border-color: var(--accent);
	}

	.search input {
		flex: 1;
		background: transparent;
		border: 0;
		color: var(--text);
		font-size: 13px;
		outline: none;
		min-width: 0;
	}

	.n {
		font-family: var(--font-mono);
		font-size: 11px;
		color: var(--faint);
	}

	.hits {
		position: absolute;
		top: 40px;
		left: -1px;
		right: -1px;
		z-index: 5;
		background: var(--raised);
		border: 1px solid var(--line);
		box-shadow: var(--shadow);
		padding: 4px 0;
		display: flex;
		flex-direction: column;
	}

	.hit {
		display: flex;
		align-items: center;
		gap: 8px;
		min-height: 32px;
		padding: 0 10px;
		border: 0;
		background: transparent;
		text-align: left;
		font-size: 13px;
		min-width: 0;
	}

	.hit:hover,
	.hit:focus-visible {
		background: var(--hover);
	}

	.hit .mono {
		margin-left: auto;
		font-size: 11px;
	}

	.filters {
		display: flex;
		flex-wrap: wrap;
		gap: 6px;
		align-items: center;
	}

	/* A kind chip's marker is the kind's own colour, not the chip's default square. */
	.kchip::before {
		display: none;
	}

	.sw {
		flex: 0 0 7px;
		width: 7px;
		height: 7px;
	}

	.sep {
		width: 1px;
		height: 20px;
		background: var(--line);
		margin: 0 4px;
	}

	.sel .input,
	.date .input {
		height: 28px;
		font-size: 12px;
	}

	.sel .input {
		width: auto;
		max-width: 200px;
	}

	.date {
		display: inline-flex;
		align-items: center;
		gap: 6px;
		font-family: var(--font-mono);
		font-size: 11px;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		color: var(--faint);
	}

	.date .input {
		width: 138px;
		padding: 0 8px;
	}

	.note {
		display: flex;
		align-items: center;
		gap: 10px;
		font-size: 12px;
		color: var(--warning);
		background: var(--warning-bg);
		border: 1px solid var(--warning-border);
		padding: 7px 12px;
	}

	.note .btn {
		margin-left: auto;
	}

	.stage {
		position: relative;
		flex: 1;
		/* Small enough that the head, filters and note leave it room above the dock at 960×640. */
		min-height: 120px;
		overflow: hidden;
		border: 1px solid var(--rule);
	}

	.sigma {
		position: absolute;
		inset: 0;
	}

	.sigma:focus-visible {
		outline-offset: -2px;
	}

	.overlay {
		position: absolute;
		inset: 50% auto auto 50%;
		translate: -50% -50%;
		background: var(--panel);
		pointer-events: none;
	}

	.corner {
		position: absolute;
		right: 12px;
		bottom: 12px;
		display: flex;
		align-items: center;
		gap: 6px;
		max-width: calc(100% - 24px);
	}

	.corner .btn {
		background: var(--panel);
		min-width: 28px;
	}

	.sel-name {
		font-size: 12px;
		background: var(--panel);
		border: 1px solid var(--line);
		padding: 5px 10px;
		max-width: 260px;
	}

	.agentnote {
		position: absolute;
		left: 12px;
		bottom: 12px;
		display: flex;
		align-items: center;
		gap: 8px;
		font-size: 12px;
		color: var(--muted);
		background: var(--panel);
		border: 1px solid var(--line);
		padding: 5px 10px;
	}

	.agentnote .sw {
		border-radius: 50%;
	}
</style>