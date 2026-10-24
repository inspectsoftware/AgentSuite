<script lang="ts">
	import { untrack } from 'svelte';
	import { api, qs, toProblem, type InboxItem, type Problem } from '../api';
	import Header from '../components/Header.svelte';
	import { ago, stamp } from '../format';
	import { suite } from '../suite.svelte';

	let tab = $state<'new' | 'dismissed'>('new');
	let items = $state<(InboxItem & { dismissed_at?: string | null })[]>([]);
	let next = $state<string | null>(null);
	let loading = $state(false);
	let problem = $state<Problem | null>(null);
	let seq = 0;

	const LABEL: Record<string, string> = {
		files_changed: 'Files changed',
		download: 'New download',
		note_edited: 'Note edited',
		note_invalid: 'Note not read'
	};

	async function load(more = false) {
		const n = ++seq;
		loading = true;
		try {
			const r = await api<{ items: InboxItem[]; next_cursor: string | null }>('GET', `/api/inbox${qs({ dismissed: tab === 'dismissed', limit: 50, cursor: more ? next : null })}`);
			if (n !== seq) return;
			items = more ? [...items, ...r.items] : r.items;
			next = r.next_cursor;
			problem = null;
			// One page is the whole list: the badge is exact (else the badge's own poll counts).
			if (tab === 'new' && !more && !next) suite.inbox = r.items.length;
		} catch (e) {
			if (n === seq) problem = toProblem(e);
		} finally {
			if (n === seq) loading = false;
		}
	}

	async function dismiss(i: InboxItem) {
		items = items.filter((x) => x.id !== i.id);
		try {
			await api('POST', `/api/inbox/${encodeURIComponent(i.id)}/dismiss`);
			suite.inbox = Math.max(0, suite.inbox - 1);
		} catch (e) {
			suite.fail(e);
			load();
		}
	}

	/** The files an item names: workspace changes `{project, files: [{path, change}]}`, folder ones `{new, changed}`. */
	function files(i: InboxItem): { path: string; change: string }[] {
		const d = i.data ?? {};
		if (Array.isArray(d.files)) return (d.files as { path?: unknown; change?: unknown }[]).filter((f) => typeof f.path === 'string').map((f) => ({ path: f.path as string, change: String(f.change ?? '') }));
		const list = (v: unknown, change: string) => (Array.isArray(v) ? v.filter((p): p is string => typeof p === 'string').map((path) => ({ path, change })) : []);
		return [...list(d.new, 'new'), ...list(d.changed, 'changed')];
	}

	const workspace = (i: InboxItem) => (typeof i.data?.project === 'string' ? i.data.project : (i.project?.id ?? null));
	const folder = (i: InboxItem) => (typeof i.data?.folder === 'string' ? i.data.folder : null);
	const total = (i: InboxItem) => (typeof i.data?.total === 'number' ? i.data.total : files(i).length);

	// Also when the badge's poll counts a change: the watcher files items without a live event.
	$effect(() => {
		void tab;
		void suite.inbox;
		if (suite.online) untrack(() => load());
	});

	$effect(() =>
		suite.onEventAny((e) => {
			if (e.type === 'event' && (e.event.startsWith('inbox.') || e.event === 'file.changed')) load();
		})
	);
</script>

<div class="view">
	<Header title="Inbox" subtitle="What the watcher saw: changed workspace files, new downloads, edited notes. Agents read it in their briefing." search={false} />

	<div class="tabs" role="tablist" aria-label="Inbox">
		<button type="button" role="tab" class="tab" aria-selected={tab === 'new'} onclick={() => (tab = 'new')}>New · {suite.inbox}</button>
		<button type="button" role="tab" class="tab" aria-selected={tab === 'dismissed'} onclick={() => (tab = 'dismissed')}>Dismissed</button>
	</div>

	<div class="list">
		{#each items as i (i.id)}
			{@const fs = files(i)}
			{@const w = workspace(i)}
			<article class="panel item" aria-labelledby="in-{i.id}">
				<div class="r1">
					<span class="tag t-{i.kind}">{LABEL[i.kind] ?? i.kind}</span>
					{#if i.project}
						<button type="button" class="link small" onclick={() => i.project && suite.openDrawer({ kind: 'entity', id: i.project.id, label: i.project.name ?? undefined })}>{i.project.name ?? i.project.id}</button>
					{:else if folder(i)}
						<span class="mono small muted ellipsis" title={folder(i)}>{folder(i)}</span>
					{/if}
					<span class="when" title={stamp(i.created_at)}>{ago(i.created_at, suite.now)}</span>
					{#if tab === 'new'}
						<button type="button" class="btn sm outline" onclick={() => dismiss(i)}>Dismiss</button>
					{/if}
				</div>
				<h2 id="in-{i.id}" class="sum">{i.summary}</h2>
				{#if fs.length}
					<ul class="files">
						{#each fs.slice(0, 12) as f (f.path)}
							<li>
								<span class="ch ch-{f.change}">{f.change}</span>
								{#if w}
									<button type="button" class="link mono ellipsis" onclick={() => w && suite.showFile(w, f.path)}>{f.path}</button>
								{:else}
									<span class="mono ellipsis">{f.path}</span>
								{/if}
							</li>
						{/each}
						{#if total(i) > Math.min(12, fs.length)}<li class="muted small">and {total(i) - Math.min(12, fs.length)} more</li>{/if}
					</ul>
				{/if}
			</article>
		{:else}
			<div class="empty panel">
				{#if problem}{problem.offline ? 'Start the daemon to see the inbox.' : problem.message}{:else if suite.online === false}Start the daemon to see the inbox.{:else if loading}Loading…{:else if tab === 'new'}Nothing new. Add folders to watch in Settings.{:else}Nothing dismissed.{/if}
			</div>
		{/each}
		{#if next}<button type="button" class="btn md outline more" disabled={loading} onclick={() => load(true)}>Load more</button>{/if}
	</div>
</div>

<style>
	.view {
		display: flex;
		flex-direction: column;
		gap: 16px;
		height: 100%;
		min-height: 0;
		overflow-y: auto;
		padding-bottom: 16px;
	}

	.list {
		display: flex;
		flex-direction: column;
		gap: 10px;
	}

	.item {
		padding: 14px 16px;
		display: flex;
		flex-direction: column;
		gap: 8px;
	}

	.r1 {
		display: flex;
		align-items: center;
		gap: 10px;
		min-width: 0;
	}

	.tag {
		font-size: 11px;
		font-weight: 600;
		padding: 1px 8px;
		border-radius: 9px;
		background: var(--kind-other);
		color: var(--kind-other-text);
		white-space: nowrap;
	}

	.t-download {
		background: var(--kind-fact);
		color: var(--kind-fact-text);
	}

	.t-note_invalid {
		background: var(--danger-bg);
		color: var(--danger);
	}

	.t-approval {
		background: var(--warning-bg);
		color: var(--warning);
	}

	.small {
		font-size: 12px;
	}

	.when {
		margin-left: auto;
		font-size: 12px;
		color: var(--faint);
		white-space: nowrap;
	}

	.sum {
		font-size: 14px;
		font-weight: 500;
		overflow-wrap: anywhere;
	}

	.files {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 4px;
		font-size: 12px;
	}

	.files li {
		display: flex;
		align-items: center;
		gap: 8px;
		min-width: 0;
	}

	.ch {
		flex: 0 0 56px;
		font-size: 11px;
		color: var(--muted);
	}

	.ch-new {
		color: var(--running);
	}

	.ch-deleted {
		color: var(--danger);
	}

	.more {
		align-self: center;
	}
</style>
