<script lang="ts" module>
	import type { Memory } from '../api';

	// Reopening a memory shows it at once, then refreshes.
	const cache = new Map<string, Memory>();
</script>

<script lang="ts">
	import { onMount, tick, untrack } from 'svelte';
	import { api, qs, toProblem, type Problem } from '../api';
	import History from '../components/History.svelte';
	import { ago, sid, stamp } from '../format';
	import { suite } from '../suite.svelte';

	let { id, label }: { id: string; label?: string } = $props();

	let m = $state<Memory | null>(untrack(() => cache.get(id)) ?? null);
	let problem = $state<Problem | null>(null);
	let tab = $state<'details' | 'history' | 'links'>('details');
	const path = $derived(`/api/memories/${encodeURIComponent(id)}`);

	async function load() {
		try {
			const r = await api<Memory>('GET', path);
			cache.set(id, r);
			if (cache.size > 50) cache.delete(cache.keys().next().value!);
			m = r;
			problem = null;
			ready();
		} catch (e) {
			problem = toProblem(e);
		}
	}

	async function act(method: string, url: string, body: unknown, done: string) {
		try {
			await api(method, url, body);
			suite.toast(done);
			await load();
		} catch (e) {
			suite.fail(e);
		}
	}

	async function forget(x: Memory) {
		const a = await suite.confirm({
			title: `Forget ${x.id}?`,
			body: 'It leaves search and briefings. You can restore it from Forgotten until it is purged.',
			confirm: 'Forget',
			danger: true,
			input: { label: 'Reason (kept in the history)', placeholder: 'outdated' }
		});
		if (a) act('DELETE', `${path}${qs({ reason: a.value })}`, null, `Forgot ${x.id}`);
	}

	const sub = (other: string, title: string | null) => suite.openDrawer({ kind: other.startsWith('e') ? 'entity' : 'memory', id: other, label: title ?? undefined }, true);

	let measured = false;
	/** Measures the open once the memory is on screen (at once from the cache). */
	function ready() {
		if (measured) return;
		measured = true;
		tick().then(() => suite.drawerReady());
	}

	onMount(() => {
		if (m) ready();
		load();
	});

	// Agents keep writing: follow this memory.
	$effect(() =>
		suite.onEventAny((e) => {
			if (e.type === 'event' && e.item === id) load();
		})
	);
</script>

