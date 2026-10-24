<script lang="ts" module>
	import type { Credential, Session, TimelineEvent } from '../api';

	/** An agent as `/api/agents` lists it. */
	export interface Agent {
		id: string;
		name: string;
		model: string | null;
		models: string[];
		created_at: string;
		last_seen_at: string;
		scopes: string[];
		sessions_open: number;
		sessions_total: number;
		credentials: number;
		memories: number;
	}

	type Data = { agent: Agent | null; available: string[]; creds: Credential[]; sessions: Session[]; calls: TimelineEvent[]; wrote: TimelineEvent[] };
	const cache = new Map<string, Data>();
</script>

<script lang="ts">
	import { onMount, tick, untrack } from 'svelte';
	import { api, qs, toProblem, type Problem } from '../api';
	import Scopes from '../components/Scopes.svelte';
	import { ago, agentColor, clock, plural, sid, span, stamp } from '../format';
	import { bare } from '../live';
	import { suite } from '../suite.svelte';

	let { id }: { id: string } = $props();

	let d = $state<Data | null>(untrack(() => cache.get(id)) ?? null);
	let problem = $state<Problem | null>(null);

	const open = $derived(d ? d.sessions.filter((s) => !s.ended_at) : []);
	const recent = $derived(d ? d.sessions.filter((s) => s.ended_at).slice(0, 8) : []);

	let measured = false;
	function ready() {
		if (measured) return;
		measured = true;
		tick().then(() => suite.drawerReady());
	}

	async function load() {
		try {
			// This agent's sessions (newest 100), and its open ones however old.
			const [agents, creds, sessions, opened, calls, wrote] = await Promise.all([
				api<{ agents: Agent[]; scopes_available: string[] }>('GET', '/api/agents'),
				api<{ credentials: Credential[] }>('GET', '/api/credentials').catch(() => ({ credentials: [] })),
				api<{ sessions: Session[] }>('GET', `/api/sessions${qs({ agent: id, limit: 100 })}`),
				api<{ sessions: Session[] }>('GET', `/api/sessions${qs({ agent: id, open: true, limit: 100 })}`),
				api<{ events: TimelineEvent[] }>('GET', `/api/timeline${qs({ agent: id, calls: true, types: 'tool.called', limit: 25 })}`),
				api<{ events: TimelineEvent[] }>('GET', `/api/timeline${qs({ agent: id, types: 'memory.created', limit: 15 })}`)
			]);
			d = {
				agent: agents.agents.find((a) => a.id === id) ?? null,
				available: agents.scopes_available ?? [],
				creds: creds.credentials.filter((c) => c.agent === id),
				sessions: [...opened.sessions, ...sessions.sessions.filter((s) => !opened.sessions.some((o) => o.id === s.id))],
				calls: calls.events,
				wrote: wrote.events
			};
			cache.set(id, d);
			problem = null;
			ready();
		} catch (e) {
			problem = toProblem(e);
		}
	}

	onMount(() => {
		if (d) ready();
		load();
	});

	$effect(() =>
		suite.onEventAny((e) => {
			if (e.type === 'session' && e.agent === id) load();
		})
	);

	const tool = (e: TimelineEvent) => {
		const t = (e.data as { tool?: unknown } | null)?.tool;
		return typeof t === 'string' ? t : 'call';
	};
</script>

<div class="top">
	<span class="adot" style:background={agentColor(id)}></span>
	<h2 class="title" tabindex="-1" data-drawer-title>{d?.agent?.name ?? id}</h2>
