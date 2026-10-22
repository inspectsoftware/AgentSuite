<script lang="ts">
	import { tick } from 'svelte';
	import { describe, toProblem } from '../api';
	import { store } from '../store';
	import { suite } from '../suite.svelte';
	import { readLog, term } from '../term.svelte';
	import Icon from './Icon.svelte';

	const MIN = 120;
	let height = $state(Math.max(MIN, Number(store.get('dock.height')) || 190));
	let input = $state('');
	let inputEl = $state<HTMLInputElement>();
	let outEl = $state<HTMLDivElement>();
	let logEl = $state<HTMLDivElement>();
	let log = $state<{ path: string; lines: string[] } | null>(null);
	let logError = $state('');

	const open = $derived(suite.dockOpen);
	const tab = $derived(suite.dockTab);
	const max = () => Math.round(window.innerHeight * 0.7);

	// Keep the newest output in view.
	$effect(() => {
		void term.lines;
		void open;
		tick().then(() => outEl && (outEl.scrollTop = outEl.scrollHeight));
	});

	$effect(() => {
		if (!open || tab !== 'log') return;
		const load = async () => {
			try {
				const atEnd = !logEl || logEl.scrollHeight - logEl.scrollTop - logEl.clientHeight < 40;
				log = await readLog(400);
				logError = '';
				if (atEnd) tick().then(() => logEl && (logEl.scrollTop = logEl.scrollHeight));
			} catch (e) {
				logError = describe(toProblem(e));
			}
		};
		load();
		const t = setInterval(load, 2000);
		return () => clearInterval(t);
	});

	function setHeight(h: number) {
		height = Math.min(max(), Math.max(MIN, Math.round(h)));
		store.set('dock.height', String(height));
	}

	function drag(e: PointerEvent) {
		const el = e.currentTarget as HTMLElement;
		const startY = e.clientY;
		const startH = height;
		el.setPointerCapture(e.pointerId);
		const move = (m: PointerEvent) => setHeight(startH + startY - m.clientY);
		const up = () => {
			el.removeEventListener('pointermove', move);
			el.removeEventListener('pointerup', up);
		};
		el.addEventListener('pointermove', move);
		el.addEventListener('pointerup', up);
	}

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		if (term.running || !input.trim()) return;
		const line = input;
		input = '';
		await term.run(line);
		inputEl?.focus();
	}

	function keys(e: KeyboardEvent) {
		if (e.key === 'ArrowUp' || e.key === 'ArrowDown') {
			e.preventDefault();
			input = e.key === 'ArrowUp' ? term.history.up() : term.history.down();
			tick().then(() => inputEl?.setSelectionRange(input.length, input.length));
		} else if (e.ctrlKey && e.key.toLowerCase() === 'l') {
			e.preventDefault();
			term.clear();
		}
	}

	const logClass = (l: string) => (/\bERROR\b/.test(l) ? 'error' : /\bWARN\b/.test(l) ? 'fix' : '');
</script>

