<script lang="ts">
	import { suite } from '../suite.svelte';
	import Icon from './Icon.svelte';
</script>

<div class="toasts" role="status" aria-live="polite">
	{#each suite.toasts as t (t.id)}
		<div class="toast" class:error={t.error}>
			<span class="msg">{t.text}</span>
			{#if t.action}
				<button
					type="button"
					class="btn sm outline"
					onclick={() => {
						t.action?.run();
						suite.dismiss(t.id);
					}}>{t.action.label}</button
				>
			{/if}
			<button type="button" class="x" aria-label="Dismiss" onclick={() => suite.dismiss(t.id)}><Icon name="close" size={14} /></button>
		</div>
	{/each}
</div>

<style>
	.toasts {
		position: fixed;
		right: 20px;
		bottom: 20px;
		display: flex;
		flex-direction: column;
		gap: 8px;
		z-index: 20;
		max-width: min(440px, calc(100vw - 40px));
		pointer-events: none;
	}

	.toast {
		pointer-events: auto;
		display: flex;
		align-items: center;
		gap: 10px;
		padding: 10px 10px 10px 12px;
		background: var(--raised);
		border: 1px solid var(--line);
		box-shadow: var(--shadow);
		font-size: 13px;
		animation: in 0.16s ease-out;
	}

	/* A square marker says what kind of note it is (the accent, or red for a failure). */
	.toast::before {
		content: '';
		flex: none;
		width: 7px;
		height: 7px;
		background: var(--accent);
	}

	.toast.error {
		border-color: var(--danger-border);
	}

	.toast.error::before {
		background: var(--danger);
	}

	@keyframes in {
		from {
			opacity: 0;
			transform: translateY(8px);
		}
	}

	.msg {
		flex: 1;
		word-break: break-word;
	}

	.x {
		width: 28px;
		height: 28px;
		display: grid;
		place-items: center;
		border: 0;
		background: transparent;
		color: var(--muted);
	}

	.x:hover {
		background: var(--hover);
		color: var(--text);
	}
</style>
