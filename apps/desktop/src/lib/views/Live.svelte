<script lang="ts">
	import { call } from '../api';
	import AgentCard from '../components/AgentCard.svelte';
	import Barcode from '../components/Barcode.svelte';
	import Header from '../components/Header.svelte';
	import Icon from '../components/Icon.svelte';
	import { ago, agentColor, bytes, clock, count, plural, repoName, span } from '../format';
	import { arrowNav } from '../keys';
	import { buckets, shown } from '../live';
	import { suite } from '../suite.svelte';

	let filter = $state('all');
	let open = $state<string | null>(null);

	const s = $derived(suite.status);
	const on = $derived(suite.online === true);
	const agents = $derived([...new Set([...suite.sessions.map((x) => x.agent), ...suite.rows.slice(0, 200).map((r) => r.agent)])].filter((a) => a !== 'unknown').slice(0, 6));
	const visible = $derived(suite.rows.filter((r) => shown(r, filter)));
	const recent = $derived(buckets(suite.rows, suite.now, 600_000, 1)[0]);

	const search = $derived.by(() => {
		if (!s) return { value: '—', sub: '' };
		const e = s.embedder;
		const vectors = e === 'ready' || e === 'unloaded';
		if (s.model === 'none' || e === 'disabled') return { value: 'Keyword', sub: 'embeddings off' };
		return {
			value: vectors ? 'Hybrid' : 'Keyword',
			sub: e === 'unloaded' ? `${s.model} · loads on next search` : e.startsWith('failed') ? `${s.model} failed to load, retrying` : `${s.model} ${e}`
		};
	});

	/** What the stream says in one line: who is here and how busy it is. */
	const subtitle = $derived(
		suite.online === false
			? 'The daemon is stopped: agents cannot reach the brain.'
			: `${plural(suite.sessions.length, 'agent', 'agents')} connected · ${plural(recent.calls, 'call', 'calls')} in the last 10 minutes${recent.failed ? ` · ${recent.failed} failed` : ''}`
	);

	async function stop() {
		const a = await suite.confirm({
			title: 'Stop the daemon?',
			body: 'Connected agents lose their Atoma session until their apps restart. The brain is kept.',
			confirm: 'Stop daemon',
			danger: true
		});
		if (a) await suite.stopDaemon();
	}

	async function openFolder() {
		try {
			await call('open_path');
		} catch (e) {
			suite.fail(e);
		}
	}
</script>

