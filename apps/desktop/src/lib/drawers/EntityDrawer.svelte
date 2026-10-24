<script lang="ts" module>
	import type { Entity, MemoryItem } from '../api';

	// Reopening an entity shows it at once, then refreshes.
	const cache = new Map<string, { e: Entity; mems: MemoryItem[] }>();
	/** Kinds in the order a drawer lists them: decisions first. */
	const ORDER = ['decision', 'fact', 'lesson', 'howto', 'preference', 'profile', 'focus', 'digest'];
</script>

<script lang="ts">
	import { onMount, tick, untrack } from 'svelte';
	import { api, call, qs, toProblem, type Problem } from '../api';
	import { normTask, type Task } from '../board';
	import History from '../components/History.svelte';
	import Icon from '../components/Icon.svelte';
	import { agentColor, ago, bytes, plural, stamp } from '../format';
	import { fileUrl, type Entry } from '../files';
	import { suite } from '../suite.svelte';

	let { id, label }: { id: string; label?: string } = $props();

	const cached = untrack(() => cache.get(id));
	let e = $state<Entity | null>(cached?.e ?? null);
	let mems = $state<MemoryItem[]>(cached?.mems ?? []);
	let tasks = $state<Task[] | null>(null);
	let files = $state<Entry[] | null>(null);
	let root = $state<string | null>(null);
	let problem = $state<Problem | null>(null);
	let tab = $state<'overview' | 'memories' | 'links' | 'history'>('overview');
	let editing = $state(false);
	let form = $state({ name: '', summary: '', status: '', importance: 3 });
	let saving = $state(false);

	const path = $derived(`/api/entities/${encodeURIComponent(id)}`);
	const project = $derived(e?.kind === 'project');
	const groups = $derived.by(() => {
		const by = new Map<string, MemoryItem[]>();
		for (const m of mems) by.set(m.kind, [...(by.get(m.kind) ?? []), m]);
		const rank = (k: string) => (ORDER.includes(k) ? ORDER.indexOf(k) : ORDER.length);
		return [...by.entries()].sort((a, b) => rank(a[0]) - rank(b[0]) || a[0].localeCompare(b[0]));
	});
	const recentFiles = $derived((files ?? []).filter((f) => f.kind !== 'dir').sort((a, b) => (b.modified ?? '').localeCompare(a.modified ?? '')).slice(0, 10));

	let measured = false;
	function ready() {
		if (measured) return;
		measured = true;
		tick().then(() => suite.drawerReady());
	}

	async function load() {
		try {
			const [ent, list] = await Promise.all([api<Entity>('GET', path), api<{ items: MemoryItem[] }>('GET', `/api/memories${qs({ entity: id, limit: 100 })}`)]);
			e = ent;
			mems = list.items;
			cache.set(id, { e: ent, mems: list.items });
			if (cache.size > 50) cache.delete(cache.keys().next().value!);
			problem = null;
			ready();
			if (ent.kind === 'project') loadProject(ent);
		} catch (err) {
			problem = toProblem(err);
		}
	}

	async function loadProject(ent: Entity) {
		const [t, f] = await Promise.all([
			api<{ tasks: Record<string, unknown>[] }>('GET', `/api/tasks${qs({ project: ent.id, status: 'open,in_progress,blocked', limit: 50 })}`).catch(() => null),
			api<{ entries: Entry[]; root: string }>('GET', fileUrl(ent.id)).catch(() => null)
		]);
		tasks = t ? t.tasks.map(normTask) : null;
		files = f ? f.entries : null;
		root = f?.entries.length ? f.root : null;
	}

	function startEdit(x: Entity) {
		form = { name: x.name, summary: x.summary, status: x.status ?? '', importance: x.importance };
		editing = true;
	}

	/** Sends only what the human changed, so an agent's change to the rest survives. */
	async function save(x: Entity) {
		const patch: Record<string, unknown> = {};
		if (form.name.trim() && form.name.trim() !== x.name) patch.name = form.name.trim();
		if (form.summary !== x.summary) patch.summary = form.summary;
		if (form.status.trim() !== (x.status ?? '')) patch.status = form.status.trim() || null;
		if (Number(form.importance) !== x.importance) patch.importance = Number(form.importance);
		if (!Object.keys(patch).length) return (editing = false);
		saving = true;
		if (await act('PATCH', path, patch, `Saved ${id}`)) editing = false;
		saving = false;
	}

	async function act(method: string, url: string, body: unknown, done: string): Promise<boolean> {
		try {
			await api(method, url, body);
			suite.toast(done);
			await load();
			return true;
		} catch (err) {
			suite.fail(err);
			return false;
		}
	}

	/** The old version as a new one: the daemon's revert, else the same fields written back. */
	async function restore(v: number) {
		try {
			await api('POST', `${path}/revert`, { version: v });
		} catch (err) {
			const p = toProblem(err);
			const old = e?.history.find((h) => h.version === v)?.data;
			if (!(p.status === 404 || p.status === 405) || !old) return suite.fail(p);
			try {
				await api('PATCH', path, { name: old.name, summary: old.summary, status: old.status ?? null, importance: old.importance, pinned: old.pinned });
			} catch (err2) {
				return suite.fail(err2);
			}
		}
		suite.toast(`Restored v${v} of ${id} as a new version`);
		await load();
	}

	async function openFolder(path: string) {
		try {
			await call('open_path', { path });
		} catch (err) {
			suite.fail(err);
		}
	}

	const sub = (other: string, title: string | null) => suite.openDrawer({ kind: other.startsWith('e') ? 'entity' : 'memory', id: other, label: title ?? undefined }, true);

	onMount(() => {
		if (e) ready();
		load();
	});

	$effect(() =>
		suite.onEventAny((ev) => {
			if (ev.type === 'event' && (ev.item === id || ('entity' in ev && ev.entity === id))) load();
		})
	);
