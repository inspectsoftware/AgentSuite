<script lang="ts">
	import { call } from '../api';
	import AgentCard from '../components/AgentCard.svelte';
	import Header from '../components/Header.svelte';
	import Icon from '../components/Icon.svelte';
	import { ago, agentColor, bytes, clock, count, plural, repoName, span } from '../format';
	import { arrowNav } from '../keys';
	import { shown } from '../live';
	import { suite } from '../suite.svelte';

	let filter = $state('all');
	let open = $state<string | null>(null);

	const s = $derived(suite.status);
	const on = $derived(suite.online === true);
	const agents = $derived([...new Set([...suite.sessions.map((x) => x.agent), ...suite.rows.slice(0, 200).map((r) => r.agent)])].filter((a) => a !== 'unknown').slice(0, 6));
	const visible = $derived(suite.rows.filter((r) => shown(r, filter)));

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

	async function stop() {
		const a = await suite.confirm({
			title: 'Stop the daemon?',
			body: 'Connected agents lose their AgentSuite session until their apps restart. The brain is kept.',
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
	<Header title="Live" subtitle="Everything connected agents do, as it happens.">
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

	<section aria-label="Status" class="cards">
		<div class="card">
			<div class="k">Daemon</div>
			<div class="v"><span class="dot" class:on class:off={suite.online === false}></span>{on ? 'Running' : suite.online === false ? 'Stopped' : 'Checking'}</div>
			<div class="d">{s ? `pid ${s.pid} · up ${span(s.uptime_secs, true)}` : on ? 'status unavailable' : 'not running'}</div>
		</div>
		<div class="card">
			<div class="k">Search</div>
			<div class="v">{search.value}</div>
			<div class="d ellipsis">{search.sub}</div>
		</div>
		<div class="card">
			<div class="k">Brain</div>
			<div class="v">{s ? plural(s.memories, 'memory', 'memories') : '—'}</div>
			<div class="d">{s ? `${plural(s.entities, 'entity', 'entities')} · ${plural(s.links, 'link', 'links')}` : ''}</div>
		</div>
		<div class="card">
			<div class="k">Sessions</div>
			<div class="v">{s ? `${count(s.sessions_open)} open` : '—'}</div>
			<div class="d">
				{#if s}{count(s.sessions_total)} total ·
					{#if s.flagged}<button type="button" class="link" onclick={() => suite.globalSearch('', true)}>{s.flagged} flagged for review</button>{:else}none flagged{/if}
				{/if}
			</div>
		</div>
		<div class="card">
			<div class="k">Resources</div>
			<div class="v">{s ? bytes(s.rss_bytes) : '—'}</div>
			<div class="d">{s ? `brain.db ${bytes(s.db_bytes)}` : ''}</div>
		</div>
		<div class="card">
			<div class="k">Last sync</div>
			<div class="v">{!s ? '—' : !s.sync ? 'Not set up' : s.sync.last_sync_at ? ago(s.sync.last_sync_at, suite.now) : 'Never'}</div>
			<div class="d ellipsis">{!s ? '' : s.sync ? repoName(s.sync.repo) : 'add a data repo in Settings'}</div>
		</div>
	</section>

	<div class="split">
		<section aria-labelledby="h-agents" class="panel agents">
			<div class="ph">
				<h2 id="h-agents">Connected agents</h2>
				<span class="n">{suite.sessions.length}</span>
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
			<div class="ph wrap">
				<h2 id="h-stream">Live stream</h2>
				<button type="button" class="chip" aria-pressed={filter === 'all'} onclick={() => (filter = 'all')}>All</button>
				{#each agents as a (a)}
					<button type="button" class="chip" aria-pressed={filter === a} onclick={() => (filter = a)}>{a}</button>
				{/each}
				<button type="button" class="chip" aria-pressed={filter === 'writes'} onclick={() => (filter = 'writes')}>Writes only</button>
				{#if on && !suite.live}<span class="faint small" title="The stream reconnects on its own">reconnecting…</span>{/if}
				<button type="button" class="btn sm raised-btn pause" aria-pressed={suite.paused} onclick={() => suite.setPaused(!suite.paused)}>{suite.paused ? 'Resume' : 'Pause'}</button>
			</div>
			{#if suite.paused}
				<div class="paused" role="status">Paused · {plural(suite.waiting.length, 'new event', 'new events')} waiting</div>
			{/if}
			<!-- ↑/↓ only move focus between the row buttons inside. -->
			<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
			<div class="rows" role="list" aria-label="Events, newest first" onkeydown={(e) => arrowNav(e, '.line')}>
				{#each visible as r (r.key)}
					<div class="row" class:open={open === r.key} role="listitem">
						<button type="button" class="line" aria-expanded={open === r.key} onclick={() => (open = open === r.key ? null : r.key)}>
							<span class="time mono">{clock(r.ts)}</span>
							<span class="agent ellipsis" style:color={agentColor(r.agent)}>{r.agent}</span>
							<span class="tool mono ellipsis" class:write={r.write} class:note={r.note} class:failed={r.failed}>{r.tool}</span>
							<span class="sum ellipsis" class:note={r.note}>{r.summary}</span>
							<span class="res" class:failed={r.failed}>{r.result}</span>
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

	.cards {
		display: grid;
		grid-template-columns: repeat(6, minmax(0, 1fr));
		gap: 12px;
	}

	/* Below ~1100px of header the two quieter buttons keep only their icons. */
	@container (max-width: 1100px) {
		.lbl {
			display: none;
		}
	}

	.card {
		background: var(--panel);
		border: 1px solid var(--border);
		border-radius: 12px;
		padding: 14px 16px;
		display: flex;
		flex-direction: column;
		gap: 6px;
		min-width: 0;
	}

	.k {
		font-size: 12px;
		color: var(--muted);
		font-weight: 500;
	}

	.v {
		display: flex;
		align-items: center;
		gap: 8px;
		font-size: 18px;
		font-weight: 600;
		white-space: nowrap;
	}

	.d {
		font-size: 12px;
		color: var(--muted);
		min-height: 17px;
	}

	.link {
		border: 0;
		background: none;
		padding: 0;
		color: var(--primary);
		font-size: inherit;
		text-decoration: underline;
		text-underline-offset: 2px;
	}

	.split {
		display: flex;
		gap: 16px;
		flex: 1;
		min-height: 300px;
	}

	.panel {
		padding: 16px;
		display: flex;
		flex-direction: column;
		gap: 12px;
		min-height: 0;
	}

	.agents {
		flex: 1 1 300px;
		min-width: 260px;
		max-width: 380px;
	}

	.stream {
		flex: 3 1 520px;
		min-width: 0;
	}

	.ph {
		display: flex;
		align-items: center;
		gap: 8px;
	}

	.ph.wrap {
		flex-wrap: wrap;
	}

	h2 {
		font-size: 14px;
		font-weight: 600;
		margin-right: 8px;
	}

	.n {
		font-size: 12px;
		color: var(--muted);
	}

	.small {
		font-size: 12px;
	}

	.pause {
		margin-left: auto;
	}

	.list {
		display: flex;
		flex-direction: column;
		gap: 12px;
		overflow-y: auto;
		min-height: 0;
	}

	.paused {
		font-size: 12px;
		color: var(--warning);
		background: var(--warning-bg);
		border: 1px solid var(--warning-border);
		border-radius: 6px;
		padding: 6px 10px;
	}

	.rows {
		display: flex;
		flex-direction: column;
		gap: 2px;
		overflow-y: auto;
		min-height: 0;
		flex: 1;
	}

	/* Up to 500 rows: the ones out of view skip layout and paint. */
	.row {
		display: flex;
		flex-direction: column;
		border-radius: 8px;
		flex: none;
		content-visibility: auto;
		contain-intrinsic-size: auto 38px;
	}

	.row.open {
		background: var(--raised);
	}

	.line {
		display: flex;
		align-items: center;
		gap: 12px;
		width: 100%;
		text-align: left;
		background: transparent;
		border: 0;
		border-radius: 8px;
		color: inherit;
		padding: 9px 10px;
		font-size: 13px;
		min-height: 38px;
	}

	.line:hover {
		background: var(--raised);
	}

	.time {
		font-size: 12px;
		color: var(--faint);
		flex: 0 0 64px;
	}

	.agent {
		flex: 0 0 104px;
		font-size: 12px;
		font-weight: 600;
	}

	.tool {
		flex: 0 0 132px;
		font-weight: 500;
		color: var(--text);
	}

	.tool.write {
		color: var(--running);
	}

	.tool.note {
		color: var(--muted);
	}

	.tool.failed,
	.res.failed {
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
		font-size: 12px;
		color: var(--muted);
		flex: 0 0 auto;
		white-space: nowrap;
	}

	.detail {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 10px;
		padding: 0 10px 12px 86px;
	}

	.col {
		display: flex;
		flex-direction: column;
		gap: 4px;
		min-width: 0;
	}

	@media (max-width: 1180px) {
		.cards {
			grid-template-columns: repeat(3, minmax(0, 1fr));
		}

		.res {
			display: none;
		}

		.agents {
			max-width: 300px;
		}

		.detail {
			grid-template-columns: minmax(0, 1fr);
			padding-left: 10px;
		}
	}

	@media (max-width: 1100px) {
		.agents {
			min-width: 220px;
			max-width: 240px;
		}

		.agent {
			flex-basis: 84px;
		}

		.tool {
			flex-basis: 112px;
		}
	}
</style>
