<script lang="ts">
	import { gutter, lineCount } from '../plugins';

	/** Source text with line numbers; long lines scroll sideways so the numbers stay aligned. */
	let { text, label, max = '60vh' }: { text: string; label: string; max?: string } = $props();
	const nums = $derived(gutter(lineCount(text)));
</script>

<div class="code" style:max-height={max} role="region" aria-label={label}>
	<pre class="gutter" aria-hidden="true">{nums}</pre>
	<pre class="src">{text}</pre>
</div>

<style>
	.code {
		display: flex;
		background: var(--ground);
		border: 1px solid var(--rule);
		overflow: auto;
		font-family: var(--font-mono);
		font-size: 12px;
		line-height: 1.55;
	}

	pre {
		margin: 0;
		padding: 10px 12px;
	}

	.gutter {
		color: var(--faint);
		text-align: right;
		user-select: none;
		border-right: 1px solid var(--rule);
		position: sticky;
		left: 0;
		background: var(--ground);
	}

	.src {
		color: var(--text-2);
		white-space: pre;
		flex: 1;
	}
</style>
