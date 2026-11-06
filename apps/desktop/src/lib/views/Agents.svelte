<script lang="ts">
	import { untrack } from 'svelte';
	import { api, qs, toProblem, type Problem, type Session } from '../api';
	import AgentCard from '../components/AgentCard.svelte';
	import Header from '../components/Header.svelte';
	import { ago, agentColor, sid, span, stamp } from '../format';
	import { suite } from '../suite.svelte';

	let sessions = $state<Session[]>([]);
	let next = $state<string | null>(null);
	let loading = $state(false);
	let problem = $state<Problem | null>(null);
	let open = $state<string | null>(null);

	async function load(more = false) {
		loading = true;
		try {
			const r = await api<{ sessions: Session[]; next_cursor: string | null }>('GET', `/api/sessions${qs({ limit: 50, cursor: more ? next : null })}`);
			sessions = more ? [...sessions, ...r.sessions] : r.sessions;
			next = r.next_cursor;
			problem = null;
		} catch (e) {
			problem = toProblem(e);
		} finally {
			loading = false;
		}
	}

	$effect(() => {
		// Reload when the daemon comes up and whenever a session opens or closes.
		void suite.sessions.length;
		if (suite.online) untrack(() => load());
	});

	const duration = (s: Session) => span((new Date(s.ended_at ?? suite.now).getTime() - new Date(s.started_at).getTime()) / 1000, !s.ended_at);
	const nextText = (n: Session['next']) => (n ?? []).map((x) => (typeof x === 'string' ? x : x.text));
</script>

