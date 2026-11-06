<script lang="ts">
	import type { Session } from '../api';
	import { agentColor, sid, span } from '../format';
	import { bare, type Row } from '../live';
	import { suite } from '../suite.svelte';
	import Barcode from './Barcode.svelte';

	let { s }: { s: Session } = $props();
	const age = $derived(span((suite.now - new Date(s.started_at).getTime()) / 1000, true));
	const now = $derived(s.last_tool ? `${s.last_tool} ${bare(s.last_tool, s.last_summary ?? '')}` : '');
	/** The agent's latest session_note: what it says it is doing (newest in `waiting` while paused). */
	const mine = (r: Row) => r.note && r.session === sid(s.id);
	const note = $derived((suite.waiting.find(mine) ?? suite.rows.find(mine))?.summary ?? '');
</script>

<article class="card" aria-label="{s.agent}, session {sid(s.id)}">
	<div class="top">
		<span class="adot" style:background={agentColor(s.agent)}></span>
		<div class="who">
			<button type="button" class="name ellipsis" title="Open {s.agent}" onclick={() => suite.openDrawer({ kind: 'agent', id: s.agent, label: s.agent })}>{s.agent}</button>
			<div class="meta hud ellipsis">{s.model ?? 'unknown model'} · {sid(s.id)}{s.project?.name ? ` · ${s.project.name}` : ''}</div>
		</div>
		<button type="button" class="btn sm danger-text" aria-label="End session {sid(s.id)}" title="End this session (it is closed with a digest)" onclick={() => suite.endSession(s)}>End</button>
	</div>
	<Barcode rows={suite.rows} agent={s.agent} label="{s.agent}'s activity" height={22} />
	<div class="stats hud">
		<span><b>{s.calls}</b> {s.calls === 1 ? 'call' : 'calls'}</span>
		<span><b>{s.writes}</b> {s.writes === 1 ? 'write' : 'writes'}</span>
		<span class="age">up {age}</span>
	</div>
	<div class="now mono ellipsis" title={now}>
		{#if now}{now}{:else}<span class="faint">{s.purpose ?? 'No calls yet'}</span>{/if}
	</div>
	{#if note}<div class="thought ellipsis" title={note}>{note}</div>{/if}
</article>

<style>
	.card {
		background: var(--panel);
		padding: 14px 16px;
		display: flex;
		flex-direction: column;
		gap: 10px;
		min-width: 0;
	}

	.top {
		display: flex;
		align-items: center;
		gap: 10px;
		min-width: 0;
	}

	.adot {
		flex: 0 0 8px;
		height: 8px;
		border-radius: 50%;
	}

	.who {
		display: flex;
		flex-direction: column;
		gap: 2px;
		min-width: 0;
		flex: 1;
	}

	.name {
		font-size: 15px;
		font-weight: 500;
		border: 0;
		background: none;
		padding: 0;
		text-align: left;
	}

	.name:hover {
		color: var(--accent);
	}

	.meta {
		text-transform: none;
	}

	.stats {
		display: flex;
		gap: 14px;
	}

	.stats b {
		font-weight: 500;
		color: var(--text);
	}

	.age {
		margin-left: auto;
	}

	.now {
		font-size: 12.5px;
		color: var(--text);
	}

	.thought {
		font-size: 13px;
		font-style: italic;
		color: var(--text-2);
	}
</style>
