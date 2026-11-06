<script lang="ts">
	import { untrack } from 'svelte';
	import { api, qs, toProblem, type Approval, type PluginReview as Review, type Problem } from '../api';
	import { wordDiff } from '../diff';
	import Header from '../components/Header.svelte';
	import PluginReview from '../components/PluginReview.svelte';
	import { scopeText } from '../components/Scopes.svelte';
	import { ago, agentColor, sid, span, stamp } from '../format';
	import { suite } from '../suite.svelte';

	let tab = $state<'pending' | 'decided'>('pending');
	let items = $state<Approval[]>([]);
	let next = $state<string | null>(null);
	let loading = $state(false);
	let problem = $state<Problem | null>(null);
	let notes = $state<Record<string, string>>({});
	/** Ids being decided: their buttons stay disabled, so one click is one decision. */
	let busy = $state<Set<string>>(new Set());
	let seq = 0;

	const KIND: Record<string, string> = {
		scope: 'Scope request',
		delete: 'Bulk delete',
		plugin: 'New plugin',
		env_network: 'Network environment',
		env_secrets: 'Environment secrets',
		terminal: 'Terminal command'
	};
	const list = (v: unknown) => (Array.isArray(v) ? v.map(String) : []);

	async function load(more = false) {
		const n = ++seq;
		loading = true;
		try {
			const r = await api<{ approvals: Approval[]; next_cursor: string | null }>(
				'GET',
				`/api/approvals${qs({ status: tab === 'pending' ? 'pending' : '', limit: 100, cursor: more ? next : null })}`
			);
			if (n !== seq) return;
			const rows = tab === 'pending' ? r.approvals : r.approvals.filter((a) => a.status !== 'pending');
			items = more ? [...items, ...rows] : rows;
			next = r.next_cursor;
			problem = null;
			if (tab === 'pending' && !more) suite.pending = rows.length;
		} catch (e) {
			if (n === seq) problem = toProblem(e);
		} finally {
			if (n === seq) loading = false;
		}
	}

	async function decide(a: Approval, approve: boolean) {
		if (busy.has(a.id)) return;
		busy = new Set([...busy, a.id]);
		try {
			const note = notes[a.id]?.trim();
			await api('POST', `/api/approvals/${encodeURIComponent(a.id)}/${approve ? 'approve' : 'deny'}`, note ? { note } : {});
			suite.toast(`${approve ? 'Approved' : 'Denied'} ${a.id}: ${a.subject}`);
			delete notes[a.id];
		} catch (e) {
			suite.fail(e);
		} finally {
			busy = new Set([...busy].filter((x) => x !== a.id));
			load();
			suite.loadCounts();
		}
	}

	/** Seconds until it expires (and counts as denied), or null. */
	const left = (a: Approval) => (a.expires_at ? (new Date(a.expires_at).getTime() - suite.now) / 1000 : null);
	const str = (v: unknown) => (typeof v === 'string' ? v : v === undefined || v === null ? '' : JSON.stringify(v, null, 2));

	$effect(() => {
		void tab;
		if (suite.online) untrack(() => load());
	});

	$effect(() =>
		suite.onEventAny((e) => {
			if (e.type === 'event' && e.event.startsWith('approval.')) load();
		})
	);
</script>

