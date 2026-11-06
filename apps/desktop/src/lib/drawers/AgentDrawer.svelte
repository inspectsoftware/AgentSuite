<script lang="ts" module>
	import type { Agent, Credential, Session, TimelineEvent } from '../api';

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

	/** The harness: the tools of its recent calls, most used first, and whether any call failed. */
	const tools = $derived.by(() => {
		const by = new Map<string, { name: string; n: number; failed: number }>();
		for (const e of d?.calls ?? []) {
			const name = tool(e);
			const t = by.get(name) ?? { name, n: 0, failed: 0 };
			t.n++;
			// The daemon records a failure as "<tool> failed: <code>".
			if (e.summary.startsWith(`${name} failed:`)) t.failed++;
			by.set(name, t);
		}
		return [...by.values()].sort((a, b) => b.n - a.n || a.name.localeCompare(b.name)).slice(0, 6);
	});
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

	{#if a || tools.length}
		<!-- The agent's harness: what it may do on the left, what it has been doing on the right. -->
		<section class="harness" aria-label="{id}'s harness: its scopes and the tools of its recent calls">
			<ul class="scopes" aria-label="Scopes">
				{#each a?.scopes ?? [] as s (s)}<li><span class="tick" aria-hidden="true"></span>{s}</li>{:else}<li class="none">No scopes</li>{/each}
			</ul>
			<div class="core">
				<span class="hud">Agent</span>
				<span class="cname ellipsis">{id}</span>
				<span class="hud cmodel ellipsis">{a?.model ?? (id === 'human' ? 'you' : 'unknown')}</span>
			</div>
			<ul class="tools" aria-label="Recent tools">
				{#each tools as t (t.name)}
					<li class:bad={t.failed}>
						<span class="tbox mono ellipsis">{t.name}</span><span class="tn hud">×{t.n}{#if t.failed}<span class="fails"> · {t.failed} failed</span>{/if}</span>
					</li>
				{:else}
					<li class="none">No calls yet</li>
				{/each}
			</ul>
		</section>
	{/if}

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
		flex: 0 0 10px;
		height: 10px;
		border-radius: 50%;
	}

	/* The drawer's title reads as a title, not as a section label. */
	.title {
		font-family: var(--font);
		font-size: 22px;
		font-weight: 400;
		letter-spacing: -0.01em;
		text-transform: none;
		color: var(--text);
		overflow-wrap: anywhere;
		outline: none;
	}

	.title::before {
		display: none;
	}

	.line {
		font-size: 13px;
		margin: 6px 0 4px;
	}

	.sh {
		display: flex;
		align-items: baseline;
		gap: 10px;
		margin: 24px 0 8px;
		font-family: var(--font-mono);
		font-size: 11px;
		font-weight: 500;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--muted);
	}

	.sh::before {
		content: '';
		width: 6px;
		height: 6px;
		background: currentColor;
		align-self: center;
	}

	.n {
		font-weight: 400;
		color: var(--faint);
	}

	/* The harness (scopes | agent | tools), joined by hairline connectors. */
	.harness {
		display: grid;
		grid-template-columns: minmax(0, 0.75fr) 136px minmax(0, 1.5fr);
		align-items: center;
		margin-top: 18px;
		padding: 16px 0;
		border-top: 1px solid var(--rule);
		border-bottom: 1px solid var(--rule);
	}

	.scopes,
	.tools {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 6px;
		position: relative;
	}

	.scopes {
		padding-right: 18px;
		border-right: 1px solid var(--line);
	}

	.tools {
		padding-left: 18px;
		border-left: 1px solid var(--line);
	}

	.scopes li,
	.tools li {
		position: relative;
		display: flex;
		align-items: center;
		gap: 7px;
		min-height: 24px;
		min-width: 0;
	}

	.scopes li {
		justify-content: flex-end;
		font-family: var(--font-mono);
		font-size: 11px;
		letter-spacing: 0.04em;
		color: var(--text-2);
	}

	/* Each item's connector to its spine. */
	.scopes li::after,
	.tools li::before {
		content: '';
		position: absolute;
		top: 50%;
		width: 12px;
		height: 1px;
		background: var(--line);
	}

	.scopes li::after {
		right: -18px;
	}

	.tools li::before {
		left: -18px;
	}

	.tick {
		flex: none;
		width: 7px;
		height: 7px;
		background: var(--accent-2);
	}

	.none {
		color: var(--faint);
		font-size: 12px;
	}

	.core {
		position: relative;
		margin: 0 12px;
		padding: 10px 10px 9px;
		border: 1px solid var(--accent-2);
		background: var(--accent-tint);
		display: flex;
		flex-direction: column;
		gap: 3px;
		min-width: 0;
	}

	/* The links from the agent to both spines. */
	.core::before,
	.core::after {
		content: '';
		position: absolute;
		top: 50%;
		width: 13px;
		height: 1px;
		background: var(--line);
	}

	.core::before {
		left: -13px;
	}

	.core::after {
		right: -13px;
	}

	.cname {
		font-size: 15px;
		color: var(--accent);
	}

	.cmodel {
		text-transform: none;
	}

	/* A tool keeps its whole name; its readout wraps under it when the row is short. */
	.tools li {
		flex-wrap: wrap;
		row-gap: 2px;
	}

	.tbox {
		flex: 0 1 auto;
		max-width: 100%;
		padding: 2px 7px;
		border: 1px solid var(--line);
		font-size: 11.5px;
		color: var(--text-2);
	}

	.tools li.bad .tbox {
		border-color: var(--danger-border);
		color: var(--danger);
	}

	.tn {
		flex: none;
		white-space: nowrap;
	}

	.fails {
		color: var(--danger);
	}

	.srow {
		display: flex;
		align-items: center;
		gap: 10px;
		min-height: 36px;
		font-size: 13px;
		min-width: 0;
		border-bottom: 1px solid var(--border-soft);
	}

	.grow {
		flex: 1;
	}

	.small {
		font-size: 12px;
		white-space: nowrap;
	}

	.live {
		color: var(--accent);
	}

	.calls {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
	}

	.calls li {
		display: flex;
		gap: 12px;
		min-height: 28px;
		font-size: 12px;
		min-width: 0;
		align-items: center;
		border-bottom: 1px solid var(--border-soft);
	}

	.calls .t {
		color: var(--text-2);
		white-space: nowrap;
	}

	.item {
		display: flex;
		align-items: center;
		gap: 10px;
		width: 100%;
		min-height: 34px;
		padding: 4px 6px;
		border: 0;
		border-bottom: 1px solid var(--border-soft);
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