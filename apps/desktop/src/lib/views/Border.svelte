<script lang="ts" module>
	import type { Agent } from '../api';
	import type { Camera } from '../border';
	import type { GraphData } from '../graph';

	// The last answers and the camera survive switching views: coming back paints at once.
	let lastAgents: Agent[] | null = null;
	let lastGraph: (GraphData & { total?: number }) | null = null;
	let lastCam: Camera | null = null;
</script>

<script lang="ts">
	import { onMount, untrack } from 'svelte';
	import { api, qs, toProblem, type Problem } from '../api';
	import { buildTerrain, clampCamera, fitCamera, landingXY, ownerAt, peakOrder, pick, sampleHeight, unprojectGround, type Terrain } from '../border';
	import { buildPaths, draw, readColors, type Colors, type Paths, type Placed, type Pulse } from '../borderDraw';
	import Header from '../components/Header.svelte';
	import Icon from '../components/Icon.svelte';
	import ModeToggle from '../components/ModeToggle.svelte';
	import { count, plural } from '../format';
	import { arrowNav } from '../keys';
	import { bare } from '../live';
	import { mosaic } from '../mosaic';
	import { store } from '../store';
	import { suite } from '../suite.svelte';

	const LIMIT = 4000;
	const still = matchMedia('(prefers-reduced-motion: reduce)').matches;

	let terrain = $state.raw<Terrain | null>(null);
	let agentRows = $state.raw<Agent[]>(lastAgents ?? []);
	let loading = $state(false);
	let problem = $state<Problem | null>(null);
	let selected = $state(-1);
	let hovered = $state(-1);
	/** The selected peak's project the keys stepped onto (↓/↑), as a pin index. */
	let pinFocus = $state(-1);
	let tip = $state<{ x: number; y: number; title: string; sub: string } | null>(null);
	let cam = $state.raw<Camera | null>(lastCam);
	let stage = $state<HTMLDivElement>();
	let canvas = $state<HTMLCanvasElement>();
	let hud = $state<HTMLElement>();
	/** The scale that fits the whole ground: zoom readouts are against it. */
	let base = $state(1);

	let ctx: CanvasRenderingContext2D | null = null;
	let colors: Colors | null = null;
	let paths: Paths | null = null;
	let placed: Placed | null = null;
	let w = 0;
	let h = 0;
	let dpr = 1;
	let raf = 0;
	let seq = 0;
	let hoverPoint = -1;
	let pulses: Pulse[] = [];
	let extra: { x: number; y: number; z: number }[] = [];
	let tween: { from: Camera; to: Camera; start: number } | null = null;
	let reloadTimer: ReturnType<typeof setTimeout> | undefined;
	const labels = new Map<number, HTMLElement>();

	const slotKey = $derived(`border.slots:${suite.home}`);
	const peaks = $derived(terrain?.peaks ?? []);
	const sel = $derived(selected >= 0 ? (peaks[selected] ?? null) : null);
	const rows = $derived(new Map(agentRows.map((a) => [a.id, a])));
	const memoriesAll = $derived(peaks.reduce((s, p) => s + p.memories, 0));
	const share = (i: number) => (memoriesAll ? peaks[i].memories / memoriesAll : 0);
	/** By memories, most first: the list, and the peaks that carry a label. */
	const ranked = $derived(peaks.map((_, i) => i).sort((a, b) => peaks[b].memories - peaks[a].memories || peaks[a].slot - peaks[b].slot));
	const labelled = $derived([...new Set([...ranked.slice(0, 12), ...(selected >= 0 ? [selected] : []), ...(hovered >= 0 ? [hovered] : [])])]);
	const selPins = $derived(terrain && sel ? terrain.pins.map((p, i) => ({ p, i })).filter(({ p }) => p.owners.includes(sel.id)) : []);
	const open = $derived(sel ? suite.sessions.filter((s) => s.agent === sel.id) : []);
	const lastCall = $derived(sel ? (open.find((s) => s.last_tool) ?? null) : null);
	const lastRow = $derived(sel && !lastCall ? (suite.rows.find((r) => r.agent === sel.id && !r.note) ?? null) : null);
	const subtitle = $derived(
		terrain && peaks.length
			? `${plural(peaks.length, 'agent', 'agents')} · ${count(memoriesAll)} memories · ${plural(terrain.pins.length, 'project', 'projects')} on the ridges`
			: 'Each agent a peak, its memories on the slopes, the projects on the ridges between them.'
	);
	const deg = (r: number) => `${Math.round((r * 180) / Math.PI)}°`;

	// ─── Data ────────────────────────────────────────────────────────────────────────────

	function slots(): Record<string, number> {
		try {
			return JSON.parse(store.get(slotKey) ?? '{}') as Record<string, number>;
		} catch {
			return {};
		}
	}

	async function load() {
		const n = ++seq;
		loading = !terrain;
		try {
			const [a, g] = await Promise.all([
				api<{ agents: Agent[] }>('GET', '/api/agents'),
				// Projects only on the entity side: the daemon fills the limit with entities first.
				api<GraphData & { total?: number }>('GET', `/api/graph${qs({ memories: true, kinds: 'project', limit: LIMIT })}`)
			]);
			if (n !== seq) return;
			lastAgents = agentRows = a.agents;
			lastGraph = g;
			problem = null;
			rebuild();
			takeFocus(true);
		} catch (e) {
			if (n === seq) problem = toProblem(e);
		} finally {
			if (n === seq) loading = false;
		}
	}

	function rebuild() {
		if (!lastAgents || !lastGraph) return;
		const keep = sel?.id ?? null;
		const t0 = performance.now();
		const t = buildTerrain(lastAgents, lastGraph, slots());
		performance.measure('border:build', { start: t0, end: performance.now() });
		if (suite.home) store.set(slotKey, JSON.stringify(t.slots));
		terrain = t;
		selected = keep ? t.peaks.findIndex((p) => p.id === keep) : -1;
		hovered = -1;
		pinFocus = -1;
		hoverPoint = -1;
		extra = [];
		if (w) base = fitCamera(t.grid, w, h).scale;
		if (!cam && w) cam = fitCamera(t.grid, w, h);
		repath();
	}

	function scheduleReload() {
		if (reloadTimer) return;
		reloadTimer = setTimeout(() => {
			reloadTimer = undefined;
			load();
		}, 1200);
	}

	/** A write by `agent` lands as a point (and a ripple) before the brain is read again. */
	function land(agent: string, item: string | null, entity: string | null) {
		const t = terrain;
		const p = t?.peaks.find((x) => x.id === agent);
		if (!t || !p || !item || p.amp === 0) return;
		const pin = entity ? (t.pins.find((x) => x.id === entity) ?? null) : null;
		const [x, y] = landingXY(p, pin, item);
		const z = sampleHeight(t, x, y);
		extra = [...extra, { x, y, z }];
		if (!still) pulses.push({ x, y, z, start: performance.now(), ms: 1200, bad: false });
		request();
	}

	/** A failed call flashes red on its agent's summit. */
	function flash(agent: string) {
		const t = terrain;
		const p = t?.peaks.find((x) => x.id === agent);
		if (!t || !p || still) return;
		pulses.push({ x: p.x, y: p.y, z: p.amp > 0 ? sampleHeight(t, p.x, p.y) : 0, start: performance.now(), ms: 1500, bad: true });
		request();
	}

	// ─── Drawing ─────────────────────────────────────────────────────────────────────────

	function repath() {
		if (terrain) paths = buildPaths(terrain, selected, hovered);
		request();
	}

	function request() {
		if (!raf) raf = requestAnimationFrame(frame);
	}

	function frame() {
		raf = 0;
		if (!ctx || !terrain || !paths || !colors || !cam || !w) return;
		const now = performance.now();
		if (tween) {
			const k = Math.min(1, (now - tween.start) / 320);
			const e = 1 - (1 - k) ** 3;
			const { from: a, to: b } = tween;
			cam = { ...b, cx: a.cx + (b.cx - a.cx) * e, cy: a.cy + (b.cy - a.cy) * e, scale: a.scale + (b.scale - a.scale) * e };
			if (k >= 1) tween = null;
		}
		pulses = pulses.filter((p) => now - p.start < p.ms);
		placed = draw(ctx, {
			t: terrain,
			cam,
			w,
			h,
			dpr,
			paths,
			colors,
			selected,
			hovered,
			hoverPoint,
			hoverPin: pinFocus,
			extra,
			pulses,
			now,
			dimmed: suite.online === false
		});
		lastCam = cam;
		// Labels sit on their stems, inside the stage (a label hangs up from its point). One that
		// would cover another climbs above it, and its stem grows to follow.
		const W = w / dpr;
		const H = h / dpr;
		const taken: [number, number, number, number][] = [];
		const order = [...labels.keys()].sort((a, b) => Number(b === selected) - Number(a === selected) || (peaks[b]?.memories ?? 0) - (peaks[a]?.memories ?? 0));
		ctx.lineWidth = Math.max(1, Math.round(dpr));
		for (const i of order) {
			const el = labels.get(i)!;
			if (i * 2 + 1 >= placed.summits.length) continue;
			const lw = el.offsetWidth;
			const lh = el.offsetHeight;
			const sx = placed.summits[i * 2];
			const top = placed.summits[i * 2 + 1];
			const clampX = (v: number) => Math.max(lw / 2 + 6, Math.min(W - lw / 2 - 6, v));
			let x = clampX(sx);
			let y = Math.max(lh + 6, Math.min(H - 6, top));
			for (let k = 0; k < 8; k++) {
				const hit = taken.find(([bx, by, bw, bh]) => x - lw / 2 < bx + bw && x + lw / 2 > bx && y - lh < by + bh && y > by);
				if (!hit) break;
				const up = Math.max(lh + 6, hit[1] - 4);
				if (up < y - 0.5) {
					y = up;
					continue;
				}
				// At the stage's top: step aside, to whichever side is nearer its stem.
				const left = hit[0] - lw / 2 - 6;
				const right = hit[0] + hit[2] + lw / 2 + 6;
				x = clampX(Math.abs(left - sx) <= Math.abs(right - sx) && left - lw / 2 >= 6 ? left : right);
			}
			taken.push([x - lw / 2, y - lh, lw, lh]);
			el.style.transform = `translate(${x}px, ${y}px)`;
			if (y < top - 1 || Math.abs(x - sx) > 0.5) {
				// A leader from the stem's top to the label that had to move.
				ctx.strokeStyle = i === selected ? colors.lit : colors.dim;
				ctx.beginPath();
				ctx.moveTo(Math.round(sx * dpr) + 0.5, top * dpr);
				ctx.lineTo(Math.round(x * dpr) + 0.5, y * dpr);
				ctx.stroke();
			}
		}
		if (hud && placed.box) {
			const [x, y, bw] = placed.box;
			const right = x + bw + 14;
			const left = x - 14 - hud.offsetWidth;
			const hx = right + hud.offsetWidth < W - 8 || left < 8 ? Math.min(right, W - hud.offsetWidth - 8) : left;
			hud.style.transform = `translate(${hx}px, ${Math.max(8, Math.min(H - hud.offsetHeight - 8, y))}px)`;
		}
		if (tween || pulses.length) request();
	}

	/** Registers a label (peak `i`) for the frame to place on its stem. */
	function label(el: HTMLElement, i: number) {
		labels.set(i, el);
		request();
		return {
			update(n: number) {
				if (labels.get(i) === el) labels.delete(i);
				i = n;
				labels.set(i, el);
				request();
			},
			destroy() {
				if (labels.get(i) === el) labels.delete(i);
			}
		};
	}

	function size() {
		if (!stage || !canvas) return;
		dpr = devicePixelRatio || 1;
		const r = stage.getBoundingClientRect();
		canvas.width = Math.max(1, Math.round(r.width * dpr));
		canvas.height = Math.max(1, Math.round(r.height * dpr));
		w = canvas.width;
		h = canvas.height;
		ctx = canvas.getContext('2d', { alpha: false });
		if (terrain) base = fitCamera(terrain.grid, w, h).scale;
		if (!cam && terrain) cam = fitCamera(terrain.grid, w, h);
		request();
	}

	// ─── Selection and the camera ────────────────────────────────────────────────────────

	function select(i: number) {
		if (i === selected) return;
		selected = i;
		pinFocus = -1;
		repath();
	}

	function hover(i: number) {
		if (i === hovered) return;
		hovered = i;
		repath();
	}

	function fit() {
		if (!terrain || !w) return;
		glide(fitCamera(terrain.grid, w, h));
	}

	function glide(to: Camera) {
		if (!cam || still) cam = to;
		else tween = { from: cam, to, start: performance.now() };
		request();
	}

	/** Centres peak `i` in the part of the stage a drawer leaves visible. */
	function aim(i: number) {
		const p = terrain?.peaks[i];
		if (!p || !cam || !stage) return;
		const rect = stage.getBoundingClientRect();
		const drawerLeft = innerWidth - Math.min(560, innerWidth - 260);
		const visible = Math.max(rect.width * 0.4, Math.min(rect.width, drawerLeft - rect.left));
		const at = { ...cam, cx: p.x, cy: p.y };
		const d = (w / 2 - (visible / 2) * dpr) as number;
		const [gx, gy] = unprojectGround(at, w, h, w / 2 + d, h / 2);
		glide({ ...at, cx: gx, cy: gy });
	}

	function openPeak(i: number) {
		const p = terrain?.peaks[i];
		if (!p) return;
		select(i);
		aim(i);
		suite.openDrawer({ kind: 'agent', id: p.id, label: p.id });
	}

	function openPin(i: number) {
		const p = terrain?.pins[i];
		if (p) suite.openDrawer({ kind: 'entity', id: p.id, label: p.label });
	}

	/** What another view asked to see: a project or memory on the terrain, else the 2D graph. */
	function takeFocus(final: boolean) {
		const id = suite.mapFocus;
		const t = terrain;
		if (!id || !t) return;
		const pin = t.pins.findIndex((p) => p.id === id);
		const pt = t.points.findIndex((p) => p.id === id);
		if (pin >= 0) {
			select(t.peaks.findIndex((p) => p.id === t.pins[pin].owners[0]));
			pinFocus = pin;
		} else if (pt >= 0) {
			select(t.points[pt].peak);
			hoverPoint = pt;
		} else if (final) {
			// Not on the terrain (a person, a topic): the graph shows every entity.
			suite.setMapMode('2d');
			return;
		} else return;
		suite.mapFocus = null;
		repath();
	}

	// ─── Pointer and keys ────────────────────────────────────────────────────────────────

	let drag: { x: number; y: number; from: Camera; moved: boolean; pan: boolean } | null = null;

	const local = (e: MouseEvent): [number, number] => {
		const r = canvas!.getBoundingClientRect();
		return [e.clientX - r.left, e.clientY - r.top];
	};

	/** What is under (px, py): a memory, a project, else a peak (its stem, or the ground it owns). */
	function under(px: number, py: number): { point: number; pin: number; peak: number } {
		const t = terrain;
		if (!t || !placed || !cam) return { point: -1, pin: -1, peak: -1 };
		const point = pick(placed.points, px, py, 5);
		if (point >= 0) return { point, pin: -1, peak: t.points[point].peak };
		const pin = pick(placed.pins, px, py, 8);
		if (pin >= 0) return { point: -1, pin, peak: -1 };
		let peak = pick(placed.summits, px, py, 18);
		if (peak < 0) peak = pick(placed.bases, px, py, 14);
		if (peak < 0) {
			const [gx, gy] = unprojectGround(cam, w, h, px * dpr, py * dpr);
			peak = ownerAt(t, gx, gy);
		}
		return { point: -1, pin: -1, peak };
	}

	function down(e: PointerEvent) {
		if (!cam) return;
		canvas?.setPointerCapture(e.pointerId);
		const [x, y] = local(e);
		drag = { x, y, from: cam, moved: false, pan: e.shiftKey || e.button !== 0 };
		tween = null;
	}

	function move(e: PointerEvent) {
		const [px, py] = local(e);
		if (drag && cam) {
			const dx = px - drag.x;
			const dy = py - drag.y;
			if (!drag.moved && Math.hypot(dx, dy) > 3) drag.moved = true;
			if (!drag.moved) return;
			tip = null;
			if (drag.pan) {
				const a = unprojectGround(drag.from, w, h, drag.x * dpr, drag.y * dpr);
				const b = unprojectGround(drag.from, w, h, px * dpr, py * dpr);
				cam = { ...drag.from, cx: drag.from.cx - (b[0] - a[0]), cy: drag.from.cy - (b[1] - a[1]) };
			} else cam = clampCamera({ ...drag.from, yaw: drag.from.yaw - dx * 0.008, pitch: drag.from.pitch + dy * 0.006 });
			request();
			return;
		}
		const u = under(px, py);
		const t = terrain;
		if (u.point !== hoverPoint) {
			hoverPoint = u.point;
			request();
		}
		if (u.pin !== pinFocus && (u.pin >= 0 || pinFocus >= 0)) {
			pinFocus = u.pin;
			request();
		}
		hover(u.peak);
		if (t && u.point >= 0) {
			const p = t.points[u.point];
			tip = { x: px, y: py, title: p.label || p.id, sub: `${p.kind} · ${p.id} · importance ${p.importance} · by ${t.peaks[p.peak].id}` };
		} else if (t && u.pin >= 0) {
			const p = t.pins[u.pin];
			tip = { x: px, y: py, title: p.label, sub: `project · ${plural(p.count, 'memory', 'memories')} by ${p.owners.join(', ')}` };
		} else tip = null;
		if (canvas) canvas.style.cursor = u.point >= 0 || u.pin >= 0 || u.peak >= 0 ? 'pointer' : 'grab';
	}

	function up(e: PointerEvent) {
		const d = drag;
		drag = null;
		if (!d || d.moved) return;
		const [px, py] = local(e);
		const u = under(px, py);
		const t = terrain;
		if (!t) return;
		if (u.point >= 0) {
			select(u.peak);
			const p = t.points[u.point];
			suite.openDrawer({ kind: 'memory', id: p.id, label: p.label });
		} else if (u.pin >= 0) openPin(u.pin);
		else if (u.peak >= 0 && u.peak === selected) openPeak(u.peak);
		else select(u.peak);
	}

	function leave() {
		if (drag) return;
		tip = null;
		hoverPoint = -1;
		hover(-1);
	}

	function wheel(e: WheelEvent) {
		if (!cam) return;
		e.preventDefault();
		const [px, py] = local(e);
		const next = clampCamera({ ...cam, scale: cam.scale * Math.exp(-e.deltaY * 0.0015) });
		// The ground under the pointer stays under it.
		const a = unprojectGround(cam, w, h, px * dpr, py * dpr);
		const b = unprojectGround(next, w, h, px * dpr, py * dpr);
		tween = null;
		cam = { ...next, cx: next.cx + a[0] - b[0], cy: next.cy + a[1] - b[1] };
		request();
	}

	function zoom(f: number) {
		if (cam) glide(clampCamera({ ...cam, scale: cam.scale * f }));
	}

	function onkey(e: KeyboardEvent) {
		const t = terrain;
		if (!t || !cam) return;
		if (e.shiftKey && e.key.startsWith('Arrow')) {
			const turn: Record<string, [number, number]> = { ArrowLeft: [0.12, 0], ArrowRight: [-0.12, 0], ArrowUp: [0, 0.08], ArrowDown: [0, -0.08] };
			const [dy, dp] = turn[e.key];
			cam = clampCamera({ ...cam, yaw: cam.yaw + dy, pitch: cam.pitch + dp });
			request();
		} else if ((e.key === 'ArrowRight' || e.key === 'ArrowLeft') && t.peaks.length) {
			const order = peakOrder(t.peaks, cam);
			const at = order.indexOf(selected);
			const next = at < 0 ? 0 : (at + (e.key === 'ArrowRight' ? 1 : order.length - 1)) % order.length;
			select(order[next]);
		} else if (e.key === 'ArrowDown' && selPins.length) {
			const at = selPins.findIndex((x) => x.i === pinFocus);
			pinFocus = selPins[(at + 1) % selPins.length].i;
			request();
		} else if (e.key === 'ArrowUp' && pinFocus >= 0) {
			const at = selPins.findIndex((x) => x.i === pinFocus);
			pinFocus = at > 0 ? selPins[at - 1].i : -1;
			request();
		} else if (e.key === 'Enter' && pinFocus >= 0) openPin(pinFocus);
		else if (e.key === 'Enter' && selected >= 0) openPeak(selected);
		else if (e.key === '+' || e.key === '=') zoom(1.25);
		else if (e.key === '-' || e.key === '_') zoom(0.8);
		else if (e.key === '0') fit();
		else if (e.key.toLowerCase() === 't') suite.setMapMode('2d');
		else if (e.key === 'Escape' && (pinFocus >= 0 || selected >= 0)) {
			if (pinFocus >= 0) pinFocus = -1;
			else select(-1);
			request();
		} else return;
		e.preventDefault();
	}

	// ─── Life cycle ──────────────────────────────────────────────────────────────────────

	onMount(() => {
		if (stage) colors = readColors(stage);
		size();
		if (lastAgents && lastGraph) rebuild();
		const ro = new ResizeObserver(() => size());
		if (stage) ro.observe(stage);
		// A move to a screen with another scale changes the pixel ratio but not the size.
		let mq = matchMedia(`(resolution: ${devicePixelRatio}dppx)`);
		const onDpr = () => {
			size();
			mq.removeEventListener('change', onDpr);
			mq = matchMedia(`(resolution: ${devicePixelRatio}dppx)`);
			mq.addEventListener('change', onDpr);
		};
		mq.addEventListener('change', onDpr);
		return () => {
			ro.disconnect();
			mq.removeEventListener('change', onDpr);
			cancelAnimationFrame(raf);
			clearTimeout(reloadTimer);
		};
	});

	$effect(() => {
		if (suite.online) untrack(() => load());
		else untrack(() => request());
	});

	$effect(() => {
		if (suite.mapFocus) untrack(() => takeFocus(false));
	});

	$effect(() =>
		suite.onEventAny((e) => {
			if (e.type === 'event' && /^(memory|decision|entity|link)\./.test(e.event)) {
				if (e.event === 'memory.created' || e.event === 'decision.made') land(e.agent, e.item, e.entity ?? null);
				scheduleReload();
			} else if (e.type === 'call' && !e.ok && e.agent) flash(e.agent);
			else if (e.type === 'session') scheduleReload();
		})
	);