<div class="view">
	<Header title="Approvals" subtitle="What agents asked to do that needs you first. Unanswered requests expire as denied." />

	<div class="tabs" role="tablist" aria-label="Approvals">
		<button type="button" role="tab" class="tab" aria-selected={tab === 'pending'} onclick={() => (tab = 'pending')}>Waiting · {suite.pending}</button>
		<button type="button" role="tab" class="tab" aria-selected={tab === 'decided'} onclick={() => (tab = 'decided')}>Decided</button>
	</div>

	<div class="list">
		{#each items as a (a.id)}
			{@const t = left(a)}
			<article class="card" aria-labelledby="ap-{a.id}">
				<div class="r1">
					<span class="tag k-{a.kind}" class:ask={a.status === 'pending'}>{KIND[a.kind] ?? a.kind}</span>
					<h2 id="ap-{a.id}" class="subject mono">{a.subject}</h2>
					<span class="mono faint">{a.id}</span>
					{#if a.status === 'pending' && t !== null}
						<span class="exp num" class:soon={t < 3600} title="Expires {stamp(a.expires_at)}; then it counts as denied">{t > 0 ? `expires in ${span(t, true)}` : 'expiring'}</span>
					{:else if a.status !== 'pending'}
						{@const tone = a.status === 'approved' ? 'ok' : a.status === 'denied' || a.status === 'expired' ? 'bad' : ''}
						<span class="st num"><span class="tag {tone}">{a.status}</span>{a.decided_by ? ` by ${a.decided_by}` : ''} · {ago(a.decided_at ?? a.created_at, suite.now)}</span>
					{/if}
				</div>
				<div class="who">
					<button type="button" class="link agent" style:color={agentColor(a.agent)} onclick={() => suite.openDrawer({ kind: 'agent', id: a.agent, label: a.agent })}>{a.agent}</button>
					<span class="muted">asked {ago(a.created_at, suite.now)}{a.session ? ` in ${sid(a.session)}` : ''} · {stamp(a.created_at)}</span>
				</div>
				<!-- A plugin's reason is its own description, which the review shows marked as the plugin's. -->
				{#if a.reason && a.kind !== 'plugin'}<p class="why"><span class="label-caps">Why</span> {a.reason}</p>{/if}
				{#if a.note}<p class="why"><span class="label-caps">Your note</span> {a.note}</p>{/if}

				<div class="preview">
					{#if a.kind === 'scope'}
						<p>{a.preview?.grants ?? scopeText(a.subject)}</p>
						{#if a.preview?.agent_scopes}<p class="muted small">{a.agent} holds now: <span class="mono">{a.preview.agent_scopes.join(', ') || 'nothing'}</span></p>{/if}
					{:else if a.kind === 'delete'}
						{@const list = a.preview?.items ?? (Array.isArray(a.details?.ids) ? (a.details.ids as string[]).map((id) => ({ id, found: true, title: undefined, kind: undefined, forgotten: false })) : [])}
						{@const n = `${list.length} item${list.length === 1 ? '' : 's'}`}
						<p class="small muted">
							{#if a.status === 'pending'}Forgets {n} as you (each can be restored from Forgotten for 30 days):{:else if a.status === 'approved'}Forgot {n} as you (each can be restored from Forgotten for 30 days):{:else}Would have forgotten {n}:{/if}
						</p>
						<ul class="items">
							{#each list as it (it.id)}
								<li>
									<span class="mono faint">{it.id}</span>
									{#if it.kind}<span class="kind {it.kind}">{it.kind}</span>{/if}
									{#if !it.found}<span class="faint">no longer exists</span>{:else}
										<button
											type="button"
											class="link ellipsis"
											onclick={() => suite.openDrawer({ kind: it.id.startsWith('e') ? 'entity' : 'memory', id: it.id, label: it.title ?? it.id })}>{it.title ?? it.id}</button
										>
										{#if it.forgotten}<span class="faint small">{a.status === 'pending' ? 'already forgotten' : 'forgotten'}</span>{/if}
									{/if}
								</li>
							{/each}
						</ul>
					{:else if a.kind === 'plugin' && a.details}
						<PluginReview r={a.details as Review} max="420px" />
					{:else if (a.kind === 'env_network' || a.kind === 'env_secrets') && a.details}
						{@const d = a.details}
						<p>
							{#if a.kind === 'env_network'}Jobs in env <span class="mono">{a.subject}</span> get network access: they can reach the internet and this network.{:else}Jobs in env
								<span class="mono">{a.subject}</span> get these secrets from your OS keychain as environment variables (redacted from their output and logs):{/if}
						</p>
						<dl class="dl">
							<div><dt>Built from</dt><dd class="mono">{d.image ?? (d.python_version ? `python ${d.python_version}` : 'the default Python')}</dd></div>
							<div><dt>Packages</dt><dd class="mono">{list(d.packages).join(', ') || 'none'}</dd></div>
							<div><dt>Network</dt><dd>{d.network ? 'yes' : 'no'}</dd></div>
							<div><dt>Secrets</dt><dd class="mono">{list(d.secrets).join(', ') || 'none'}</dd></div>
						</dl>
						{#if a.kind === 'env_secrets' && a.status === 'pending'}<p class="small muted">Store their values in Settings › Secrets; the env's jobs fail until they are there.</p>{/if}
					{:else if a.kind === 'terminal'}
						<p class="small muted">
							{#if a.status === 'pending'}Runs this command once, on this computer, with your account's rights:{:else if a.used_at}Ran {ago(a.used_at, suite.now)}:{:else}This command:{/if}
						</p>
						<pre class="pre">{str(a.details?.command ?? a.subject)}</pre>
						<dl class="dl">
							<div><dt>In</dt><dd class="mono">{str(a.details?.cwd ?? 'the home folder')}</dd></div>
							<div><dt>Shell</dt><dd>{str(a.details?.shell ?? '')}</dd></div>
						</dl>
						{#if a.details?.grants}<p class="small muted">Approving also lets {a.agent} use the terminal connector; each later command still asks you.</p>{/if}
					{:else if a.details && 'before' in a.details && 'after' in a.details}
						<div class="diff">
							{#each wordDiff(str(a.details.before), str(a.details.after)) as s, i (i)}<span class={s.op}>{s.text}</span>{/each}
						</div>
					{:else if a.details && Object.keys(a.details).length}
						<pre class="pre">{str(a.details)}</pre>
					{/if}
				</div>

				{#if a.status === 'pending'}
					<div class="decide">
						<label class="sr-only" for="note-{a.id}">Note for {a.id} (optional)</label>
						<input id="note-{a.id}" class="input" placeholder="Note for {a.agent} (optional)" maxlength="500" bind:value={notes[a.id]} />
						<button type="button" class="btn md outline danger-text" disabled={busy.has(a.id)} onclick={() => decide(a, false)}>Deny</button>
						<button type="button" class="btn md primary" disabled={busy.has(a.id)} onclick={() => decide(a, true)}>
							{#if busy.has(a.id)}<span class="spin"></span>{/if}Approve
						</button>
					</div>
				{/if}
			</article>
		{:else}
			<div class="empty">
				{#if problem}{problem.offline ? 'Start the daemon to see approvals.' : problem.message}{:else if suite.online === false}Start the daemon to see approvals.{:else if loading}Loading…{:else if tab === 'pending'}Nothing is waiting for you. Agents ask here when they need a scope, want to delete many items, add a plugin, or give an environment network access or secrets.{:else}No decisions yet.{/if}
			</div>
		{/each}
	</div>
	{#if next}<button type="button" class="btn md outline more" disabled={loading} onclick={() => load(true)}>Load more</button>{/if}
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

	/* Approval tiles sharing hairlines: the gap shows the rule behind them. */
	.list {
		display: flex;
		flex-direction: column;
		gap: 1px;
		background: var(--rule);
		border: 1px solid var(--rule);
	}

	.list .empty {
		background: var(--panel);
		border: 0;
	}

	.card {
		background: var(--panel);
		padding: 16px 18px;
		display: flex;
		flex-direction: column;
		gap: 10px;
	}

	.r1 {
		display: flex;
		align-items: center;
		gap: 10px;
		flex-wrap: wrap;
	}

	/* The subject is a value: keep its case. */
	.subject {
		font-size: 13px;
		color: var(--text);
		text-transform: none;
		letter-spacing: normal;
		overflow-wrap: anywhere;
	}

	.exp {
		margin-left: auto;
		font-size: 12px;
		color: var(--muted);
	}

	.exp.soon {
		color: var(--warning);
	}

	.st {
		margin-left: auto;
		font-size: 12px;
		color: var(--muted);
	}

	.st .tag {
		margin-right: 2px;
	}

	.who {
		display: flex;
		align-items: baseline;
		gap: 8px;
		flex-wrap: wrap;
		font-size: 13px;
	}

	.agent {
		font-weight: 600;
		text-decoration: none;
	}

	.why {
		font-size: 13px;
		color: var(--text-2);
		overflow-wrap: anywhere;
	}

	.why .label-caps {
		margin-right: 6px;
	}

	.preview {
		display: flex;
		flex-direction: column;
		gap: 6px;
		font-size: 13px;
		overflow-wrap: anywhere;
	}

	.preview:empty {
		display: none;
	}

	.small {
		font-size: 12px;
	}

	.items {
		list-style: none;
		margin: 0;
		padding: 0;
		background: var(--ground);
		border: 1px solid var(--rule);
		display: flex;
		flex-direction: column;
		max-height: 240px;
		overflow-y: auto;
	}

	.items li {
		display: flex;
		align-items: center;
		gap: 8px;
		min-width: 0;
		padding: 6px 10px;
		border-bottom: 1px solid var(--border-soft);
	}

	.items li:last-child {
		border-bottom: 0;
	}

	.diff {
		white-space: pre-wrap;
		background: var(--ground);
		border: 1px solid var(--rule);
		padding: 10px;
	}

	.add {
		background: var(--diff-add);
	}

	.del {
		background: var(--diff-del);
		text-decoration: line-through;
	}

	.decide {
		display: flex;
		align-items: center;
		gap: 8px;
		border-top: 1px solid var(--border-soft);
		padding-top: 12px;
	}

	.decide .input {
		flex: 1;
		height: 34px;
	}

	.more {
		align-self: center;
	}
</style>