<section class="dock" class:closed={!open} aria-label="Console" style:height={open ? `min(${height}px, 45vh)` : null}>
	{#if open}
		<!-- A focusable separator is the ARIA splitter pattern: ↑/↓ resize it. -->
		<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
		<div
			class="grip"
			role="separator"
			aria-orientation="horizontal"
			aria-label="Resize the console"
			aria-valuenow={height}
			aria-valuemin={MIN}
			aria-valuemax={max()}
			tabindex="0"
			onpointerdown={drag}
			onkeydown={(e) => {
				if (e.key === 'ArrowUp' || e.key === 'ArrowDown') {
					e.preventDefault();
					setHeight(height + (e.key === 'ArrowUp' ? 32 : -32));
				}
			}}
		></div>
	{/if}
	<div class="bar">
		<div role="tablist" aria-label="Console views" class="tablist">
			<button type="button" role="tab" class="dtab" aria-selected={open && tab === 'terminal'} onclick={() => suite.setDock(true, 'terminal')}>
				<Icon name="terminal" size={14} />Terminal{#if term.running}<span class="spin small"></span>{/if}
			</button>
			<button type="button" role="tab" class="dtab" aria-selected={open && tab === 'log'} onclick={() => suite.setDock(true, 'log')}>Daemon log</button>
		</div>
		<span class="hint">agentsuited commands · history ↑↓</span>
		<button type="button" class="toggle" aria-expanded={open} aria-label={open ? 'Hide the console' : 'Show the console'} title="Ctrl+`" onclick={() => suite.setDock(!open)}>
			<span class="chev" class:down={open}><Icon name="chevron" size={16} /></span>
		</button>
	</div>
	{#if open && tab === 'terminal'}
		<!-- Clicking the output focuses the prompt (unless text is being selected); keyboard users tab to it. -->
		<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
		<div
			class="screen mono"
			bind:this={outEl}
			onclick={() => {
				if (!window.getSelection()?.toString()) inputEl?.focus();
			}}
		>
			<div role="log" aria-label="Terminal output">
				{#each term.lines as l (l.id)}
					{#if l.kind === 'cmd'}
						<div><span class="p">agentsuite</span><span class="faint"> › </span>{l.text}</div>
					{:else}
						<div class={l.kind}>{l.text}</div>
					{/if}
				{:else}
					<div class="info">Type help for the commands. Output of agentsuited appears here line by line.</div>
				{/each}
			</div>
			<form class="prompt" onsubmit={submit}>
				<label for="term-input"><span class="p">agentsuite</span><span class="faint"> › </span><span class="sr-only">Command</span></label>
				<input
					id="term-input"
					bind:this={inputEl}
					bind:value={input}
					onkeydown={keys}
					readonly={term.running}
					aria-busy={term.running}
					placeholder={term.running ? 'running…' : 'status · export D:\\brain-backup · help'}
					autocomplete="off"
					spellcheck="false"
				/>
			</form>
		</div>
	{:else if open}
		<div class="screen mono log" bind:this={logEl} role="log" aria-label="Daemon log">
			{#if logError}
				<div class="error">{logError}</div>
			{:else if log && !log.lines.length}
				<div class="info">The log is empty. It fills when the daemon is started from this app or by an MCP client ({log.path}).</div>
			{/if}
			{#each log?.lines ?? [] as l, i (i)}
				<div class={logClass(l)}>{l}</div>
			{/each}
		</div>
	{/if}
</section>

<style>
	.dock {
		position: relative;
		flex: none;
		background: var(--sidebar);
		border: 1px solid var(--border);
		border-bottom: 0;
		border-radius: 12px 12px 0 0;
		display: flex;
		flex-direction: column;
		min-height: 0;
	}

	.grip {
		position: absolute;
		top: -5px;
		left: 12px;
		right: 12px;
		height: 10px;
		cursor: ns-resize;
		z-index: 2;
		border-radius: 5px;
	}

	.grip:hover,
	.grip:focus-visible {
		background: color-mix(in srgb, var(--primary) 35%, transparent);
	}

	.bar {
		display: flex;
		align-items: center;
		gap: 4px;
		padding: 6px 6px 0 10px;
		border-bottom: 1px solid var(--border-soft);
	}

	.closed .bar {
		border-bottom: 0;
		padding-bottom: 4px;
	}

	.tablist {
		display: flex;
		gap: 4px;
	}

	.dtab {
		height: 34px;
		padding: 0 14px;
		border: 0;
		border-bottom: 2px solid transparent;
		background: transparent;
		color: var(--muted);
		font-size: 12px;
		font-weight: 600;
		display: inline-flex;
		align-items: center;
		gap: 6px;
	}

	.dtab:hover {
		color: var(--text);
	}

	.dtab[aria-selected='true'] {
		color: var(--text);
		border-bottom-color: var(--running);
	}

	.hint {
		margin-left: auto;
		font-size: 12px;
		color: var(--faint);
		padding-right: 6px;
	}

	.toggle {
		width: 32px;
		height: 32px;
		display: grid;
		place-items: center;
		border: 0;
		border-radius: 6px;
		background: transparent;
		color: var(--muted);
	}

	.toggle:hover {
		background: var(--hover);
		color: var(--text);
	}

	.chev {
		display: grid;
		transition: transform 0.15s;
	}

	.chev.down {
		transform: rotate(180deg);
	}

	.screen {
		flex: 1;
		min-height: 0;
		overflow-y: auto;
		padding: 12px 16px 14px;
		font-size: 12.5px;
		color: var(--text-2);
		display: flex;
		flex-direction: column;
		gap: 3px;
		cursor: text;
	}

	.screen [role='log'] {
		display: flex;
		flex-direction: column;
		gap: 3px;
	}

	.screen div {
		white-space: pre-wrap;
		overflow-wrap: anywhere;
	}

	.log {
		font-size: 12px;
		color: var(--muted);
		cursor: auto;
	}

	.p {
		color: var(--running);
	}

	.err,
	.info {
		color: var(--muted);
	}

	.error {
		color: var(--danger);
	}

	.fix {
		color: var(--warning);
	}

	.ok {
		color: var(--running);
	}

	.prompt {
		display: flex;
		align-items: center;
		margin-top: 4px;
	}

	.prompt label {
		white-space: pre;
	}

	.prompt input {
		flex: 1;
		background: transparent;
		border: 0;
		color: var(--text);
		font: inherit;
		outline: none;
		padding-left: 6px;
		min-width: 0;
	}

	.prompt input::placeholder {
		color: var(--faint);
	}

	.spin.small {
		width: 10px;
		height: 10px;
		border-width: 1.5px;
	}
</style>
