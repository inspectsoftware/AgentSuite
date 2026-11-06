<script lang="ts">
	import { untrack } from 'svelte';
	import { api, qs, toProblem, type Problem, type TimelineEvent } from '../api';
	import Header from '../components/Header.svelte';
	import { agentColor, clock, sid } from '../format';
	import { capTimeline } from '../live';
	import { suite } from '../suite.svelte';

	const GROUPS: [string, string, string[]][] = [
		['all', 'All', []],
		['sessions', 'Sessions', ['session.started', 'session.ended']],
		['memories', 'Memories', ['memory.created', 'memory.updated', 'memory.merged', 'memory.proposed', 'memory.forgotten', 'memory.restored']],
		['decisions', 'Decisions', ['decision.made']],
		['entities', 'Entities', ['entity.created', 'entity.updated', 'entity.forgotten', 'entity.restored']],
		['links', 'Links', ['link.created', 'link.updated', 'link.forgotten', 'link.restored']],
		['digests', 'Digests', ['digest.created']]
	];

	let group = $state('all');
	let agent = $state('');
	let calls = $state(false);
	let events = $state<TimelineEvent[]>([]);
	let next = $state<string | null>(null);
	let loading = $state(false);
	let problem = $state<Problem | null>(null);
	let seq = 0;
	let liveSeq = 0;

	const types = $derived(GROUPS.find(([id]) => id === group)?.[2] ?? []);
	/** Each event's local day, computed once per change of the list (not on every clock tick). */
	const days = $derived(events.map((e) => new Date(e.ts).toDateString()));
	const agents = $derived([...new Set([...suite.sessions.map((s) => s.agent), ...events.map((e) => e.agent ?? '')])].filter(Boolean).sort());

	async function load(more = false) {
		const n = ++seq;
		loading = true;
		try {
			const r = await api<{ events: TimelineEvent[]; next_cursor: string | null }>(
				'GET',
				`/api/timeline${qs({ types: types.join(','), agent, calls, limit: 100, cursor: more ? next : null })}`
			);
			if (n !== seq) return;
			events = more ? [...events, ...r.events] : r.events;
			next = r.next_cursor;
			problem = null;
		} catch (e) {
			if (n === seq) problem = toProblem(e);
		} finally {
			if (n === seq) loading = false;
		}
	}

	function matches(type: string, who: string | null): boolean {
		if (agent && who !== agent) return false;
		if (types.length) return types.includes(type);
		return calls || (type !== 'tool.called' && type !== 'note');
	}

	$effect(() => {
		if (suite.online) untrack(() => load());
	});

	// New events arrive live; prepend the ones the filters keep, as the stored rows read on reload.
	// Calls without a session, session_start/end and session_note record no tool.called row.
	$effect(() =>
		suite.onEventAny((e) => {
			let ev: TimelineEvent | null = null;
			if (e.type === 'event') ev = { id: e.id, ts: e.ts, type: e.event, agent: e.agent, session: e.session, item: e.item, summary: e.summary };
			else if (e.type === 'note') ev = { id: `live${++liveSeq}`, ts: e.ts, type: 'note', agent: e.agent, session: e.session, item: null, summary: e.text };
			else if (e.type === 'call' && e.session != null && !['session_start', 'session_end', 'session_note'].includes(e.tool))
				ev = { id: `live${++liveSeq}`, ts: e.ts, type: 'tool.called', agent: e.agent, session: e.session, item: null, summary: e.summary };
			if (!ev || !matches(ev.type, ev.agent)) return;
			const capped = capTimeline([ev, ...events], 500);
			events = capped.events;
			if (capped.next) next = capped.next;
		})
	);

	/** `Today`, `Yesterday` or the date, for a key from `days`. */
	function day(key: string): string {
		const d = new Date(suite.now);
		if (key === d.toDateString()) return 'Today';
		d.setDate(d.getDate() - 1);
		if (key === d.toDateString()) return 'Yesterday';
		return new Date(key).toLocaleDateString(undefined, { weekday: 'short', month: 'short', day: 'numeric' });
	}

	function refilter(change: () => void) {
		change();
		load();
	}
</script>

