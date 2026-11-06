<script lang="ts">
	import type { Snippet } from 'svelte';

	let {
		open = $bindable(false),
		title,
		wide = false,
		onclose,
		children,
		actions
	}: { open?: boolean; title: string; wide?: boolean; onclose?: () => void; children: Snippet; actions: Snippet } = $props();

	const uid = $props.id();
	let el = $state<HTMLDialogElement>();

	$effect(() => {
		if (!el) return;
		if (open && !el.open) el.showModal();
		else if (!open && el.open) el.close();
	});
</script>

<dialog
	bind:this={el}
	class:wide
	aria-labelledby="{uid}-title"
	onclose={() => {
		open = false;
		onclose?.();
	}}
	onclick={(e) => {
		if (e.target === el) open = false;
	}}
>
	<div class="body">
		<h2 id="{uid}-title">{title}</h2>
		{@render children()}
		<div class="actions">{@render actions()}</div>
	</div>
</dialog>

<style>
	dialog {
		padding: 0;
		border: 1px solid var(--line);
		background: var(--panel);
		color: var(--text);
		width: min(480px, calc(100vw - 48px));
		box-shadow: var(--shadow);
	}

	dialog.wide {
		width: min(640px, calc(100vw - 48px));
	}

	dialog::backdrop {
		background: var(--scrim);
	}

	dialog[open] {
		animation: rise 0.14s ease-out;
	}

	@keyframes rise {
		from {
			opacity: 0;
			transform: translateY(6px);
		}
	}

	.body {
		padding: 20px;
		display: flex;
		flex-direction: column;
		gap: 14px;
	}

	/* The title reads as a title here, not as a section label. */
	h2 {
		font-family: var(--font);
		font-size: 18px;
		font-weight: 400;
		letter-spacing: -0.01em;
		text-transform: none;
		color: var(--text);
	}

	h2::before {
		display: none;
	}

	.actions {
		display: flex;
		justify-content: flex-end;
		gap: 8px;
		margin: 6px -20px -20px;
		padding: 12px 20px;
		border-top: 1px solid var(--rule);
	}
</style>
