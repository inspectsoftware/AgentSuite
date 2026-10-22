<script lang="ts" module>
	import type { Memory } from '../api';

	type Form = { title: string; text: string; kind: string; tags: string; importance: number; entity: string; pinned: boolean };

	function blank(): Form {
		return { title: '', text: '', kind: 'fact', tags: '', importance: 3, entity: '', pinned: false };
	}

	// The open memory, and an edit of it in progress, survive switching views.
	let lastSelected: string | null = null;
	/** The memory as it was when Edit was clicked; `form` is diffed against it, not against newer versions. */
	let base = $state<Memory | null>(null);
	let form = $state<Form>(blank());
</script>

<script lang="ts">
	import { tick, untrack } from 'svelte';
	import { api, qs, toProblem, type MemoryItem, type Problem, type Ref } from '../api';
	import Dialog from '../components/Dialog.svelte';
	import Icon from '../components/Icon.svelte';
	import { ago, count, sid, stamp } from '../format';
	import { arrowNav } from '../keys';
	import { WRITE_TOOLS } from '../live';
	import { suite } from '../suite.svelte';

	const KINDS: [string, string][] = [
		['all', 'All'],
		['decision', 'Decisions'],
		['fact', 'Facts'],
		['lesson', 'Lessons'],
		['howto', 'How-tos'],
		['preference', 'Preferences'],
		['profile', 'Profile'],
		['focus', 'Focus'],
		['digest', 'Digests']
	];
	const EDITABLE = KINDS.slice(1).map(([k]) => k);

	let query = $state('');
	let kind = $state('all');
	let flagged = $state(false);
	let deleted = $state(false);
	let entity = $state<Ref | null>(null);
	let items = $state<MemoryItem[]>([]);
	let mode = $state<string | null>(null);
	let next = $state<string | null>(null);
	let loading = $state(false);
	let problem = $state<Problem | null>(null);
	let stale = $state(false);

	let selected = $state<string | null>(null);
	let detail = $state<Memory | null>(null);
	let detailProblem = $state<Problem | null>(null);
	let tab = $state<'details' | 'history' | 'links'>('details');

	const editing = $derived(!!base && base.id === selected);
	let creating = $state(false);
	let newForm = $state<Form>(blank());
	let saving = $state(false);

	let searchEl = $state<HTMLInputElement>();
	let timer: ReturnType<typeof setTimeout> | undefined;
	let loadSeq = 0;

	async function load(more = false) {
		const seq = ++loadSeq;
		loading = true;
		try {
			const path = `/api/memories${qs({ query: query.trim(), kind: kind === 'all' ? '' : kind, flagged, deleted, entity: entity?.id, limit: 50, cursor: more ? next : null })}`;
			const r = await api<{ items: MemoryItem[]; mode?: string; next_cursor: string | null }>('GET', path);
			if (seq !== loadSeq) return;
			// Offset pages overlap when memories change in between; a repeated id would break the keyed list.
			const seen = new Set(more ? items.map((x) => x.id) : []);
			items = more ? [...items, ...r.items.filter((x) => !seen.has(x.id))] : r.items;
			mode = r.mode ?? null;
			next = r.next_cursor;
			problem = null;
			stale = false;
		} catch (e) {
			if (seq === loadSeq) problem = toProblem(e);
		} finally {
			if (seq === loadSeq) loading = false;
		}
	}

	async function select(id: string) {
		if (selected === id && detail) return;
		if (base && base.id !== id) {
			if (dirty && !(await suite.confirm({ title: `Discard your changes to ${base.id}?`, confirm: 'Discard', danger: true }))) return;
			base = null;
		}
		selected = lastSelected = id;
		tab = 'details';
		await reload();
	}

	async function reload() {
		if (!selected) return;
		const id = selected;
		try {
			const m = await api<Memory>('GET', `/api/memories/${encodeURIComponent(id)}`);
			if (selected === id) {
				detail = m;
				detailProblem = null;
			}
		} catch (e) {
			detail = null;
			detailProblem = toProblem(e);
		}
	}

	/** One write, then fresh detail and list; `done` is the toast. */
	async function act(method: string, path: string, body: unknown, done: string, undo?: () => void) {
		try {
			await api(method, path, body);
			suite.toast(done, undo ? { action: { label: 'Undo', run: undo } } : {});
			await Promise.all([reload(), load()]);
			return true;
		} catch (e) {
			suite.fail(e);
			return false;
		}
	}

	const path = (id: string) => `/api/memories/${encodeURIComponent(id)}`;

	async function forget(m: Memory) {
		const a = await suite.confirm({
			title: `Forget ${m.id}?`,
			body: 'It leaves search and briefings. You can restore it from Forgotten until it is purged.',
			confirm: 'Forget',
			danger: true,
			input: { label: 'Reason (kept in the history)', placeholder: 'outdated' }
		});
		if (a) act('DELETE', `${path(m.id)}${qs({ reason: a.value })}`, null, `Forgot ${m.id}`, () => act('POST', `${path(m.id)}/restore`, null, `Restored ${m.id}`));
	}

	function startEdit(m: Memory) {
		base = $state.snapshot(m);
		form = {
			title: m.title ?? '',
			text: m.text,
			kind: m.kind,
			tags: m.tags.join(', '),
			importance: m.importance,
			entity: m.entity?.name ?? '',
			pinned: m.pinned
		};
	}

	const tagList = (s: string) =>
		s
			.split(',')
			.map((t) => t.trim())
			.filter(Boolean);

	/** The fields the human changed since Edit, so an agent's newer change to the others is kept. */
	function changes(): Record<string, unknown> {
		const patch: Record<string, unknown> = {};
		const m = base;
		if (!m) return patch;
		if (form.title.trim() !== (m.title ?? '')) patch.title = form.title.trim();
		if (form.text !== m.text) patch.text = form.text;
		if (form.kind !== m.kind) patch.kind = form.kind;
		if (tagList(form.tags).join(',') !== m.tags.join(',')) patch.tags = tagList(form.tags);
		if (Number(form.importance) !== m.importance) patch.importance = Number(form.importance);
		if (form.entity.trim() !== (m.entity?.name ?? '')) patch.entity = form.entity.trim() || null;
		if (form.pinned !== m.pinned) patch.pinned = form.pinned;
		return patch;
	}

	const dirty = $derived(Object.keys(changes()).length > 0);

	async function saveEdit(id: string) {
		const patch = changes();
		if (!Object.keys(patch).length) return (base = null);
		saving = true;
		if (await act('PATCH', path(id), patch, `Saved ${id}`)) base = null;
		saving = false;
	}

	async function create() {
		const form = newForm;
		if (!form.text.trim()) return;
		saving = true;
		try {
			const body: Record<string, unknown> = { text: form.text.trim(), kind: form.kind, importance: Number(form.importance), pinned: form.pinned };
			if (form.title.trim()) body.title = form.title.trim();
			if (tagList(form.tags).length) body.tags = tagList(form.tags);
			if (form.entity.trim()) body.entity = form.entity.trim();
			const r = await api<{ id: string }>('POST', '/api/memories', body);
			creating = false;
			suite.toast(`Saved ${r.id}`);
			await load();
			selected = null;
			select(r.id);
		} catch (e) {
			suite.fail(e);
		} finally {
			saving = false;
		}
	}

	function setFilter(change: () => void) {
		change();
		load();
	}

	// The global search (Ctrl+K, the terminal's `search`) hands over here.
	$effect(() => {
		const s = suite.search;
		if (!s) return;
		suite.search = null; // run once, not again each time this view opens
		untrack(() => {
			query = s.query;
			flagged = !!s.flagged;
			kind = 'all';
			deleted = false;
			entity = null;
			load();
		});
		tick().then(() => searchEl?.focus());
	});

	$effect(() => {
		const id = suite.openMemory;
		if (!id) return;
		suite.openMemory = null;
		untrack(() => select(id));
	});

	$effect(() => {
		if (!suite.online) return;
		untrack(() => {
			load();
			if (lastSelected && !selected) select(lastSelected);
		});
	});

	// Agents keep writing: refresh the open memory, and offer to refresh the list.
	$effect(() =>
		suite.onEventAny((e) => {
			if (e.type !== 'event' && e.type !== 'call') return;
			if (e.type === 'event' && !e.event.startsWith('memory.')) return;
			if (e.type === 'call' && !WRITE_TOOLS.has(e.tool)) return;
			if (e.type === 'event' && e.item === selected) reload();
			stale = true;
		})
	);

	const flaggedRef = $derived(detail?.review?.match(/\bm\d+\b/)?.[0] ?? null);
	/** An agent's change to a pinned or human-written memory, saved aside for the human. */
	const proposal = $derived(!!flaggedRef && /^proposed change/.test(detail?.review ?? ''));

	/** Writes the proposal's content into the memory it proposes to change, then forgets the proposal. */
	async function apply(m: Memory, target: string) {
		const patch = { ...(m.title ? { title: m.title } : {}), text: m.text, kind: m.kind, tags: m.tags };
		if (!(await act('PATCH', path(target), patch, `Applied ${m.id} to ${target}`))) return;
		if (await act('DELETE', `${path(m.id)}${qs({ reason: `applied to ${target}` })}`, null, `Applied ${m.id} to ${target}`)) select(target);
	}