</div>
{#if d}
	{@const a = d.agent}
	<p class="muted line">
		{#if a}
			{a.models.length ? a.models.join(', ') : (a.model ?? 'model unknown')} · first seen {stamp(a.created_at)} · last seen {ago(a.last_seen_at, suite.now)} · {plural(a.memories, 'memory', 'memories')} written
		{:else}
			{id === 'human' ? 'You: edits made in this app.' : 'Not a registered agent.'}
		{/if}
	</p>

	<h3 class="sh">Sessions <span class="n">{open.length} open · {a?.sessions_total ?? d.sessions.length} total</span></h3>
	{#each open as s (s.id)}
		<div class="srow">
			<span class="mono">{sid(s.id)}</span>
			<span class="ellipsis grow">{[s.project?.name, s.purpose].filter(Boolean).join(' · ') || s.model || ''}</span>
			<span class="live small">open · {span((suite.now - new Date(s.started_at).getTime()) / 1000, true)}</span>
			<button type="button" class="btn sm danger-text" onclick={() => suite.endSession(s).then(load)}>End session</button>
		</div>
	{/each}
	{#each recent as s (s.id)}
		<div class="srow">
			<span class="mono faint">{sid(s.id)}</span>
			<span class="ellipsis grow">{s.summary ?? ([s.project?.name, s.purpose].filter(Boolean).join(' · ') || '—')}</span>
			<span class="faint small">{ago(s.started_at, suite.now)}</span>
		</div>
	{:else}
		{#if !open.length}<div class="muted small">No sessions yet.</div>{/if}
	{/each}

	{#if a}
		<h3 class="sh">Scopes</h3>
		<Scopes agent={id} scopes={a.scopes} available={d.available} onchange={(s) => d?.agent && (d.agent.scopes = s)} />
	{/if}

	<h3 class="sh">Tokens and keys <span class="n">{d.creds.length}</span></h3>
	{#each d.creds as c (c.id)}
		<div class="srow">
			<span class="mono">{c.prefix}…</span>
			<span class="ellipsis grow">{c.name} · {c.kind === 'api_key' ? 'API key' : 'agent token'}</span>
			<span class="small" class:faint={c.status !== 'active'}>{c.status}{c.last_used_at ? ` · used ${ago(c.last_used_at, suite.now)}` : ''}</span>
		</div>
	{:else}
		<div class="muted small">None. Create one in Settings, Agents and keys.</div>
	{/each}
	<button
		type="button"
		class="link small"
		onclick={() => {
			suite.closeDrawer();
			suite.view = 'settings';
		}}>Manage in Settings</button
	>

	<h3 class="sh">Recent calls</h3>
	<ol class="calls">
		{#each d.calls as e (e.id)}
			<li><span class="mono faint">{clock(e.ts)}</span><span class="mono t">{tool(e)}</span><span class="ellipsis">{bare(tool(e), e.summary)}</span></li>
		{:else}
			<li class="muted small">No calls recorded.</li>
		{/each}
	</ol>

	<h3 class="sh">Memories written</h3>
	{#each d.wrote as e (e.id)}
		{#if e.item}
			<button type="button" class="item" onclick={() => e.item && suite.openDrawer({ kind: 'memory', id: e.item, label: e.summary }, true)}>
				<span class="mono faint">{e.item}</span><span class="ellipsis">{e.summary}</span><span class="faint small">{ago(e.ts, suite.now)}</span>
			</button>
		{/if}
	{:else}
		<div class="muted small">None yet.</div>
	{/each}
{:else}
	<div class="empty">{problem ? (problem.offline ? 'Start the daemon to see this agent.' : problem.message) : 'Loading…'}</div>
{/if}

<style>
	.top {
		display: flex;
		align-items: center;
		gap: 10px;
	}

	.adot {
		flex: 0 0 12px;
		height: 12px;
		border-radius: 6px;
	}

	.title {
		font-size: 18px;
		font-weight: 600;
		overflow-wrap: anywhere;
		outline: none;
	}

	.line {
		font-size: 13px;
		margin: 6px 0 4px;
	}

	.sh {
		display: flex;
		align-items: baseline;
		gap: 8px;
		font-size: 13px;
		font-weight: 600;
		margin: 20px 0 8px;
	}

	.n {
		font-size: 12px;
		font-weight: 400;
		color: var(--faint);
	}

	.srow {
		display: flex;
		align-items: center;
		gap: 10px;
		min-height: 34px;
		font-size: 13px;
		min-width: 0;
	}

	.grow {
		flex: 1;
	}

	.small {
		font-size: 12px;
		white-space: nowrap;
	}

	.live {
		color: var(--running);
	}

	.calls {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 4px;
	}

	.calls li {
		display: flex;
		gap: 10px;
		font-size: 12px;
		min-width: 0;
		align-items: baseline;
	}

	.calls .t {
		color: var(--primary);
		white-space: nowrap;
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
</style>
