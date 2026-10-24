<script lang="ts">
	import { untrack } from 'svelte';
	import { api, qs, toProblem, type Plugin, type Problem, type TimelineEvent } from '../api';
	import Header from '../components/Header.svelte';
	import Icon from '../components/Icon.svelte';
	import PluginReview from '../components/PluginReview.svelte';
	import { ago, agentColor, plural, stamp } from '../format';
	import { bare } from '../live';
	import { capText, pluginTone, unwrapUntrusted } from '../plugins';
	import { suite } from '../suite.svelte';

	let plugins = $state<Plugin[] | null>(null);
	let problem = $state<Problem | null>(null);
	let picked = $state<string | null>(null);
	let detail = $state<Plugin | null>(null);
	let detailProblem = $state<string | null>(null);
	let calls = $state<TimelineEvent[] | null>(null);
	let tab = $state<'source' | 'calls' | 'log'>('source');
	let seq = 0;
	let soon = false;

	async function load() {
		try {
			plugins = (await api<{ plugins: Plugin[] }>('GET', '/api/plugins')).plugins;
			problem = null;
			if (!picked && plugins.length) pick(plugins[0].name);
			else if (picked) loadDetail(picked);
		} catch (e) {
			problem = toProblem(e);
		}
	}

	function pick(name: string) {
		if (picked !== name) [detail, calls, tab] = [null, null, 'source'];
		picked = name;
		loadDetail(name);
	}

	async function loadDetail(name: string) {
		const n = ++seq;
		try {
			const d = await api<Plugin>('GET', `/api/plugins/${encodeURIComponent(name)}`);
			if (n !== seq) return;
			[detail, detailProblem] = [d, null];
			const r = await api<{ events: TimelineEvent[] }>('GET', `/api/timeline${qs({ tool: d.tool, limit: 50 })}`);
			if (n === seq) calls = r.events;
		} catch (e) {
			if (n === seq) detailProblem = toProblem(e).message;
		}
	}

	/** Reloads once, 400 ms from the first ask. */
	function later() {
		if (soon) return;
		soon = true;
		setTimeout(() => ((soon = false), load()), 400);
	}

	$effect(() => {
		if (suite.online) untrack(() => load());
	});

	$effect(() =>
		suite.onEventAny((e) => {
			if (e.type === 'event' && (e.event === 'plugin.loaded' || e.event.startsWith('approval.'))) later();
			else if (e.type === 'call' && (e.tool.startsWith('plugin') || e.tool === 'plugins_create')) later();
		})
	);

	const TONE: Record<string, string> = { ok: 'running', ask: 'waits for you', run: 'building', bad: 'off' };
	const review = () => (suite.view = 'approvals');
</script>