<div class="view">
	<Header title="Agents" subtitle="Who is connected, and every session they ran." />

	<section aria-labelledby="h-now" class="block">
		<h2 id="h-now">Connected now <span class="n">{suite.sessions.length}</span></h2>
		<div class="cards">
			{#each suite.sessions as s (s.id)}
				<AgentCard {s} />
			{:else}
				<div class="empty panel">{suite.online ? 'No agent is connected right now.' : 'Start the daemon to see connected agents.'}</div>
			{/each}
		</div>
	</section>

	<section aria-labelledby="h-recent" class="block grow">
		<h2 id="h-recent">Sessions</h2>
		<div class="panel table">
			<div class="thead" aria-hidden="true">
				<span>Session</span><span>Agent</span><span>Project · purpose</span><span>Started</span><span>Ran</span><span class="num">Calls</span><span class="num">Writes</span>
			</div>
			<div class="tbody">
				{#each sessions as s (s.id)}
					<!-- An open session's counts move with every call; the card's copy is live. -->
					{@const c = (!s.ended_at && suite.sessions.find((x) => sid(x.id) === sid(s.id))) || s}
					<div class="srow" class:open={open === sid(s.id)}>
						<button type="button" class="line" aria-expanded={open === sid(s.id)} onclick={() => (open = open === sid(s.id) ? null : sid(s.id))}>
							<span class="mono">{sid(s.id)}</span>
							<span class="agent ellipsis" style:color={agentColor(s.agent)}>{s.agent}</span>
							<span class="ellipsis">{[s.project?.name, s.purpose].filter(Boolean).join(' · ') || '—'}</span>
							<span class="muted">{ago(s.started_at, suite.now)}</span>
							<span class="muted ellipsis">
								{#if s.ended_at}{duration(s)}{s.end_kind && s.end_kind !== 'explicit' ? ` · ${s.end_kind === 'human' ? 'ended by you' : 'auto-closed'}` : ''}{:else}<span class="live">open · {duration(s)}</span>{/if}
							</span>
							<span class="num">{c.calls}</span>
							<span class="num">{c.writes}</span>
						</button>
						{#if open === sid(s.id)}
							<div class="more">
								<div><span class="label-caps">Model</span><span class="mono">{s.model ?? '—'}</span></div>
								<div><span class="label-caps">Client</span><span class="mono">{s.client ?? '—'}</span></div>
								<div><span class="label-caps">Started</span><span>{stamp(s.started_at)}</span></div>
								<div><span class="label-caps">Ended</span><span>{s.ended_at ? stamp(s.ended_at) : 'still open'}</span></div>
								<div class="wide"><span class="label-caps">Summary</span><span class="pre-line">{s.summary ?? 'No summary (the session did not call session_end).'}</span></div>
								{#if nextText(s.next).length}
									<div class="wide">
										<span class="label-caps">Left for next time</span>
										<ul>{#each nextText(s.next) as n, i (i)}<li>{n}</li>{/each}</ul>
									</div>
								{/if}
								<div class="wide acts">
									<button type="button" class="btn sm outline" onclick={() => suite.openDrawer({ kind: 'agent', id: s.agent, label: s.agent })}>Open {s.agent}</button>
									{#if !s.ended_at}<button type="button" class="btn sm danger-text" onclick={() => suite.endSession(s)}>End session</button>{/if}
								</div>
							</div>
						{/if}
					</div>
				{:else}
					<div class="empty">
						{#if problem}{problem.offline ? 'Start the daemon to see sessions.' : problem.message}{:else if suite.online === false}Start the daemon to see sessions.{:else if loading}Loading…{:else}No sessions yet. They start when an agent calls session_start.{/if}
					</div>
				{/each}
				{#if next}
					<button type="button" class="btn md outline loadmore" disabled={loading} onclick={() => load(true)}>Load older sessions</button>
				{/if}
			</div>
		</div>
	</section>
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

	.block {
		display: flex;
		flex-direction: column;
		gap: 12px;
	}

	.grow {
		flex: 1;
		min-height: 260px;
	}

	.n {
		margin-left: 6px;
		color: var(--faint);
		font-variant-numeric: tabular-nums;
	}

	/* Hairline tiles. Each card's outline fills the 1px gap (and the 1px padding at the edge),
	   so the empty tracks beside a short row stay ground, not rule colour. */
	.cards {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(280px, 1fr));
		gap: 1px;
		padding: 1px;
	}

	.cards > :global(*) {
		outline: 1px solid var(--rule);
	}

	.cards .empty {
		grid-column: 1 / -1;
		border: 0;
	}

	.table {
		display: flex;
		flex-direction: column;
		min-height: 0;
		flex: 1;
	}

	.thead,
	.line {
		display: grid;
		/* Fits the 960 px minimum window with the project column at 120 px or more. */
		grid-template-columns: minmax(48px, 64px) minmax(96px, 130px) minmax(120px, 1fr) minmax(72px, 96px) minmax(104px, 170px) 48px 48px;
		gap: 12px;
		align-items: center;
		padding: 8px 16px;
	}

	.thead {
		font-family: var(--font-mono);
		font-size: 11px;
		font-weight: 500;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		color: var(--faint);
		border-bottom: 1px solid var(--rule);
		padding-block: 10px;
	}

	.tbody {
		overflow-y: auto;
		min-height: 0;
		display: flex;
		flex-direction: column;
	}

	.srow {
		border-bottom: 1px solid var(--border-soft);
	}

	.srow.open {
		background: var(--raised);
	}

	.line {
		width: 100%;
		border: 0;
		background: transparent;
		color: inherit;
		text-align: left;
		font-size: 13px;
		min-height: 40px;
	}

	.line:hover {
		background: var(--raised);
	}

	.agent {
		font-weight: 500;
		font-size: 12px;
	}

	.num {
		text-align: right;
		font-variant-numeric: tabular-nums;
	}

	.live {
		color: var(--running);
	}

	.more {
		display: grid;
		grid-template-columns: repeat(4, minmax(0, 1fr));
		gap: 12px 20px;
		padding: 4px 16px 14px 92px;
		font-size: 13px;
	}

	.more > div {
		display: flex;
		flex-direction: column;
		gap: 4px;
		min-width: 0;
		overflow-wrap: anywhere;
	}

	.more .wide {
		grid-column: 1 / -1;
	}

	.acts {
		flex-direction: row !important;
		gap: 8px !important;
	}

	.pre-line {
		white-space: pre-line;
		color: var(--text-2);
	}

	ul {
		margin: 0;
		padding-left: 18px;
		color: var(--text-2);
	}

	.tbody .empty {
		margin: 16px;
	}

	.loadmore {
		margin: 10px auto;
	}
</style>