</script>

<div class="view">
	<header class="head">
		<div class="titles">
			<h1>Memories</h1>
			<div class="sub">
				{suite.status ? `${count(suite.status.memories)} memories · ${count(suite.status.entities)} entities · every change versioned` : 'Every change versioned'}
			</div>
		</div>
		<form class="search" role="search" onsubmit={(e) => (e.preventDefault(), clearTimeout(timer), load())}>
			<Icon name="search" stroke={2} />
			<label class="sr-only" for="memory-search">Search memories</label>
			<input
				id="memory-search"
				data-search
				type="search"
				placeholder="Search memories"
				autocomplete="off"
				bind:this={searchEl}
				bind:value={query}
				oninput={() => {
					clearTimeout(timer);
					timer = setTimeout(() => load(), 220);
				}}
			/>
			{#if query.trim() && mode}<span class="mode" class:kw={mode !== 'hybrid'}>{mode}</span>{/if}
		</form>
		<button
			type="button"
			class="btn primary"
			disabled={!suite.online}
			onclick={() => {
				newForm = blank();
				creating = true;
			}}><Icon name="plus" stroke={2.2} />New memory</button
		>
	</header>

	<div class="chips" role="group" aria-label="Filters">
		{#each KINDS as [id, label] (id)}
			<button type="button" class="chip" aria-pressed={kind === id} onclick={() => setFilter(() => (kind = id))}>{label}</button>
		{/each}
		<span class="sep" aria-hidden="true"></span>
		<button type="button" class="chip" aria-pressed={flagged} onclick={() => setFilter(() => (flagged = !flagged))}>Needs review</button>
		<button type="button" class="chip" aria-pressed={deleted} onclick={() => setFilter(() => (deleted = !deleted))}>Forgotten</button>
		{#if entity}
			<button type="button" class="chip" aria-pressed="true" aria-label="Remove the entity filter {entity.name}" onclick={() => setFilter(() => (entity = null))}>
				{entity.name ?? entity.id} ×
			</button>
		{/if}
	</div>

	<div class="cols">
		<section aria-label="Results" class="panel results">
			{#if stale}
				<button type="button" class="stale" onclick={() => load()}><Icon name="refresh" size={14} />New changes · Refresh</button>
			{/if}
			<div class="list" onkeydown={(e) => arrowNav(e, '.mrow')} role="presentation">
				{#each items as m (m.id)}
					<button type="button" class="mrow" aria-current={selected === m.id} onclick={() => select(m.id)} onfocus={() => base || select(m.id)}>
						<div class="r1">
							<span class="mono faint">{m.id}</span>
							<span class="kind {m.kind}">{m.kind}</span>
							{#if m.pinned}<span class="flag pin">pinned</span>{/if}
							{#if m.review}<span class="flag review">needs review</span>{/if}
							{#if m.source === 'untrusted'}<span class="flag review">untrusted</span>{/if}
							{#if m.deleted_at}<span class="flag faint">forgotten</span>{/if}
							<span class="when">{ago(m.updated_at, suite.now)}</span>
						</div>
						<div class="title">{m.title || m.snippet}</div>
						{#if query.trim() && m.snippet && m.snippet !== m.title}<div class="snip">{m.snippet}</div>{/if}
						<div class="by">{m.created_by}{m.entity?.name ? ` · ${m.entity.name}` : ''}</div>
					</button>
				{:else}
					<div class="empty">
						{#if problem}{problem.offline ? 'Start the daemon to see memories.' : problem.message}{:else if suite.online === false}Start the daemon to see memories.{:else if loading}Loading…{:else if query.trim()}No memory matches "{query.trim()}".{:else}No memories here yet.{/if}
					</div>
				{/each}
				{#if next}
					<button type="button" class="btn md outline more" disabled={loading} onclick={() => load(true)}>Load more</button>
				{/if}
			</div>
		</section>

		<section aria-label="Memory detail" class="panel detail">
			{#if detail}
				{@const m = detail}
				<div class="dh">
					<span class="mono muted">{m.id}</span>
					<span class="kind {m.kind}">{m.kind}</span>
					<span class="muted small">version {m.version}</span>
					<div class="acts">
						{#if m.deleted_at}
							<button type="button" class="btn md raised-btn" onclick={() => act('POST', `${path(m.id)}/restore`, null, `Restored ${m.id}`)}>Restore</button>
						{:else}
							<button type="button" class="btn md raised-btn" onclick={() => (editing ? (base = null) : startEdit(m))}>{editing ? 'Cancel' : 'Edit'}</button>
							<button type="button" class="btn md warn" onclick={() => act('PATCH', path(m.id), { pinned: !m.pinned }, m.pinned ? `Unpinned ${m.id}` : `Pinned ${m.id}`)}
								>{m.pinned ? 'Unpin' : 'Pin'}</button
							>
							<button type="button" class="btn md danger" onclick={() => forget(m)}>Forget</button>
						{/if}
					</div>
				</div>
				<h2 class="mtitle">{m.title}</h2>
				{#if m.review}
					<div class="note warn-note">
						<span><strong>Needs review:</strong> {m.review}</span>
						<span class="note-acts">
							{#if flaggedRef}<button type="button" class="btn sm outline" onclick={() => select(flaggedRef)}>Open {flaggedRef}</button>{/if}
							{#if proposal && flaggedRef}
								<!-- Applying would turn untrusted text into the human's own, served in briefings. -->
								{#if m.source !== 'untrusted'}<button type="button" class="btn sm outline" onclick={() => apply(m, flaggedRef)}>Apply to {flaggedRef}</button>{/if}
								<button type="button" class="btn sm outline" onclick={() => act('DELETE', `${path(m.id)}${qs({ reason: 'proposal discarded' })}`, null, `Discarded ${m.id}`)}>Discard</button>
							{:else}
								<button type="button" class="btn sm outline" onclick={() => act('PATCH', path(m.id), { review: null }, `Cleared the flag on ${m.id}`)}>Looks right, clear flag</button>
							{/if}
						</span>
					</div>
				{/if}
				{#if m.source === 'untrusted'}
					<div class="note danger-note">Saved from untrusted content (a web page, a file). Shown as plain text; it never enters briefings.</div>
				{/if}
				{#if m.deleted_at}
					<div class="note">Forgotten {ago(m.deleted_at, suite.now)} by {m.deleted_by ?? '?'}{m.deleted_reason ? `: ${m.deleted_reason}` : ''}.</div>
				{/if}
				<div class="tabs" role="tablist" aria-label="Memory views">
					<button type="button" role="tab" class="tab" aria-selected={tab === 'details'} onclick={() => (tab = 'details')}>Details</button>
					<button type="button" role="tab" class="tab" aria-selected={tab === 'history'} onclick={() => (tab = 'history')}>History · {m.history.length + 1}</button>
					<button type="button" role="tab" class="tab" aria-selected={tab === 'links'} onclick={() => (tab = 'links')}>Links · {m.links.length}</button>
				</div>

				{#if tab === 'details' && editing}
					{#if base && base.version !== m.version}
						<div class="note warn-note">
							<span>{m.updated_by ?? 'Someone'} changed this memory since you started editing. Saving changes only the fields you edited.</span>
							<span class="note-acts"><button type="button" class="btn sm outline" onclick={() => startEdit(m)}>Discard yours and reload</button></span>
						</div>
					{/if}
					<form
						class="form"
						onsubmit={(e) => {
							e.preventDefault();
							saveEdit(m.id);
						}}
					>
						{@render fields(form)}
						<div class="row-end">
							<button type="button" class="btn md outline" onclick={() => (base = null)}>Cancel</button>
							<button type="submit" class="btn md primary" disabled={saving || !form.text.trim()}>Save as version {m.version + 1}</button>
						</div>
					</form>
				{:else if tab === 'details'}
					<p class="text">{m.text}</p>
					<dl class="grid">
						<div><dt>Written by</dt><dd>{m.created_by}{m.session ? ` · ${sid(m.session)}` : ''}</dd></div>
						<div>
							<dt>Entity</dt>
							<dd>
								{#if m.entity}<button type="button" class="link" onclick={() => setFilter(() => (entity = m.entity))}>{m.entity.name ?? m.entity.id}</button>{:else}none{/if}
							</dd>
						</div>
						<div><dt>Importance</dt><dd>{m.importance} of 5</dd></div>
						<div><dt>Tags</dt><dd>{m.tags.length ? m.tags.join(', ') : 'none'}</dd></div>
						<div><dt>Created</dt><dd>{stamp(m.created_at)}</dd></div>
						<div><dt>Updated</dt><dd>{stamp(m.updated_at)}{m.updated_by ? ` by ${m.updated_by}` : ''}</dd></div>
					</dl>
				{:else if tab === 'history'}
					<div class="hist">
						<div class="hrow current">
							<span class="mono muted v">v{m.version}</span>
							<div class="hw"><span>Current version</span><span class="muted small">{m.updated_by ?? m.created_by} · {stamp(m.updated_at)}</span></div>
						</div>
						{#each m.history as h (h.version)}
							<div class="hrow">
								<span class="mono muted v">v{h.version}</span>
								<div class="hw">
									<span class="ellipsis">{h.reason ?? (typeof h.data?.title === 'string' ? h.data.title : 'Earlier version')}</span>
									<span class="muted small">replaced by {h.changed_by} · {stamp(h.changed_at)}</span>
								</div>
								<button
									type="button"
									class="btn sm outline"
									title="Write this version's content as a new version"
									onclick={() => act('POST', `${path(m.id)}/revert`, { version: h.version }, `Restored v${h.version} of ${m.id} as a new version`)}>Restore</button
								>
							</div>
						{/each}
					</div>
				{:else}
					<div class="links">
						{#each m.links as l (l.id)}
							<div class="lrow">
								<span class="mono muted">{l.id}</span>
								<span class="muted">{l.dir === 'in' ? `← ${l.rel}` : `${l.rel} →`}</span>
								{#if l.other.startsWith('m')}
									<button type="button" class="link ellipsis" onclick={() => select(l.other)}>{l.other} {l.other_title ?? ''}</button>
								{:else if l.other.startsWith('e')}
									<button type="button" class="link ellipsis" onclick={() => setFilter(() => (entity = { id: l.other, name: l.other_title }))}>{l.other} {l.other_title ?? ''}</button>
								{:else}
									<span class="ellipsis">{l.other} {l.other_title ?? ''}</span>
								{/if}
							</div>
						{:else}
							<div class="empty">No links.</div>
						{/each}
					</div>
				{/if}
			{:else if detailProblem}
				<div class="empty">{detailProblem.message}</div>
			{:else}
				<div class="empty">Select a memory to read it in full, with its history and links.</div>
			{/if}
		</section>
	</div>
</div>

{#snippet fields(f: Form)}
	<label class="field">Title <input class="input" bind:value={f.title} placeholder="Short and specific (optional)" /></label>
	<label class="field">Text <textarea class="input" bind:value={f.text} required placeholder="What should every agent know?"></textarea></label>
	<div class="two">
		<label class="field"
			>Kind
			<select class="input" bind:value={f.kind}>
				{#each EDITABLE as k (k)}<option value={k}>{k}</option>{/each}
			</select>
		</label>
		<label class="field"
			>Importance
			<select class="input" bind:value={f.importance}>
				{#each [1, 2, 3, 4, 5] as n (n)}<option value={n}>{n} of 5</option>{/each}
			</select>
		</label>
		<label class="field">Tags <input class="input" bind:value={f.tags} placeholder="sync, setup" /></label>
		<label class="field">Entity <input class="input" bind:value={f.entity} placeholder="Project or topic name" /></label>
	</div>
	<label class="check"><input type="checkbox" bind:checked={f.pinned} />Pinned: always in every agent's briefing</label>
{/snippet}

<Dialog bind:open={creating} title="New memory" wide>
	<form
		id="new-memory"
		class="form"
		onsubmit={(e) => {
			e.preventDefault();
			create();
		}}
	>
		{@render fields(newForm)}
	</form>
	{#snippet actions()}
		<button type="button" class="btn md outline" onclick={() => (creating = false)}>Cancel</button>
		<button type="submit" form="new-memory" class="btn md primary" disabled={saving || !newForm.text.trim()}>Save memory</button>
	{/snippet}
</Dialog>

<style>
	.view {
		display: flex;
		flex-direction: column;
		gap: 16px;
		height: 100%;
		min-height: 0;
		overflow-y: auto;
	}

	.head {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 12px;
	}

	.titles {
		display: flex;
		flex-direction: column;
		gap: 2px;
		margin-right: auto;
	}

	h1 {
		font-size: 22px;
		font-weight: 700;
		letter-spacing: -0.01em;
	}

	.sub {
		color: var(--muted);
		font-size: 13px;
	}

	.search {
		display: flex;
		align-items: center;
		gap: 8px;
		background: var(--panel);
		border: 1px solid var(--border);
		border-radius: 8px;
		padding: 0 10px;
		height: 40px;
		min-width: 320px;
		color: var(--muted);
	}

	.search:focus-within {
		border-color: var(--primary);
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

	.mode {
		font-size: 11px;
		color: var(--running);
	}

	.mode.kw {
		color: var(--warning);
	}

	.chips {
		display: flex;
		flex-wrap: wrap;
		gap: 8px;
		align-items: center;
	}

	.sep {
		width: 1px;
		height: 20px;
		background: var(--border);
		margin: 0 4px;
	}

	.cols {
		display: flex;
		gap: 16px;
		flex: 1;
		min-height: 320px;
	}

	.panel {
		min-height: 0;
		overflow-y: auto;
	}

	.results {
		flex: 1 1 420px;
		min-width: 0;
		padding: 6px;
		display: flex;
		flex-direction: column;
	}

	.list {
		display: flex;
		flex-direction: column;
		gap: 2px;
	}

	.stale {
		display: flex;
		align-items: center;
		justify-content: center;
		gap: 6px;
		height: 32px;
		margin: 4px 4px 6px;
		border-radius: 6px;
		border: 1px solid var(--selected-border);
		background: var(--selected);
		color: var(--primary-soft-text);
		font-size: 12px;
		font-weight: 600;
	}

	.mrow {
		display: flex;
		flex-direction: column;
		gap: 4px;
		width: 100%;
		padding: 12px;
		border-radius: 8px;
		border: 1px solid transparent;
		background: transparent;
		color: inherit;
		text-align: left;
	}

	.mrow:hover {
		background: var(--raised);
	}

	.mrow[aria-current='true'] {
		border-color: var(--selected-border);
		background: var(--selected);
	}

	.r1 {
		display: flex;
		align-items: center;
		gap: 8px;
		width: 100%;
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

	.when {
		margin-left: auto;
		font-size: 12px;
		color: var(--faint);
		white-space: nowrap;
	}

	.title {
		font-weight: 600;
		font-size: 14px;
		color: var(--text);
		overflow-wrap: anywhere;
	}

	.snip {
		font-size: 12px;
		color: var(--text-2);
		display: -webkit-box;
		-webkit-line-clamp: 2;
		line-clamp: 2;
		-webkit-box-orient: vertical;
		overflow: hidden;
		overflow-wrap: anywhere;
	}

	.by {
		font-size: 12px;
		color: var(--muted);
	}

	.more {
		margin: 8px auto;
	}

	.detail {
		flex: 1 1 460px;
		min-width: 0;
		padding: 20px;
		display: flex;
		flex-direction: column;
		gap: 14px;
	}

	.dh {
		display: flex;
		align-items: center;
		gap: 8px;
		flex-wrap: wrap;
	}

	.acts {
		margin-left: auto;
		display: flex;
		gap: 6px;
	}

	.small {
		font-size: 12px;
	}

	.mtitle {
		font-size: 18px;
		font-weight: 600;
		line-height: 1.35;
		overflow-wrap: anywhere;
	}

	.note {
		font-size: 12px;
		color: var(--text-2);
		background: var(--raised);
		border: 1px solid var(--border);
		border-radius: 8px;
		padding: 10px 12px;
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 8px;
		overflow-wrap: anywhere;
	}

	.warn-note {
		background: var(--warning-bg);
		border-color: var(--warning-border);
		color: var(--warning);
	}

	.danger-note {
		background: var(--danger-bg);
		border-color: var(--danger-border);
		color: var(--danger);
	}

	.note-acts {
		margin-left: auto;
		display: flex;
		gap: 6px;
	}

	.text {
		color: var(--text-2);
		white-space: pre-line;
		overflow-wrap: anywhere;
	}

	.grid {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 10px 20px;
		font-size: 13px;
		margin: 0;
	}

	.grid div {
		display: flex;
		flex-direction: column;
		gap: 2px;
		min-width: 0;
	}

	dt {
		font-size: 12px;
		color: var(--muted);
	}

	dd {
		margin: 0;
		overflow-wrap: anywhere;
	}

	.link {
		border: 0;
		background: none;
		padding: 0;
		color: var(--primary);
		font-size: inherit;
		text-align: left;
		text-decoration: underline;
		text-underline-offset: 2px;
		min-width: 0;
	}

	.hist,
	.links {
		display: flex;
		flex-direction: column;
		gap: 8px;
	}

	.hrow {
		display: flex;
		align-items: center;
		gap: 12px;
		background: var(--raised);
		border: 1px solid var(--border);
		border-radius: 8px;
		padding: 10px 12px;
	}

	.hrow .v {
		flex: 0 0 28px;
		font-size: 12px;
	}

	.hw {
		display: flex;
		flex-direction: column;
		min-width: 0;
		flex: 1;
		font-size: 13px;
	}

	.lrow {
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

	.check {
		display: flex;
		align-items: center;
		gap: 10px;
		font-size: 13px;
		min-height: 32px;
	}

	.check input {
		width: 18px;
		height: 18px;
		accent-color: var(--running);
	}

	.row-end {
		display: flex;
		justify-content: flex-end;
		gap: 8px;
	}
</style>
