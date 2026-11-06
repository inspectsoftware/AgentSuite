<script lang="ts">
	import { SHORTCUTS, suite, VIEWS } from '../suite.svelte';
	import Icon from './Icon.svelte';
	import Mark from './Mark.svelte';
</script>

<nav aria-label="Main" class="side">
	<div class="brand">
		<Mark size={26} />
		<span>Atoma</span>
	</div>

	{#each VIEWS as v (v.id)}
		{@const k = SHORTCUTS.indexOf(v.id)}
		<button
			type="button"
			class="nav"
			aria-current={suite.view === v.id ? 'page' : undefined}
			title={k < 0 ? v.label : `${v.label} (Ctrl+${(k + 1) % 10})`}
			onclick={() => (suite.view = v.id)}
		>
			<span class="ic"><Icon name={v.id} size={16} stroke={1.5} /></span>
			{v.label}
			{#if v.id === 'live' && suite.online !== null}
				<span class="dot end" class:on={suite.online} class:off={!suite.online} aria-label={suite.online ? 'daemon running' : 'daemon stopped'}></span>
			{/if}
			{#if v.id === 'agents' && suite.sessions.length}
				<span class="count end" aria-label="{suite.sessions.length} connected">{suite.sessions.length}</span>
			{/if}
			{#if v.id === 'approvals' && suite.pending}
				<span class="count end ask" aria-label="{suite.pending} waiting for you">{suite.pending}</span>
			{/if}
			{#if v.id === 'inbox' && suite.inbox}
				<span class="count end" aria-label="{suite.inbox} items">{suite.inbox}</span>
			{/if}
		</button>
	{/each}

	<div class="daemon" aria-live="polite">
		{#if suite.online}
			<div class="state hud"><span class="dot on"></span>Daemon running</div>
		{:else if suite.online === false}
			<div class="state hud off"><span class="dot off"></span>Daemon stopped</div>
			<div class="why">Agents cannot reach the brain.</div>
			<button type="button" class="btn md primary" disabled={suite.starting} onclick={() => suite.startDaemon()}>
				{#if suite.starting}<span class="spin"></span>Starting…{:else}<Icon name="play" size={14} />Start daemon{/if}
			</button>
		{:else}
			<div class="state hud"><span class="dot"></span>Checking…</div>
		{/if}
	</div>
</nav>

<style>
	.side {
		background: var(--sidebar);
		border-right: 1px solid var(--rule);
		padding: 18px 10px 14px;
		display: flex;
		flex-direction: column;
		gap: 2px;
		min-height: 0;
		overflow-y: auto;
	}

	.brand {
		display: flex;
		align-items: center;
		gap: 10px;
		padding: 2px 8px 22px;
		font-weight: 600;
		font-size: 16px;
		letter-spacing: -0.01em;
	}

	.nav {
		display: flex;
		align-items: center;
		gap: 11px;
		min-height: 34px;
		padding: 0 10px;
		border: 0;
		background: transparent;
		color: var(--muted);
		text-align: left;
		font-size: 13.5px;
		transition:
			background 0.12s,
			color 0.12s;
	}

	.ic {
		display: grid;
		color: var(--faint);
	}

	.nav:hover {
		color: var(--text);
		background: var(--panel);
	}

	.nav[aria-current='page'] {
		background: var(--raised);
		color: var(--text);
	}

	.nav[aria-current='page'] .ic {
		color: var(--accent);
	}

	.end {
		margin-left: auto;
	}

	/* A count in brackets, mono: [2]. */
	.count {
		font-family: var(--font-mono);
		font-size: 11px;
		color: var(--faint);
		font-variant-numeric: tabular-nums;
	}

	.count::before {
		content: '[';
	}

	.count::after {
		content: ']';
	}

	.count.ask {
		color: var(--warning);
	}

	.daemon {
		margin-top: auto;
		padding: 12px 10px 4px;
		border-top: 1px solid var(--rule);
		display: flex;
		flex-direction: column;
		gap: 8px;
		font-size: 12px;
		color: var(--muted);
	}

	.state {
		display: flex;
		align-items: center;
		gap: 8px;
		color: var(--muted);
	}

	.state.off {
		color: var(--danger);
	}

	.why {
		color: var(--muted);
	}
</style>