<div class="view">
	<Header title="Plugins" subtitle="Tools agents wrote, sandboxed in WebAssembly; each one ran only after you approved it." search={false}>
		<button type="button" class="btn outline" disabled={!suite.online} onclick={load}><Icon name="refresh" />Refresh</button>
	</Header>

	<div class="cols">
		<section class="panel listp" aria-label="Plugins">
			<div class="pl" role="listbox" aria-label="Plugins">
				{#each plugins ?? [] as p (p.name)}
					<button type="button" role="option" class="row" aria-selected={picked === p.name} onclick={() => pick(p.name)}>
						<span class="dot t-{pluginTone(p.state)}" aria-label={TONE[pluginTone(p.state)]}></span>
						<span class="mono nm ellipsis">{p.name}</span>
						<span class="st t-{pluginTone(p.state)}">{p.state}</span>
						<span class="small sub2 ellipsis">v{p.version} · {p.language} · {plural(p.calls, 'call', 'calls')}{p.latest ? ` · v${p.latest.version} ${p.latest.state}` : ''}</span>
					</button>
				{:else}
					<div class="empty">
						{#if problem}{problem.offline ? 'Start the daemon to see plugins.' : problem.message}{:else if suite.online === false}Start the daemon to see plugins.{:else if !plugins}Loading…{:else}No plugins yet. An agent writes one with plugins_create; you approve it in Approvals before it runs.{/if}
					</div>
				{/each}
			</div>
		</section>

		<section class="panel detail" aria-label="Plugin">
			{#if detail}
				{@const latest = detail.latest}
				<div class="dh">
					<h2 class="mono">{detail.name}</h2>
					<span class="st t-{pluginTone(detail.state)}">{detail.state}</span>
					<span class="muted small">v{detail.version} · {detail.language} · tool <span class="mono">{detail.tool}</span> · {plural(detail.calls, 'call', 'calls')}</span>
				</div>
				<div class="chips">
					{#each detail.capabilities as c (c)}<span class="sc mono" title={capText(c)}>{c}</span>{:else}<span class="faint small">no capabilities: it only computes on its input</span>{/each}
					{#each detail.http_allow ?? [] as d (d)}<span class="sc mono net" title="http-fetch may reach it">{d}</span>{/each}
				</div>
				{#if detail.state === 'pending'}
					<div class="ask"><span>This version waits for your approval{detail.approval ? ` (${detail.approval})` : ''}.</span><button type="button" class="btn sm primary" onclick={review}>Review in Approvals</button></div>
				{:else if detail.note}
					<p class="small muted">{detail.note}</p>
				{/if}
				{#if latest}
					<div class="ask">
						<span>v{latest.version} is {latest.state}{latest.note ? `: ${latest.note}` : ''}{latest.errors?.length ? `: ${latest.errors.join('; ')}` : ''}</span>
						{#if latest.state === 'pending'}<button type="button" class="btn sm primary" onclick={review}>Review in Approvals</button>{/if}
					</div>
				{/if}
				{#each detail.errors ?? [] as e, i (i)}<p class="err small">{e}</p>{/each}
				{#if detail.last_error}<p class="err small">Last call failed: {detail.last_error}</p>{/if}

				<div class="tabs" role="tablist" aria-label="Plugin">
					<button type="button" role="tab" class="tab" aria-selected={tab === 'source'} onclick={() => (tab = 'source')}>Source</button>
					<button type="button" role="tab" class="tab" aria-selected={tab === 'calls'} onclick={() => (tab = 'calls')}>Calls{calls ? ` · ${calls.length}${calls.length === 50 ? '+' : ''}` : ''}</button>
					<button type="button" role="tab" class="tab" aria-selected={tab === 'log'} onclick={() => (tab = 'log')}>Build log</button>
				</div>

				{#if tab === 'source'}
					{#if detail.review}
						<p class="small muted">
							What you {detail.review.status === 'approved' ? 'approved' : detail.review.status === 'pending' ? 'are asked to approve' : detail.review.status === 'denied' ? 'denied' : 'were asked'}{detail.review.decided_at
								? ` ${ago(detail.review.decided_at, suite.now)} (${stamp(detail.review.decided_at)})`
								: ''}{detail.review.approval ? ` in ${detail.review.approval}` : ''}: the exact source and manifest that run.
						</p>
						<PluginReview r={detail.review} />
					{:else}
						<div class="empty">No approval was filed for this version (its build failed), so nothing of it ever ran.</div>
					{/if}
				{:else if tab === 'calls'}
					<table class="tbl">
						<thead><tr><th>When</th><th>Agent</th><th>Result</th></tr></thead>
						<tbody>
							{#each calls ?? [] as e (e.id)}
								<tr>
									<td class="small nowrap" title={stamp(e.ts)}>{ago(e.ts, suite.now)}</td>
									<td class="small"><span style:color={agentColor(e.agent ?? '')}>{e.agent}</span>{e.session ? ` · ${e.session}` : ''}</td>
									<td class="small" class:bad={e.summary.includes('failed')}>{bare(detail.tool, e.summary)}</td>
								</tr>
							{:else}
								<tr><td colspan="3" class="muted small">{calls ? 'Not called yet.' : 'Loading…'}</td></tr>
							{/each}
						</tbody>
					</table>
				{:else}
					<pre class="pre log">{unwrapUntrusted(detail.log) || 'No build output kept.'}</pre>
				{/if}
			{:else}
				<div class="empty">{detailProblem ?? (plugins?.length ? 'Loading…' : 'Pick a plugin to read its source, what it may use and its calls.')}</div>
			{/if}
		</section>
	</div>
</div>

<style>
	.view {
		display: flex;
		flex-direction: column;
		gap: 16px;
		height: 100%;
		min-height: 0;
	}

	.cols {
		flex: 1;
		min-height: 0;
		display: grid;
		grid-template-columns: minmax(240px, 320px) minmax(0, 1fr);
		gap: 16px;
		padding-bottom: 16px;
	}

	.listp {
		min-height: 0;
		padding: 8px;
		display: flex;
		flex-direction: column;
	}

	.pl {
		flex: 1;
		min-height: 0;
		overflow-y: auto;
		display: flex;
		flex-direction: column;
		gap: 2px;
	}

	.row {
		display: grid;
		grid-template-columns: 10px minmax(0, 1fr) auto;
		align-items: center;
		gap: 2px 8px;
		padding: 8px 10px;
		border: 0;
		border-radius: 6px;
		background: transparent;
		text-align: left;
		font-size: 13px;
		white-space: normal;
	}

	.row:hover {
		background: var(--raised);
	}

	.row[aria-selected='true'] {
		background: var(--selected);
	}

	.nm {
		font-weight: 600;
	}

	.sub2 {
		grid-column: 2 / -1;
		color: var(--muted);
	}

	.small {
		font-size: 12px;
	}

	.st {
		font-size: 11px;
		font-weight: 600;
		padding: 1px 8px;
		border-radius: 9px;
		background: var(--hover);
		color: var(--muted);
		white-space: nowrap;
	}

	.st.t-ok {
		background: color-mix(in srgb, var(--running) 16%, transparent);
		color: var(--running);
	}

	.st.t-ask {
		background: var(--warning-bg);
		color: var(--warning);
	}

	.st.t-run {
		background: var(--primary-soft);
		color: var(--primary-soft-text);
	}

	.st.t-bad {
		background: var(--danger-bg);
		color: var(--danger);
	}

	.dot.t-ok {
		background: var(--running);
	}

	.dot.t-ask {
		background: var(--warning);
	}

	.dot.t-run {
		background: var(--primary);
	}

	.dot.t-bad {
		background: var(--danger);
	}

	.detail {
		min-height: 0;
		overflow-y: auto;
		padding: 16px 18px;
		display: flex;
		flex-direction: column;
		gap: 12px;
		min-width: 0;
	}

	.dh {
		display: flex;
		align-items: center;
		gap: 10px;
		flex-wrap: wrap;
	}

	h2 {
		font-size: 16px;
		font-weight: 600;
	}

	.chips {
		display: flex;
		flex-wrap: wrap;
		gap: 4px;
	}

	.sc {
		font-size: 11px;
		padding: 1px 6px;
		border-radius: 4px;
		background: var(--hover);
		color: var(--text-2);
		white-space: nowrap;
	}

	.sc.net {
		background: var(--warning-bg);
		color: var(--warning);
	}

	.ask {
		display: flex;
		align-items: center;
		gap: 12px;
		padding: 8px 12px;
		border-radius: 8px;
		background: var(--warning-bg);
		border: 1px solid var(--warning-border);
		color: var(--warning);
		font-size: 13px;
	}

	.ask span {
		flex: 1;
		overflow-wrap: anywhere;
	}

	.err {
		color: var(--danger);
		overflow-wrap: anywhere;
		margin: 0;
	}

	.bad {
		color: var(--danger);
	}

	.tbl {
		width: 100%;
		border-collapse: collapse;
		font-size: 13px;
	}

	.tbl th {
		text-align: left;
		font-size: 11px;
		font-weight: 600;
		letter-spacing: 0.04em;
		text-transform: uppercase;
		color: var(--muted);
		padding: 0 10px 8px;
		border-bottom: 1px solid var(--border);
	}

	.tbl td {
		padding: 8px 10px;
		border-bottom: 1px solid var(--border-soft);
		overflow-wrap: anywhere;
	}

	.num {
		text-align: right;
		white-space: nowrap;
	}

	.nowrap {
		white-space: nowrap;
	}

	.log {
		max-height: 60vh;
	}
</style>