{#if m}
	<div class="top">
		<span class="kind {m.kind}">{m.kind}</span>
		<span class="hud">version {m.version}</span>
		{#if m.pinned}<span class="tag">pinned</span>{/if}
		{#if m.review}<span class="tag ask">needs review</span>{/if}
		{#if m.source === 'untrusted'}<span class="tag bad">untrusted</span>{/if}
		{#if m.deleted_at}<span class="tag">forgotten</span>{/if}
	</div>
	<h2 class="title" tabindex="-1" data-drawer-title>{m.title || label || m.id}</h2>
	<div class="acts">
		{#if m.deleted_at}
			<button type="button" class="btn md raised-btn" onclick={() => act('POST', `${path}/restore`, null, `Restored ${id}`)}>Restore</button>
		{:else}
			<button
				type="button"
				class="btn md raised-btn"
				onclick={() => {
					suite.closeDrawer();
					suite.showMemory(id);
				}}>Edit in Memories</button
			>
			<button type="button" class="btn md warn" onclick={() => m && act('PATCH', path, { pinned: !m.pinned }, m.pinned ? `Unpinned ${id}` : `Pinned ${id}`)}>{m.pinned ? 'Unpin' : 'Pin'}</button>
			<button type="button" class="btn md danger" onclick={() => m && forget(m)}>Forget</button>
		{/if}
	</div>
	{#if m.review}<div class="note warn-note">Needs review: {m.review}</div>{/if}
	{#if m.source === 'untrusted'}<div class="note danger-note">Saved from untrusted content. Shown as plain text; it never enters briefings.</div>{/if}
	{#if m.deleted_at}<div class="note">Forgotten {ago(m.deleted_at, suite.now)} by {m.deleted_by ?? '?'}{m.deleted_reason ? `: ${m.deleted_reason}` : ''}.</div>{/if}

	<div class="tabs" role="tablist" aria-label="Memory views">
		<button type="button" role="tab" class="tab" aria-selected={tab === 'details'} onclick={() => (tab = 'details')}>Details</button>
		<button type="button" role="tab" class="tab" aria-selected={tab === 'history'} onclick={() => (tab = 'history')}>History · {m.history.length + 1}</button>
		<button type="button" role="tab" class="tab" aria-selected={tab === 'links'} onclick={() => (tab = 'links')}>Links · {m.links.length}</button>
	</div>

	{#if tab === 'details'}
		<p class="text">{m.text}</p>
		<dl class="dl">
			<div>
				<dt>Written by</dt>
				<dd><button type="button" class="link" onclick={() => m && suite.openDrawer({ kind: 'agent', id: m.created_by, label: m.created_by }, true)}>{m.created_by}</button>{m.session ? ` · ${sid(m.session)}` : ''}</dd>
			</div>
			<div>
				<dt>Entity</dt>
				<dd>{#if m.entity}<button type="button" class="link" onclick={() => m?.entity && sub(m.entity.id, m.entity.name)}>{m.entity.name ?? m.entity.id}</button>{:else}none{/if}</dd>
			</div>
			<div><dt>Importance</dt><dd>{m.importance} of 5</dd></div>
			<div><dt>Tags</dt><dd>{m.tags.length ? m.tags.join(', ') : 'none'}</dd></div>
			<div><dt>Created</dt><dd>{stamp(m.created_at)}</dd></div>
			<div><dt>Updated</dt><dd>{stamp(m.updated_at)}{m.updated_by ? ` by ${m.updated_by}` : ''}</dd></div>
		</dl>
	{:else if tab === 'history'}
		<History
			current={{ version: m.version, by: m.updated_by ?? m.created_by, at: m.updated_at, data: { title: m.title, text: m.text, kind: m.kind, tags: m.tags, importance: m.importance, pinned: m.pinned } }}
			history={m.history}
			fields={['title', 'text', 'kind', 'tags', 'importance', 'pinned']}
			restore={(v) => act('POST', `${path}/revert`, { version: v }, `Restored v${v} of ${id} as a new version`)}
		/>
	{:else}
		<ul class="links">
			{#each m.links as l (l.id)}
				<li>
					<span class="mono faint">{l.id}</span>
					<span class="muted">{l.dir === 'in' ? `← ${l.rel}` : `${l.rel} →`}</span>
					{#if /^[me]\d+$/.test(l.other)}
						<button type="button" class="link ellipsis" onclick={() => sub(l.other, l.other_title)}>{l.other} {l.other_title ?? ''}</button>
					{:else}
						<span class="ellipsis">{l.other} {l.other_title ?? ''}</span>
					{/if}
				</li>
			{:else}
				<li class="empty">No links.</li>
			{/each}
		</ul>
	{/if}
{:else if problem}
	<h2 class="title" tabindex="-1" data-drawer-title>{label ?? id}</h2>
	<div class="empty">{problem.offline ? 'Start the daemon to read this memory.' : problem.message}</div>
{:else}
	<h2 class="title" tabindex="-1" data-drawer-title>{label ?? id}</h2>
	<div class="empty">Loading…</div>
{/if}

<style>
	.top {
		display: flex;
		align-items: center;
		gap: 8px;
		flex-wrap: wrap;
	}

	/* The memory's own title reads as a title, not as a section label. */
	.title {
		margin: 10px 0 12px;
		font-family: var(--font);
		font-size: 18px;
		font-weight: 400;
		line-height: 1.35;
		letter-spacing: -0.01em;
		text-transform: none;
		color: var(--text);
		overflow-wrap: anywhere;
		outline: none;
	}

	.title::before {
		display: none;
	}

	.acts {
		display: flex;
		flex-wrap: wrap;
		gap: 6px;
		margin-bottom: 14px;
	}

	.note {
		font-size: 12px;
		color: var(--text-2);
		background: var(--raised);
		border: 1px solid var(--rule);
		padding: 10px 12px;
		margin-bottom: 12px;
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

	.tabs {
		margin-bottom: 14px;
	}

	.text {
		color: var(--text-2);
		white-space: pre-line;
		overflow-wrap: anywhere;
		margin-bottom: 16px;
	}

	.links {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
	}

	.links li {
		display: flex;
		gap: 10px;
		align-items: center;
		font-size: 13px;
		min-width: 0;
	}

	.links li:not(.empty) {
		padding: 8px 0;
		border-bottom: 1px solid var(--border-soft);
	}
</style>
