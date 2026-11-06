<script lang="ts">
	import { suite } from '../suite.svelte';
	import Icon from './Icon.svelte';
</script>

{#if suite.online === false}
	<div class="banner" role="alert">
		<span class="tag bad">Offline</span>
		<div class="text">
			<strong>Atoma is not running</strong>
			<span>Agents cannot reach the brain, and this view needs the daemon.</span>
			{#if suite.startProblem}
				<span class="problem">{suite.startProblem.message}{suite.startProblem.fix ? `. Fix: ${suite.startProblem.fix}` : ''}</span>
			{/if}
		</div>
		<button type="button" class="btn primary" disabled={suite.starting} onclick={() => suite.startDaemon()}>
			{#if suite.starting}<span class="spin"></span>Starting…{:else}<Icon name="play" size={14} />Start daemon{/if}
		</button>
	</div>
{/if}

<style>
	.banner {
		display: flex;
		align-items: center;
		gap: 16px;
		padding: 12px 14px;
		background: var(--danger-bg);
		border: 1px solid var(--danger-border);
	}

	.text {
		display: flex;
		flex-direction: column;
		gap: 2px;
		flex: 1;
		min-width: 0;
		font-size: 13px;
		color: var(--text-2);
	}

	strong {
		color: var(--text);
		font-size: 14px;
		font-weight: 500;
	}

	.problem {
		color: var(--danger);
		font-family: var(--font-mono);
		font-size: 12px;
		word-break: break-word;
	}
</style>