<div class="view">
	<Header title="Timeline" subtitle="Every session, change and digest, newest first." />

	<div class="filters" role="group" aria-label="Filters">
		{#each GROUPS as [id, label] (id)}
			<button type="button" class="chip" aria-pressed={group === id} onclick={() => refilter(() => (group = id))}>{label}</button>
		{/each}
		<span class="sep" aria-hidden="true"></span>
		<button type="button" class="chip" aria-pressed={calls} disabled={group !== 'all'} title="Tool calls and agents' notes" onclick={() => refilter(() => (calls = !calls))}
			>Tool calls and notes</button
		>
		<label class="agent-pick">
			<span class="sr-only">Agent</span>
			<select class="input" bind:value={agent} onchange={() => load()}>
				<option value="">All agents</option>
				{#each agents as a (a)}<option value={a}>{a}</option>{/each}
			</select>
		</label>
	</div>

	<section class="panel list" aria-label="Events, newest first">
		{#each events as e, i (e.id)}
			{#if i === 0 || days[i] !== days[i - 1]}
				<h2 class="day">{day(days[i])}</h2>
			{/if}
			<div class="row" class:quiet={e.type === 'tool.called' || e.type === 'note'}>
				<span class="time mono">{clock(e.ts)}</span>
				<span class="agent ellipsis" style:color={agentColor(e.agent ?? '')}>{e.agent ?? '—'}</span>
				<span class="type mono ellipsis">{e.type}</span>
				<span class="sum" class:note={e.type === 'note'}>{e.summary}</span>
				{#if e.item && /^[me]\d+$/.test(e.item)}
					<button type="button" class="item mono" onclick={() => e.item && suite.openDrawer({ kind: e.item.startsWith('m') ? 'memory' : 'entity', id: e.item })}>{e.item}</button>
				{:else if e.item && e.item !== sid(e.session)}
					<span class="mono faint">{e.item}</span>
				{/if}
				<span class="mono faint sess">{sid(e.session)}</span>
			</div>
		{:else}
			<div class="empty">
				{#if problem}{problem.offline ? 'Start the daemon to see the timeline.' : problem.message}{:else if suite.online === false}Start the daemon to see the timeline.{:else if loading}Loading…{:else}Nothing here yet.{/if}
			</div>
		{/each}
		{#if next}
			<button type="button" class="btn md outline more" disabled={loading} onclick={() => load(true)}>Load older events</button>
		{/if}
	</section>
</div>

<style>
	.view {
		display: flex;
		flex-direction: column;
		gap: 16px;
		height: 100%;
		min-height: 0;
		overflow-y: auto;
	}

	.filters {
		display: flex;
		flex-wrap: wrap;
		gap: 6px;
		align-items: center;
	}

	.sep {
		width: 1px;
		height: 20px;
		background: var(--line);
		margin: 0 4px;
	}

	/* The agent picker reads as one more filter chip. */
	.agent-pick .input {
		height: 28px;
		width: auto;
		min-width: 150px;
		padding: 0 10px;
		background: transparent;
		color: var(--muted);
		font-family: var(--font-mono);
		font-size: 11px;
		font-weight: 500;
		letter-spacing: 0.06em;
		text-transform: uppercase;
	}

	.agent-pick .input:hover {
		color: var(--text);
	}

	.list {
		flex: 1;
		min-height: 260px;
		overflow-y: auto;
		display: flex;
		flex-direction: column;
	}

	.list .empty {
		margin: 16px;
	}

	.day {
		flex: none;
		padding: 14px 16px 8px;
		position: sticky;
		top: 0;
		background: var(--panel);
		border-bottom: 1px solid var(--rule);
		z-index: 1;
	}

	.row {
		display: flex;
		flex: none;
		align-items: center;
		gap: 12px;
		padding: 7px 16px;
		border-bottom: 1px solid var(--border-soft);
		font-size: 13px;
		min-height: 38px;
		content-visibility: auto;
		contain-intrinsic-size: auto 38px;
	}

	.row:hover {
		background: var(--raised);
	}

	.time {
		flex: 0 0 64px;
		font-size: 12px;
		color: var(--faint);
		font-variant-numeric: tabular-nums;
	}

	.agent {
		flex: 0 0 104px;
		font-size: 12px;
		font-weight: 500;
	}

	.type {
		flex: 0 0 140px;
		color: var(--muted);
		font-size: 12px;
	}

	.sum {
		flex: 1;
		min-width: 0;
		overflow-wrap: anywhere;
	}

	.quiet .sum {
		color: var(--text-2);
	}

	.sum.note {
		font-style: italic;
	}

	.item {
		border: 1px solid var(--line);
		background: transparent;
		color: var(--text-2);
		height: 26px;
		padding: 0 8px;
		font-size: 12px;
	}

	/* Neutral on every row (the accent is for what is selected or acted on), green when pointed at. */
	.item:hover {
		background: var(--hover);
		border-color: var(--accent-2);
		color: var(--accent);
	}

	.sess {
		flex: 0 0 48px;
		text-align: right;
		font-size: 12px;
		font-variant-numeric: tabular-nums;
	}

	.more {
		flex: none;
		margin: 12px auto;
	}
</style>
