<script lang="ts">
	/**
	 * A value handle (◀ 3 ▶ with the scale as ticks), as on The Border's peaks: arrows or the keys
	 * step it, Home and End jump to the ends. For importance, 1 to 5.
	 */
	let { value = $bindable(3), min = 1, max = 5, label = 'Importance', disabled = false }: { value?: number; min?: number; max?: number; label?: string; disabled?: boolean } = $props();

	const n = $derived(Number(value) || min);
	const set = (v: number) => {
		if (!disabled) value = Math.max(min, Math.min(max, Math.round(v)));
	};

	function key(e: KeyboardEvent) {
		const k = e.key;
		if (k === 'ArrowUp' || k === 'ArrowRight') set(n + 1);
		else if (k === 'ArrowDown' || k === 'ArrowLeft') set(n - 1);
		else if (k === 'Home' || k === 'PageDown') set(min);
		else if (k === 'End' || k === 'PageUp') set(max);
		else return;
		e.preventDefault();
	}
</script>

<div
	class="handle"
	class:off={disabled}
	role="spinbutton"
	tabindex={disabled ? -1 : 0}
	aria-label={label}
	aria-valuemin={min}
	aria-valuemax={max}
	aria-valuenow={n}
	aria-valuetext="{n} of {max}"
	aria-disabled={disabled}
	onkeydown={key}
>
	<!-- The arrows are for the pointer; the keyboard steps the handle itself. -->
	<button type="button" class="step" tabindex="-1" aria-hidden="true" disabled={disabled || n <= min} onclick={() => set(n - 1)}><svg viewBox="0 0 6 10"><path d="M6 0V10L0 5z" /></svg></button>
	<span class="v">{n}</span>
	<span class="ticks" aria-hidden="true">
		{#each Array.from({ length: max - min + 1 }, (_, i) => min + i) as t (t)}<span class:on={t <= n}></span>{/each}
	</span>
	<button type="button" class="step" tabindex="-1" aria-hidden="true" disabled={disabled || n >= max} onclick={() => set(n + 1)}><svg viewBox="0 0 6 10"><path d="M0 0V10L6 5z" /></svg></button>
</div>

<style>
	.handle {
		display: inline-flex;
		align-items: center;
		gap: 8px;
		height: 36px;
		padding: 0 4px;
		align-self: flex-start;
		border: 1px solid var(--line);
		background: var(--ground);
		color: var(--text);
		text-transform: none;
		letter-spacing: normal;
	}

	.handle:hover:not(.off) {
		border-color: var(--control);
	}

	.handle:focus-visible {
		outline: none;
		border-color: var(--accent);
	}

	.v {
		min-width: 22px;
		padding: 1px 6px;
		text-align: center;
		font-family: var(--font-mono);
		font-size: 12px;
		font-variant-numeric: tabular-nums;
	}

	/* Like the active handle on a peak: the value lights up while it has the focus. */
	.handle:focus-visible .v {
		background: var(--accent);
		color: var(--on-accent);
	}

	.ticks {
		display: inline-flex;
		gap: 3px;
	}

	.ticks span {
		width: 5px;
		height: 12px;
		background: var(--line);
	}

	.ticks span.on {
		background: var(--accent-2);
	}

	.step {
		width: 22px;
		height: 26px;
		display: grid;
		place-items: center;
		border: 0;
		background: transparent;
		color: var(--accent);
	}

	.step:hover:not(:disabled) {
		color: var(--text);
		background: var(--hover);
	}

	.step:disabled {
		color: var(--control);
		opacity: 1;
	}

	.step svg {
		width: 6px;
		height: 10px;
		fill: currentColor;
	}
</style>