</script>

{#if e}
	<div class="top">
		<span class="kind">{e.kind}</span>
		{#if e.status}<span class="status">{e.status}</span>{/if}
		<span class="muted small">version {e.version}</span>
		{#if e.pinned}<span class="flag pin">pinned</span>{/if}
		{#if e.source === 'untrusted'}<span class="flag review">untrusted</span>{/if}
	</div>
	<h2 class="title" tabindex="-1" data-drawer-title>{e.name}</h2>
	<div class="acts">
		<button type="button" class="btn md raised-btn" onclick={() => e && (editing ? (editing = false) : startEdit(e))}>{editing ? 'Cancel' : 'Edit'}</button>
		<button type="button" class="btn md warn" onclick={() => e && act('PATCH', path, { pinned: !e.pinned }, e.pinned ? `Unpinned ${id}` : `Pinned ${id}`)}>{e.pinned ? 'Unpin' : 'Pin'}</button>
		<button
			type="button"
			class="btn md outline"
			onclick={() => {
				// The id first: closing the drawer unmounts this, and `id` with it.
				suite.mapFocus = id;
				suite.closeDrawer();
				suite.view = 'map';
			}}><Icon name="map" size={14} />On the map</button
		>
	</div>

	<div class="tabs" role="tablist" aria-label="Entity views">
		<button type="button" role="tab" class="tab" aria-selected={tab === 'overview'} onclick={() => (tab = 'overview')}>Overview</button>
		<button type="button" role="tab" class="tab" aria-selected={tab === 'memories'} onclick={() => (tab = 'memories')}>Memories · {e.memories_total}</button>
		<button type="button" role="tab" class="tab" aria-selected={tab === 'links'} onclick={() => (tab = 'links')}>Links · {e.links.length}</button>
		<button type="button" role="tab" class="tab" aria-selected={tab === 'history'} onclick={() => (tab = 'history')}>History · {e.history.length + 1}</button>
	</div>

	{#if tab === 'overview'}
		{#if editing}
			<form
				class="form"
				onsubmit={(ev) => {
					ev.preventDefault();
					if (e) save(e);
				}}
			>
				<label class="field">Name <input class="input" bind:value={form.name} required /></label>
				<label class="field">Summary <textarea class="input" bind:value={form.summary} placeholder="What it is, in a few lines"></textarea></label>
				<div class="two">
					<label class="field">Status <input class="input" bind:value={form.status} placeholder="active, paused, done…" /></label>
					<label class="field"
						>Importance
						<select class="input" bind:value={form.importance}>
							{#each [1, 2, 3, 4, 5] as n (n)}<option value={n}>{n} of 5</option>{/each}
						</select>
					</label>
				</div>
				<div class="row-end">
					<button type="button" class="btn md outline" onclick={() => (editing = false)}>Cancel</button>
					<button type="submit" class="btn md primary" disabled={saving}>Save as version {e.version + 1}</button>
				</div>
			</form>
		{:else}
			<p class="text">{e.summary || 'No summary yet.'}</p>
			<dl class="dl">
				<div><dt>Created by</dt><dd><button type="button" class="link" onclick={() => e && suite.openDrawer({ kind: 'agent', id: e.created_by, label: e.created_by }, true)}>{e.created_by}</button></dd></div>
				<div><dt>Importance</dt><dd>{e.importance} of 5</dd></div>
				<div><dt>Created</dt><dd>{stamp(e.created_at)}</dd></div>
				<div><dt>Updated</dt><dd>{stamp(e.updated_at)} by {e.updated_by}</dd></div>
			</dl>
		{/if}

		{#if groups.length}
			<h3 class="sh">Decisions and memories</h3>
			{#each groups.slice(0, 2) as [kind, list] (kind)}
				<div class="group">
					<span class="kind {kind}">{kind}</span>
					{#each list.slice(0, 5) as m (m.id)}
						<button type="button" class="item" onclick={() => sub(m.id, m.title)}><span class="ellipsis">{m.title || m.snippet}</span><span class="faint small">{ago(m.updated_at, suite.now)}</span></button>
					{/each}
				</div>
			{/each}
			{#if mems.length > 5 || groups.length > 2}<button type="button" class="link small" onclick={() => (tab = 'memories')}>All {plural(e.memories_total, 'memory', 'memories')}</button>{/if}
		{/if}

		{#if project}
			<div class="shrow">
				<h3 class="sh">Open tasks</h3>
				<button
					type="button"
					class="btn sm outline"
					onclick={() => {
						suite.openTasks = id;
						suite.view = 'tasks';
						suite.closeDrawer();
					}}>Board</button
				>
			</div>
			{#each tasks ?? [] as t (t.id)}
				<div class="task">
					<span class="mono faint">{t.id}</span>
					<span class="ellipsis grow">{t.title}</span>
					{#if t.assignee}<span class="small" style:color={agentColor(t.assignee)}>{t.assignee}</span>{/if}
					<span class="badge">{t.status.replace('_', ' ')}</span>
				</div>
			{:else}
				<div class="muted small">{tasks === null ? 'Loading tasks…' : 'No open tasks.'}</div>
			{/each}

			<div class="shrow">
				<h3 class="sh">Files</h3>
				<button type="button" class="btn sm outline" onclick={() => e && suite.showFile(e.id)}>Browse</button>
				{#if root}<button type="button" class="btn sm outline" onclick={() => root && openFolder(root)}><Icon name="folder" size={14} />Open folder</button>{/if}
			</div>
			{#each recentFiles as f (f.path)}
				<button type="button" class="item" onclick={() => e && suite.showFile(e.id, f.path)}><span class="mono ellipsis">{f.path}</span><span class="faint small">{bytes(f.size)}</span></button>
			{:else}
				<div class="muted small">{files === null ? 'No workspace yet.' : 'The workspace is empty.'}</div>
			{/each}
		{/if}
	{:else if tab === 'memories'}
		{#each groups as [kind, list] (kind)}
			<div class="group">
				<span class="kind {kind}">{kind} · {list.length}</span>
				{#each list as m (m.id)}
					<button type="button" class="item" onclick={() => sub(m.id, m.title)}>
						<span class="ellipsis">{m.title || m.snippet}</span>
						<span class="faint small">{m.created_by} · {ago(m.updated_at, suite.now)}</span>
					</button>
				{/each}
			</div>
		{:else}
			<div class="empty">No memories filed under {e.name}.</div>
		{/each}
		{#if e.memories_total > mems.length}<div class="muted small">Showing the newest {mems.length}; search Memories for the rest.</div>{/if}
	{:else if tab === 'links'}
		<ul class="links">
			{#each e.links as l (l.id)}
				<li>
					<span class="mono faint">{l.id}</span>
					<span class="muted">{l.dir === 'in' ? `← ${l.rel}` : `${l.rel} →`}</span>
					{#if /^[me]\d+$/.test(l.other)}
						<button type="button" class="link ellipsis" onclick={() => sub(l.other, l.other_title)}>{l.other_title ?? l.other}</button>
					{:else}
						<span class="ellipsis">{l.other_title ?? l.other}</span>
					{/if}
				</li>
			{:else}
				<li class="empty">No links.</li>
			{/each}
		</ul>
	{:else}
		<History
			current={{ version: e.version, by: e.updated_by, at: e.updated_at, data: { name: e.name, summary: e.summary, status: e.status, importance: e.importance, pinned: e.pinned } }}
			history={e.history}
			fields={['name', 'summary', 'status', 'importance', 'pinned']}
			{restore}
		/>
	{/if}
{:else}
	<h2 class="title" tabindex="-1" data-drawer-title>{label ?? id}</h2>
	<div class="empty">{problem ? (problem.offline ? 'Start the daemon to open this.' : problem.message) : 'Loading…'}</div>
{/if}

<style>
	.top {
		display: flex;
		align-items: center;
		gap: 8px;
		flex-wrap: wrap;
	}

	.status {
		font-size: 11px;
		font-weight: 600;
		color: var(--running);
	}

	.small {
		font-size: 12px;
	}

	.flag {
		font-size: 11px;
		font-weight: 600;
	}

	.flag.pin {
		color: var(--warning);
	}

	.flag.review {
		color: var(--danger);
	}

	.title {
		margin: 10px 0 12px;
		font-size: 18px;
		font-weight: 600;
		line-height: 1.35;
		overflow-wrap: anywhere;
		outline: none;
	}

	.acts {
		display: flex;
		flex-wrap: wrap;
		gap: 6px;
		margin-bottom: 14px;
	}

	.tabs {
		margin-bottom: 14px;
	}

	.text {
		color: var(--text-2);
		white-space: pre-line;
		overflow-wrap: anywhere;
		margin-bottom: 14px;
	}

	.sh {
		font-size: 13px;
		font-weight: 600;
		margin: 18px 0 8px;
	}

	.shrow {
		display: flex;
		align-items: center;
		gap: 6px;
	}

	.shrow .sh {
		margin-right: auto;
	}

	.group {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		gap: 2px;
		margin-bottom: 10px;
	}

	.group .kind {
		margin-bottom: 4px;
	}

	.item {
		display: flex;
		align-items: center;
		gap: 10px;
		width: 100%;
		min-height: 32px;
		padding: 4px 8px;
		border: 0;
		border-radius: 6px;
		background: transparent;
		text-align: left;
		font-size: 13px;
		min-width: 0;
	}

	.item:hover {
		background: var(--raised);
	}

	.item .ellipsis {
		flex: 1;
	}

	.item .small {
		white-space: nowrap;
	}

	.task {
		display: flex;
		align-items: center;
		gap: 8px;
		min-height: 32px;
		padding: 4px 8px;
		font-size: 13px;
		min-width: 0;
	}

	.grow {
		flex: 1;
	}

	.badge {
		font-size: 11px;
		font-weight: 600;
		padding: 1px 7px;
		border-radius: 9px;
		background: var(--hover);
		color: var(--muted);
		white-space: nowrap;
	}

	.links {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 8px;
	}

	.links li {
		display: flex;
		gap: 10px;
		align-items: center;
		font-size: 13px;
		min-width: 0;
	}

	.form {
		display: flex;
		flex-direction: column;
		gap: 12px;
	}

	.two {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 12px;
	}

	.row-end {
		display: flex;
		justify-content: flex-end;
		gap: 8px;
	}
</style>