</script>

<div class="view">
	<Header title="The Border" {subtitle}>
		<ModeToggle />
	</Header>

	<section class="stage grid-bg" aria-label="The Border">
		<!-- The canvas is pointer-first; the keys and the list of peaks make it usable without one. -->
		<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
		<div
			class="canvas"
			bind:this={stage}
			tabindex="0"
			role="application"
			aria-label="The Border. Left and right arrows walk the peaks, down and up step through the selected peak's projects, Enter opens, Shift and the arrows turn the view, plus and minus zoom, 0 fits, T shows the graph, Escape clears."
			onkeydown={onkey}
		>
			<canvas bind:this={canvas} aria-hidden="true" onpointerdown={down} onpointermove={move} onpointerup={up} onpointerleave={leave} onwheel={wheel} oncontextmenu={(e) => e.preventDefault()}></canvas>

			{#if terrain}
				{#each labelled as i (peaks[i]?.id ?? i)}
					{@const p = peaks[i]}
					{#if p}
						<div class="plabel" class:on={i === selected} class:hot={i === hovered} use:label={i}>
							{#if i === selected}
								<button type="button" class="step" aria-label="Previous peak" tabindex="-1" onclick={() => onkey(new KeyboardEvent('keydown', { key: 'ArrowLeft' }))}><svg viewBox="0 0 10 6" aria-hidden="true"><path d="M5 0L10 6H0z" /></svg></button>
							{/if}
							<span class="share">{share(i).toFixed(2)}</span>
							{#if i === selected}
								<button type="button" class="step" aria-label="Next peak" tabindex="-1" onclick={() => onkey(new KeyboardEvent('keydown', { key: 'ArrowRight' }))}><svg viewBox="0 0 10 6" aria-hidden="true"><path d="M0 0H10L5 6z" /></svg></button>
							{/if}
							<span class="pname">{p.id}</span>
						</div>
					{/if}
				{/each}
			{/if}

			{#if sel && terrain}
				{#key sel.id}
					<aside class="hudbox" bind:this={hud} use:mosaic aria-label="{sel.id} on The Border">
						<div class="hh">
							<span class="hname">{sel.id}</span>
							{#if sel.tag === 'human'}<span class="tag">Human</span>{:else if sel.tag === 'key'}<span class="tag">Key</span>{:else if !sel.registered}<span class="tag">Unregistered</span>{/if}
						</div>
						<dl class="readout">
							<div><dt>Model</dt><dd>{sel.model ?? rows.get(sel.id)?.model ?? '—'}</dd></div>
							<div><dt>Memories</dt><dd>{sel.atLeast ? '≥ ' : ''}{count(sel.memories)} <span class="faint">({share(selected).toFixed(2)})</span></dd></div>
							<div><dt>Sessions</dt><dd>{open.length} open{rows.get(sel.id) ? ` · ${count(rows.get(sel.id)!.sessions_total)} total` : ''}</dd></div>
							<div><dt>Calls</dt><dd>{open.length ? `${count(open.reduce((s, x) => s + x.calls, 0))} · ${plural(open.reduce((s, x) => s + x.writes, 0), 'write', 'writes')} (open)` : '—'}</dd></div>
							<div><dt>Last</dt><dd class="ellipsis">{lastCall ? `${lastCall.last_tool} ${bare(lastCall.last_tool ?? '', lastCall.last_summary ?? '')}` : lastRow ? `${lastRow.tool} ${lastRow.summary}` : '—'}</dd></div>
							<div><dt>Projects</dt><dd>{selPins.length}</dd></div>
						</dl>
						<button type="button" class="btn sm" onclick={() => openPeak(selected)}><Icon name="open" size={13} />Open agent</button>
					</aside>
				{/key}
			{/if}

			{#if tip}
				<div class="tip" style:transform="translate({tip.x + 14}px, {tip.y + 14}px)" role="tooltip">
					<div class="tt ellipsis">{tip.title}</div>
					<div class="ts hud">{tip.sub}</div>
				</div>
			{/if}

			{#if terrain && cam}
				<div class="corner tl hud" aria-hidden="true">
					<span>Peaks {peaks.length}</span>
					<span>Pts {count(terrain.points.length)}{terrain.truncated && suite.status ? ` / ${count(suite.status.memories)}` : ''}</span>
					{#if terrain.truncated}<span class="tag">Sampled</span>{/if}
					{#if terrain.orphans}<span>{terrain.orphans} without author</span>{/if}
					{#if suite.online === false}<span class="tag bad">Offline</span>{/if}
				</div>
				<div class="corner tr hud" aria-hidden="true">
					<span>Yaw {deg(cam.yaw)}</span><span>Pitch {deg(cam.pitch)}</span><span>Zoom {(cam.scale / base).toFixed(1)}×</span>
				</div>
			{/if}

			{#if !terrain || !peaks.length}
				<div class="empty overlay">
					{#if problem}{problem.offline ? 'Start the daemon to see The Border.' : problem.message}{:else if suite.online === false}Start the daemon to see The Border.{:else if loading || !terrain}Surveying the ground…{:else}<span class="tag">No terrain</span> No agent has written a memory yet: each one that does rises here as a peak.{/if}
				</div>
			{/if}

			<div class="corner br">
				<button type="button" class="btn sm" aria-label="Zoom in" onclick={() => zoom(1.25)}><Icon name="plus" size={13} /></button>
				<button type="button" class="btn sm" aria-label="Zoom out" onclick={() => zoom(0.8)}>−</button>
				<button type="button" class="btn sm" onclick={fit}>Fit</button>
			</div>
		</div>

		{#if peaks.length}
			<!-- The peaks as a list: the way in without a pointer, and for screen readers. -->
			<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
			<ol class="peaks" aria-label="Peaks, most memories first" onkeydown={(e) => arrowNav(e, '.peak')}>
				{#each ranked as i (peaks[i].id)}
					{@const p = peaks[i]}
					<li>
						<button type="button" class="peak" class:on={i === selected} aria-current={i === selected ? 'true' : undefined} onfocus={() => select(i)} onmouseenter={() => hover(i)} onmouseleave={() => hover(-1)} onclick={() => openPeak(i)}>
							<span class="sq"></span>
							<span class="nm ellipsis">{p.id}</span>
							{#if p.tag}<span class="faint hud">{p.tag}</span>{/if}
							<span class="ct hud">{p.atLeast ? '≥' : ''}{count(p.memories)}</span>
						</button>
						{#if i === selected && selPins.length}
							<ul class="pins">
								{#each selPins.slice(0, 6) as { p: pin, i: k } (pin.id)}
									<li>
										<button type="button" class="pin" class:on={k === pinFocus} onclick={() => openPin(k)}>
											<span class="ellipsis">{pin.label}</span><span class="hud">{pin.count}</span>
										</button>
									</li>
								{/each}
							</ul>
						{/if}
					</li>
				{/each}
			</ol>
		{/if}
		<div class="sr-only" aria-live="polite">{sel ? `${sel.id}: ${plural(sel.memories, 'memory', 'memories')}, ${plural(selPins.length, 'project', 'projects')}` : ''}</div>
	</section>
</div>

<style>
	.view {
		display: flex;
		flex-direction: column;
		gap: 16px;
		height: 100%;
		min-height: 0;
	}

	.stage {
		position: relative;
		flex: 1;
		min-height: 0;
		border: 1px solid var(--rule);
		overflow: hidden;
	}

	.canvas {
		position: absolute;
		inset: 0;
		outline: none;
	}

	.canvas:focus-visible {
		box-shadow: inset 0 0 0 1px var(--accent);
	}

	canvas {
		display: block;
		width: 100%;
		height: 100%;
		cursor: grab;
		touch-action: none;
	}

	canvas:active {
		cursor: grabbing;
	}

	/* Labels ride on their stems: the frame sets translate(x, y) to the stem's top. */
	.plabel {
		position: absolute;
		left: 0;
		top: 0;
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 2px;
		translate: -50% -100%;
		pointer-events: none;
		font-family: var(--font-mono);
		font-size: 11px;
		letter-spacing: 0.04em;
		color: var(--faint);
		white-space: nowrap;
		will-change: transform;
	}

	.plabel.hot,
	.plabel.on {
		color: var(--text);
	}

	/* A backing of the ground, so the dots of the terrain behind do not run through the text. */
	.share,
	.pname {
		background: color-mix(in srgb, var(--ground) 82%, transparent);
	}

	.share {
		font-variant-numeric: tabular-nums;
		padding: 1px 5px;
	}

	.plabel.on .share {
		background: var(--accent);
		color: var(--on-accent);
		font-weight: 500;
	}

	.pname {
		order: -1;
		padding: 0 4px 2px;
	}

	.plabel.on .pname {
		color: var(--accent);
	}

	.step {
		pointer-events: auto;
		width: 18px;
		height: 12px;
		padding: 2px 4px;
		border: 0;
		background: transparent;
		color: var(--accent);
		display: grid;
		place-items: center;
	}

	.step svg {
		width: 10px;
		height: 6px;
		fill: currentColor;
	}

	.step:hover {
		color: var(--text);
	}

	/* The selected peak's readouts, beside its frame. */
	.hudbox {
		position: absolute;
		left: 0;
		top: 0;
		width: 268px;
		padding: 12px 14px 14px;
		background: var(--panel);
		border: 1px solid var(--line);
		display: flex;
		flex-direction: column;
		gap: 10px;
		z-index: 3;
	}

	.hh {
		display: flex;
		align-items: center;
		gap: 8px;
	}

	.hname {
		font-size: 17px;
		font-weight: 400;
		letter-spacing: -0.01em;
		color: var(--accent);
	}

	.readout {
		margin: 0;
		display: grid;
		gap: 5px;
	}

	.readout div {
		display: grid;
		grid-template-columns: 74px minmax(0, 1fr);
		gap: 8px;
		align-items: baseline;
	}

	.readout dt {
		font-family: var(--font-mono);
		font-size: 11px;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		color: var(--faint);
	}

	.readout dd {
		margin: 0;
		font-size: 12.5px;
		color: var(--text);
		font-variant-numeric: tabular-nums;
		min-width: 0;
	}

	.hudbox .btn {
		align-self: flex-start;
	}

	.tip {
		position: absolute;
		left: 0;
		top: 0;
		max-width: 320px;
		padding: 7px 9px;
		background: var(--raised);
		border: 1px solid var(--line);
		pointer-events: none;
		z-index: 4;
		box-shadow: var(--shadow);
	}

	.tt {
		font-size: 13px;
	}

	.ts {
		text-transform: none;
		letter-spacing: 0.02em;
		margin-top: 2px;
	}

	.corner {
		position: absolute;
		display: flex;
		align-items: center;
		gap: 14px;
		z-index: 2;
	}

	.corner.tl {
		top: 12px;
		left: 14px;
	}

	.corner.tr {
		top: 12px;
		right: 14px;
	}

	.corner.br {
		right: 12px;
		bottom: 12px;
		gap: 6px;
	}

	.corner.br .btn {
		background: var(--panel);
	}

	.overlay {
		position: absolute;
		inset: 50% auto auto 50%;
		translate: -50% -50%;
		max-width: 460px;
		background: var(--panel);
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 10px;
		line-height: 1.6;
	}

	/* The list of peaks, bottom left, over the ground. */
	.peaks {
		position: absolute;
		left: 12px;
		bottom: 12px;
		width: 204px;
		max-height: min(42%, 300px);
		overflow-y: auto;
		margin: 0;
		padding: 4px 0;
		list-style: none;
		background: var(--panel);
		border: 1px solid var(--rule);
		z-index: 2;
	}

	.peak,
	.pin {
		width: 100%;
		display: flex;
		align-items: center;
		gap: 9px;
		min-height: 30px;
		padding: 0 10px;
		border: 0;
		background: transparent;
		color: var(--muted);
		text-align: left;
		font-size: 12.5px;
	}

	.peak:hover,
	.pin:hover {
		background: var(--raised);
		color: var(--text);
	}

	.peak.on {
		color: var(--text);
		background: var(--selected);
	}

	.sq {
		flex: none;
		width: 7px;
		height: 7px;
		background: var(--control);
	}

	.peak.on .sq {
		background: var(--accent);
	}

	.nm {
		flex: 1;
		min-width: 0;
	}

	.ct {
		color: var(--muted);
	}

	.pins {
		list-style: none;
		margin: 0 0 4px;
		padding: 0;
	}

	.pin {
		min-height: 26px;
		padding-left: 26px;
		font-size: 12px;
		justify-content: space-between;
	}

	.pin.on {
		color: var(--k-tool);
	}

	@media (prefers-reduced-motion: reduce) {
		.plabel {
			will-change: auto;
		}
	}
</style>