<div class="view">
	<Header title="Live" {subtitle}>
		<button type="button" class="btn" disabled={!on || suite.syncing} onclick={() => suite.sync()}>
			{#if suite.syncing}<span class="spin"></span>{:else}<Icon name="sync" />{/if}Sync
		</button>
		<button type="button" class="btn" disabled={!on} aria-label="Snapshot" title="Snapshot the brain now" onclick={() => suite.snapshot()}
			><Icon name="snapshot" /><span class="lbl">Snapshot</span></button
		>
		<button type="button" class="btn" aria-label="Data folder" title="Open the data folder" onclick={openFolder}><Icon name="folder" /><span class="lbl">Data folder</span></button>
		{#if on}
			<button type="button" class="btn danger" disabled={suite.stopping} onclick={stop}><Icon name="stop" />Stop daemon</button>
		{/if}
	</Header>

	<!-- One strip split by hairlines: label, figure, the line under it. -->
	<section aria-label="Status" class="cells">
		<div class="cell">
			<div class="k hud">Daemon</div>
			<div class="v"><span class="dot" class:on class:off={suite.online === false}></span>{on ? 'Running' : suite.online === false ? 'Stopped' : 'Checking'}</div>
			<div class="d">{s ? `pid ${s.pid} · up ${span(s.uptime_secs, true)}` : on ? 'status unavailable' : 'not running'}</div>
		</div>
		<div class="cell">
			<div class="k hud">Search</div>
			<div class="v">{search.value}</div>
			<div class="d ellipsis">{search.sub}</div>
		</div>
		<div class="cell">
			<div class="k hud">Memories</div>
			<div class="v num">{s ? count(s.memories) : '—'}</div>
			<div class="d">{s ? `${plural(s.entities, 'entity', 'entities')} · ${plural(s.links, 'link', 'links')}` : ''}</div>
		</div>
		<div class="cell">
			<div class="k hud">Sessions</div>
			<div class="v num">{s ? `${count(s.sessions_open)} open` : '—'}</div>
			<div class="d">
				{#if s}{count(s.sessions_total)} total ·
					{#if s.flagged}<button type="button" class="link flag" onclick={() => suite.globalSearch('', true)}>{s.flagged} flagged for review</button>{:else}none flagged{/if}
				{/if}
			</div>
		</div>
		<div class="cell">
			<div class="k hud">Resources</div>
			<div class="v num">{s ? bytes(s.rss_bytes) : '—'}</div>
			<div class="d">{s ? `brain.db ${bytes(s.db_bytes)}` : ''}</div>
		</div>
		<div class="cell">
			<div class="k hud">Last sync</div>
			<div class="v">{!s ? '—' : !s.sync ? 'Not set up' : s.sync.last_sync_at ? ago(s.sync.last_sync_at, suite.now) : 'Never'}</div>
			<div class="d ellipsis">{!s ? '' : s.sync ? repoName(s.sync.repo) : 'add a data repo in Settings'}</div>
		</div>
	</section>

	<div class="split">
		<section aria-labelledby="h-agents" class="agents">
			<div class="ph">
				<h2 id="h-agents">Connected agents</h2>
				<span class="n hud">{suite.sessions.length}</span>
			</div>
			<div class="list">
				{#each suite.sessions as session (session.id)}
					<AgentCard s={session} />
				{:else}
					<div class="empty">
						{on ? 'No agent is connected right now.' : 'Start the daemon to see connected agents.'}
						{#if on}<button type="button" class="link" onclick={() => (suite.view = 'settings')}>Connect Claude in Settings</button>{/if}
					</div>
				{/each}
			</div>
		</section>

		<section aria-labelledby="h-stream" class="panel stream">
			<div class="ph">
				<h2 id="h-stream">Live stream</h2>
				<span class="n hud">{count(recent.calls)} in 10 min</span>
				{#if on && !suite.live}<span class="tag ask" title="The stream reconnects on its own">Reconnecting</span>{/if}
				<button type="button" class="btn sm pause" aria-pressed={suite.paused} onclick={() => suite.setPaused(!suite.paused)}>{suite.paused ? 'Resume' : 'Pause'}</button>
			</div>
			<div class="code"><Barcode rows={suite.rows} label="All agents' activity" height={34} n={90} /></div>
			<div class="chips" role="group" aria-label="Show">
				<button type="button" class="chip" aria-pressed={filter === 'all'} onclick={() => (filter = 'all')}>All</button>
				{#each agents as a (a)}
					<button type="button" class="chip" aria-pressed={filter === a} onclick={() => (filter = a)}>{a}</button>
				{/each}
				<button type="button" class="chip" aria-pressed={filter === 'writes'} onclick={() => (filter = 'writes')}>Writes only</button>
			</div>
			{#if suite.paused}
				<div class="paused" role="status"><span class="tag ask">Paused</span>{plural(suite.waiting.length, 'new event', 'new events')} waiting</div>
			{/if}
			<!-- ↑/↓ only move focus between the row buttons inside. -->
			<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
			<div class="rows" role="list" aria-label="Events, newest first" onkeydown={(e) => arrowNav(e, '.line')}>
				{#each visible as r (r.key)}
					<div class="row" class:open={open === r.key} role="listitem">
						<button type="button" class="line" aria-expanded={open === r.key} onclick={() => (open = open === r.key ? null : r.key)}>
							<span class="time mono">{clock(r.ts)}</span>
							<span class="agent ellipsis"><span class="adot" style:background={agentColor(r.agent)}></span>{r.agent}</span>
							<span class="tool mono ellipsis" class:write={r.write} class:note={r.note} class:failed={r.failed}>{r.tool}</span>
							<span class="sum ellipsis" class:note={r.note}>{r.summary}</span>
							{#if r.failed}<span class="tag bad rtag">{r.result.replace(/^failed · /, '')}</span>{:else}<span class="res mono">{r.result}</span>{/if}
						</button>
						{#if open === r.key}
							<div class="detail">
								<div class="col">
									<div class="label-caps">Arguments</div>
									<pre class="pre">{r.args ?? (r.note ? r.summary : '(none)')}</pre>
								</div>
								<div class="col">
									<div class="label-caps">Result</div>
									<pre class="pre">{r.out ?? r.result ?? '(none)'}</pre>
								</div>
							</div>
						{/if}
					</div>
				{:else}
					<div class="empty">
						{#if !on}Start the daemon to see live activity.{:else if filter !== 'all'}Nothing matches this filter yet.{:else}Waiting for agents. Every call, write and note shows up here as it happens.{/if}
					</div>
				{/each}
			</div>
		</section>
	</div>
</div>

<style>
	.view {
		display: flex;
		flex-direction: column;
		gap: 20px;
		height: 100%;
		min-height: 0;
		overflow-y: auto;
	}

	/* Six cells sharing hairlines: the gap shows the rule behind them. */
	.cells {
		display: grid;
		grid-template-columns: repeat(6, minmax(0, 1fr));
		gap: 1px;
		background: var(--rule);
		border: 1px solid var(--rule);
	}

	/* Below ~1100px of header the two quieter buttons keep only their icons. */
	@container (max-width: 1100px) {
		.lbl {
			display: none;
		}
	}

	.cell {
		background: var(--panel);
		padding: 14px 16px 15px;
		display: flex;
		flex-direction: column;
		gap: 8px;
		min-width: 0;
	}

	.k::before {
		content: '';
		display: inline-block;
		width: 6px;
		height: 6px;
		margin-right: 8px;
		vertical-align: 1px;
		background: var(--control);
	}

	.v {
		display: flex;
		align-items: center;
		gap: 10px;
		font-size: 24px;
		font-weight: 300;
		line-height: 1.1;
		letter-spacing: -0.02em;
		white-space: nowrap;
	}

	.v .dot {
		flex-basis: 9px;
		width: 9px;
		height: 9px;
	}

	.d {
		font-size: 12px;
		color: var(--muted);
		min-height: 17px;
	}

	.flag {
		color: var(--warning);
		text-decoration-color: var(--warning-border);
	}

	.split {
		display: flex;
		gap: 16px;
		flex: 1;
		min-height: 300px;
	}

	.agents {
		flex: 1 1 300px;
		min-width: 260px;
		max-width: 380px;
		display: flex;
		flex-direction: column;
		gap: 12px;
		min-height: 0;
	}

	.stream {
		flex: 3 1 520px;
		min-width: 0;
		padding: 16px 16px 0;
		display: flex;
		flex-direction: column;
		gap: 12px;
		min-height: 0;
	}

	.ph {
		display: flex;
		align-items: center;
		gap: 12px;
		min-height: 28px;
	}

	.n {
		color: var(--faint);
	}

	.pause {
		margin-left: auto;
	}

	.list {
		display: flex;
		flex-direction: column;
		gap: 1px;
		background: var(--rule);
		border: 1px solid var(--rule);
		overflow-y: auto;
		min-height: 0;
	}

	.list .empty {
		background: var(--panel);
		border: 0;
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 6px;
	}

	.code {
		padding-bottom: 2px;
		border-bottom: 1px solid var(--rule);
	}

	.chips {
		display: flex;
		flex-wrap: wrap;
		gap: 6px;
	}

	.paused {
		display: flex;
		align-items: center;
		gap: 10px;
		font-size: 12px;
		color: var(--warning);
	}

	.rows {
		display: flex;
		flex-direction: column;
		overflow-y: auto;
		min-height: 0;
		flex: 1;
		margin: 0 -16px;
		border-top: 1px solid var(--rule);
	}

	.rows .empty {
		margin: 16px;
	}

	/* Up to 500 rows: the ones out of view skip layout and paint. */
	.row {
		display: flex;
		flex-direction: column;
		flex: none;
		border-bottom: 1px solid var(--border-soft);
		content-visibility: auto;
		contain-intrinsic-size: auto 38px;
	}

	.row.open {
		background: var(--raised);
	}

	.line {
		display: flex;
		align-items: center;
		gap: 14px;
		width: 100%;
		text-align: left;
		background: transparent;
		border: 0;
		color: inherit;
		padding: 0 16px;
		font-size: 13px;
		min-height: 38px;
	}

	.line:hover {
		background: var(--raised);
	}

	.time {
		font-size: 11.5px;
		color: var(--faint);
		flex: 0 0 62px;
		font-variant-numeric: tabular-nums;
	}

	.agent {
		flex: 0 0 116px;
		display: flex;
		align-items: center;
		gap: 8px;
		font-size: 12.5px;
		color: var(--text-2);
	}

	.adot {
		flex: 0 0 7px;
		height: 7px;
		border-radius: 50%;
	}

	.tool {
		flex: 0 0 138px;
		font-size: 12px;
		color: var(--muted);
	}

	.tool.write {
		color: var(--accent);
	}

	.tool.note {
		color: var(--faint);
	}

	.tool.failed {
		color: var(--danger);
	}

	.sum {
		flex: 1;
		min-width: 0;
		color: var(--text);
	}

	.sum.note {
		font-style: italic;
		color: var(--text-2);
	}

	.res {
		font-size: 11.5px;
		color: var(--faint);
		flex: 0 0 auto;
		white-space: nowrap;
	}

	.detail {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 12px;
		padding: 2px 16px 14px 92px;
	}

	.col {
		display: flex;
		flex-direction: column;
		gap: 6px;
		min-width: 0;
	}

	@media (max-width: 1180px) {
		.cells {
			grid-template-columns: repeat(3, minmax(0, 1fr));
		}

		.res,
		.rtag {
			display: none;
		}

		.agents {
			max-width: 300px;
		}

		.detail {
			grid-template-columns: minmax(0, 1fr);
			padding-left: 16px;
		}
	}

	@media (max-width: 1100px) {
		.agents {
			min-width: 220px;
			max-width: 240px;
		}

		.agent {
			flex-basis: 92px;
		}

		.tool {
			flex-basis: 112px;
		}
	}
</style>
