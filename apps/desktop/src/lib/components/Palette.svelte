<script lang="ts">
	import { tick, untrack } from 'svelte';
	import { api, call, qs, type Approval, type Entity, type EntityItem, type Memory, type MemoryItem, type Session } from '../api';
	import { normTask, type Task } from '../board';
	import { agentColor, ago, sid } from '../format';
	import { merge, parse, rank, type Item } from '../palette';
	import { suite, VIEWS } from '../suite.svelte';
	import Icon from './Icon.svelte';

	/** A palette row: what it shows (an {@link Item}) and what Enter does. */
	type Row = Item & { run: () => void; color?: string };

	const ICON: Record<Item['kind'], string> = { action: 'play', agent: 'agents', entity: 'map', memory: 'memories', task: 'tasks', file: 'files', approval: 'approvals' };
	const BADGE: Record<Item['kind'], string> = { action: 'Action', agent: 'Agent', entity: 'Entity', memory: 'Memory', task: 'Task', file: 'File', approval: 'Approval' };
	const SECTIONS: [string, string][] = [
		['h-conn', 'Connected apps'],
		['h-keys', 'Agents and keys'],
		['h-hooks', 'Webhooks'],
		['h-secrets', 'Secrets'],
		['h-watch', 'Watched folders'],
		['h-connectors', 'Connectors'],
		['h-remote', 'Remote access'],
		['h-engine', 'Search engine and limits'],
		['h-data', 'Data and snapshots'],
		['h-look', 'Appearance']
	];

	let el = $state<HTMLDialogElement>();
	let input = $state<HTMLInputElement>();
	let text = $state('');
	let active = $state(0);
	let agents = $state<{ id: string; model: string | null; open: boolean }[]>([]);
	let approvals = $state<Approval[]>([]);
	let found = $state.raw<Row[]>([]);
	/** The item a query that is an id (`k3`, `m21`, `e1`) names, first in the list. */
	let exact = $state.raw<Row[]>([]);
	let memories = $state.raw<Row[]>([]);
	let searching = $state(false);
	let askTo = $state('');
	let asking = $state(false);
	let timer: ReturnType<typeof setTimeout> | undefined;
	let seq = 0;

	const query = $derived(parse(text));
	const connected = $derived([...new Set(suite.sessions.map((s: Session) => s.agent))]);

	function close() {
		suite.palette = false;
	}

	/** Runs a row: closes the palette first, so a drawer or a dialog it opens gets the focus. */
	function go(r: Row) {
		close();
		r.run();
	}

	function actions(): Row[] {
		const view = (v: (typeof VIEWS)[number]): Row => ({ kind: 'action', id: `go:${v.id}`, label: `Go to ${v.label}`, keywords: v.id, run: () => (suite.view = v.id) });
		return [
			suite.online
				? {
						kind: 'action',
						id: 'stop',
						label: 'Stop daemon',
						keywords: 'quit shutdown',
						run: async () => {
							const a = await suite.confirm({ title: 'Stop the daemon?', body: 'Connected agents lose Atoma until their apps restart.', confirm: 'Stop daemon', danger: true });
							if (a) suite.stopDaemon();
						}
					}
				: { kind: 'action', id: 'start', label: 'Start daemon', keywords: 'run launch', run: () => suite.startDaemon() },
			{ kind: 'action', id: 'snapshot', label: 'Snapshot the brain now', keywords: 'backup', run: () => suite.snapshot() },
			{ kind: 'action', id: 'sync', label: 'Sync now', keywords: 'git push pull devices', run: () => suite.sync() },
			{ kind: 'action', id: 'export', label: 'Export the brain…', keywords: 'backup copy', run: () => suite.exportBrain() },
			{
				kind: 'action',
				id: 'folder',
				label: 'Open data folder',
				keywords: 'explorer files home',
				run: () => call('open_path').catch((e) => suite.fail(e))
			},
			{ kind: 'action', id: 'ask', label: 'Ask an agent…', keywords: 'question', run: () => {} },
			...VIEWS.map(view),
			...SECTIONS.map(([id, label]): Row => ({ kind: 'action', id: `settings:${id}`, label: `Settings: ${label}`, keywords: 'preferences', run: () => suite.showSettings(id) })),
			{ kind: 'action', id: 'theme-dark', label: 'Theme: dark', keywords: 'appearance colors', run: () => suite.setTheme('dark') },
			{ kind: 'action', id: 'theme-light', label: 'Theme: light', keywords: 'appearance colors', run: () => suite.setTheme('light') },
			{ kind: 'action', id: 'theme-system', label: 'Theme: match Windows', keywords: 'appearance colors system', run: () => suite.setTheme('system') },
			{ kind: 'action', id: 'terminal', label: 'Toggle the terminal', keywords: 'cli console log', run: () => suite.setDock(!suite.dockOpen, 'terminal') }
		];
	}

	const agentRows = $derived(
		agents.map((a): Row => ({ kind: 'agent', id: a.id, label: a.id, hint: a.open ? 'connected' : (a.model ?? undefined), color: agentColor(a.id), run: () => suite.openDrawer({ kind: 'agent', id: a.id, label: a.id }) }))
	);
	const approvalRows = $derived(
		approvals.map((a): Row => ({ kind: 'approval', id: a.id, label: `${a.agent} asks: ${a.subject}`, hint: a.kind, keywords: a.reason ?? undefined, run: () => (suite.view = 'approvals') }))
	);

	const rows = $derived.by((): Row[] => {
		const { mode, q } = query;
		if (mode === 'ask') return [];
		if (mode === 'actions') {
			const acts = actions();
			return rank(acts, q, 50) as Row[];
		}
		if (mode === 'agents') return rank(agentRows, q, 50) as Row[];
		if (mode === 'entities') return once([...exact, ...found]);
		if (!q) return [...approvalRows, ...agentRows.filter((a) => a.hint === 'connected'), ...actions().slice(0, 6)];
		const local = rank([...approvalRows, ...agentRows, ...actions(), ...found], q, 50) as Row[];
		// The daemon matched these on text a label does not show (a summary, a body): keep them, last.
		const extra = found.filter((f) => !local.includes(f));
		return once([...exact, ...(merge(local, memories, q, 50) as Row[]), ...extra]).slice(0, 50);
	});

	/** Each item once, where it first shows. */
	function once(list: Row[]): Row[] {
		const seen = new Set<string>();
		return list.filter((r) => !seen.has(`${r.kind}:${r.id}`) && !!seen.add(`${r.kind}:${r.id}`));
	}

	const entityRow = (x: Pick<EntityItem, 'id' | 'name' | 'kind' | 'status'>): Row => ({
		kind: 'entity',
		id: x.id,
		label: x.name,
		hint: x.status ? `${x.kind} · ${x.status}` : x.kind,
		run: () => suite.openDrawer({ kind: 'entity', id: x.id, label: x.name })
	});
	const memoryRow = (x: Pick<MemoryItem, 'id' | 'kind' | 'title'> & { snippet?: string | null }): Row => ({
		kind: 'memory',
		id: x.id,
		label: x.title || x.snippet || x.id,
		hint: `${x.kind} · ${x.id}`,
		run: () => suite.openDrawer({ kind: 'memory', id: x.id, label: x.title ?? undefined })
	});
	const taskRow = (x: Task): Row => ({
		kind: 'task',
		id: x.id,
		label: x.title,
		hint: `${x.id} · ${x.status.replace('_', ' ')}`,
		run: () => {
			suite.openTasks = x.project?.id ?? '';
			suite.openTask = x.id;
			suite.view = 'tasks';
		}
	});

	/** The row of the item `q` names when it is an id (`k3`, `m21`, `e1`), else null. */
	async function byId(q: string, mode: string): Promise<Row | null> {
		const id = q.toLowerCase();
		const k = /^([kme])\d+$/.exec(id)?.[1];
		if (!k || (mode === 'entities' && k !== 'e')) return null;
		const r = await api<Record<string, unknown>>('GET', `/api/${k === 'k' ? 'tasks' : k === 'm' ? 'memories' : 'entities'}/${id}`).catch(() => null);
		if (!r) return null;
		return k === 'k' ? taskRow(normTask(r)) : k === 'm' ? memoryRow(r as unknown as Memory) : entityRow(r as unknown as Entity);
	}

	$effect(() => {
		void rows.length;
		active = 0;
	});

	/** The daemon's side: entities, memories (hybrid search), tasks and files matching the query. */
	async function search() {
		const { mode, q } = query;
		const n = ++seq;
		if (mode === 'ask' || mode === 'actions' || mode === 'agents' || (mode === 'all' && !q)) {
			found = [];
			memories = [];
			exact = [];
			return;
		}
		searching = true;
		const ents = api<{ items: EntityItem[] }>('GET', `/api/entities${qs({ query: q, limit: mode === 'entities' ? 30 : 8 })}`).catch(() => ({ items: [] }));
		const all = mode === 'all';
		// The daemon finds tasks holding every word in the title or body. Cancelled ones too (the
		// hint says so): one cancelled by mistake is found.
		const [e, m, t, f, one] = await Promise.all([
			ents,
			all && q.length > 1 ? api<{ items: MemoryItem[] }>('GET', `/api/memories${qs({ query: q, limit: 8 })}`).catch(() => ({ items: [] })) : { items: [] },
			all
				? api<{ tasks: Record<string, unknown>[] }>('GET', `/api/tasks${qs({ query: q, status: 'open,in_progress,blocked,done,cancelled', limit: 8 })}`).catch(() => ({ tasks: [] }))
				: { tasks: [] },
			all ? api<{ files: { project: string; path: string }[] }>('GET', `/api/files${qs({ query: q, limit: 8 })}`).catch(() => ({ files: [] })) : { files: [] },
			byId(q, mode)
		]);
		if (n !== seq) return;
		searching = false;
		exact = one ? [one] : [];
		found = [
			...e.items.map(entityRow),
			...t.tasks.map((x) => taskRow(normTask(x))),
			...(f.files ?? []).map((x): Row => ({ kind: 'file', id: `${x.project}/${x.path}`, label: x.path, hint: x.project, run: () => suite.showFile(x.project, x.path) }))
		];
		memories = m.items.map(memoryRow);
	}

	async function loadLists() {
		const [a, p] = await Promise.all([
			api<{ agents: { id: string; model: string | null }[] }>('GET', '/api/agents').catch(() => null),
			api<{ approvals: Approval[] }>('GET', `/api/approvals${qs({ status: 'pending', limit: 20 })}`).catch(() => null)
		]);
		const open = new Set(connected);
		agents = (a?.agents ?? connected.map((id) => ({ id, model: null }))).map((x) => ({ id: x.id, model: x.model, open: open.has(x.id) })).sort((x, y) => Number(y.open) - Number(x.open));
		approvals = p?.approvals ?? [];
		if (!askTo || !agents.some((x) => x.id === askTo)) askTo = connected[0] ?? agents[0]?.id ?? '';
	}

	async function ask() {
		const q = query.q;
		if (!q || !askTo || asking) return;
		asking = true;
		const r = await suite.askAgent(askTo, q);
		asking = false;
		if (r) {
			text = '? ';
			suite.toast(`Asked ${r.agent} (${r.id}). Its answer shows here and in a note like this one.`);
		}
	}

	function keydown(e: KeyboardEvent) {
		if (query.mode === 'ask') {
			if (e.key === 'Enter') {
				e.preventDefault();
				ask();
			}
			return;
		}
		const n = rows.length;
		if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
			e.preventDefault();
			if (n) active = (active + (e.key === 'ArrowDown' ? 1 : n - 1)) % n;
			tick().then(() => {
				const row = document.getElementById(`pal-${active}`);
				const list = row?.parentElement;
				if (!row || !list) return;
				if (row.offsetTop < list.scrollTop) list.scrollTop = row.offsetTop;
				else if (row.offsetTop + row.offsetHeight > list.scrollTop + list.clientHeight) list.scrollTop = row.offsetTop + row.offsetHeight - list.clientHeight;
			});
		} else if (e.key === 'Enter' && rows[active]) {
			e.preventDefault();
			const r = rows[active];
			if (r.kind === 'action' && r.id === 'ask') text = '? ';
			else go(r);
		}
	}

	function toggleAsk() {
		text = query.mode === 'ask' ? query.q : `? ${query.q}`;
		input?.focus();
	}

	$effect(() => {
		if (!el) return;
		if (suite.palette && !el.open) {
			el.showModal();
			// Open for the questions (a toast's Show) or for a search.
			text = untrack(() => suite.paletteText);
			suite.paletteText = '';
			found = [];
			memories = [];
			exact = [];
			loadLists();
			suite.loadQuestions();
			tick().then(() => input?.focus());
		} else if (!suite.palette && el.open) el.close();
	});
</script>

<dialog bind:this={el} class="pal" aria-label="Command palette" onclose={close} onclick={(e) => e.target === el && close()}>
	<div class="top">
		<Icon name={query.mode === 'ask' ? 'ask' : 'search'} stroke={2} />
		<input
			bind:this={input}
			bind:value={text}
			class="q"
			type="text"
			role="combobox"
			aria-expanded={query.mode !== 'ask'}
			aria-controls="pal-list"
			aria-activedescendant={rows.length && query.mode !== 'ask' ? `pal-${active}` : undefined}
			aria-label="Search everything. Start with > for actions, @ for agents, # for entities, ? to ask an agent."
			placeholder="Search everything · > actions · @ agents · # entities · ? ask"
			autocomplete="off"
			spellcheck="false"
			oninput={() => {
				clearTimeout(timer);
				timer = setTimeout(search, 120);
			}}
			onkeydown={keydown}
		/>
		{#if searching}<span class="spin faint"></span>{/if}
		<button type="button" class="btn sm outline" aria-pressed={query.mode === 'ask'} onclick={toggleAsk}><Icon name="ask" size={14} />Ask</button>
	</div>

	{#if query.mode === 'ask'}
		<div class="ask">
			<div class="askrow">
				<label class="field to"
					>Ask
					<select class="input" bind:value={askTo}>
						{#each agents as a (a.id)}<option value={a.id}>{a.id}{a.open ? ' (connected)' : ''}</option>{/each}
					</select>
				</label>
				<button type="button" class="btn md primary" disabled={!query.q || !askTo || asking} onclick={ask}>
					{#if asking}<span class="spin"></span>{/if}Ask {askTo || 'agent'}
				</button>
			</div>
			<p class="muted small">
				{askTo || 'The agent'} sees the question with its next tool call (and in its next briefing) and answers it as a task. The answer shows here and in a note at the bottom right.
				{#if askTo && !connected.includes(askTo)}It is not connected now, so the answer waits until it is.{/if}
			</p>
			<ol class="qs" aria-label="Questions asked">
				{#each suite.questions as q (q.id)}
					<li class="qrow">
						<div class="qh">
							<span class="adot" style:background={agentColor(q.agent)}></span>
							<span class="agent">{q.agent}</span>
							<span class="mono faint">{q.id}</span>
							<span class="faint small when">{ago(q.at, suite.now)}</span>
						</div>
						<div class="qq">{q.question}</div>
						{#if q.answer !== null}
							{#if q.answeredBy && q.answeredBy !== q.agent}
								<div class="by small">Answered by {q.answeredBy}, not {q.agent}: another agent set your question done.</div>
							{/if}
							<div class="qa">{q.answer}</div>
						{:else}
							<div class="faint small">Waiting for {q.agent}…</div>
						{/if}
					</li>
				{:else}
					<li class="faint small">Questions you ask show here with their answers.</li>
				{/each}
			</ol>
		</div>
	{:else}
		<ul id="pal-list" class="list" role="listbox" aria-label="Results">
			{#each rows as r, i (`${r.kind}:${r.id}`)}
				<!-- The combobox input handles the keys; a click picks the row. -->
				<!-- svelte-ignore a11y_click_events_have_key_events -->
				<li id="pal-{i}" class="row" role="option" aria-selected={i === active} onmousemove={() => (active = i)} onclick={() => go(r)}>
					{#if r.kind === 'agent'}
						<span class="adot" style:background={r.color}></span>
					{:else}
						<span class="ic"><Icon name={ICON[r.kind]} size={15} /></span>
					{/if}
					<span class="label ellipsis">{r.label}</span>
					{#if r.hint}<span class="hint ellipsis">{r.hint}</span>{/if}
					<span class="badge">{BADGE[r.kind]}</span>
				</li>
			{:else}
				<li class="none">
					{#if query.mode === 'entities' && !query.q}Type a name after #{:else if searching}Searching…{:else}Nothing matches "{query.q}".{/if}
				</li>
			{/each}
		</ul>
		<div class="foot faint">
			<span><kbd>↑</kbd><kbd>↓</kbd> move</span><span><kbd>Enter</kbd> open</span><span><kbd>Esc</kbd> close</span>
			<span class="sp"></span>
			{#if suite.questions.some((q) => q.answer === null)}<span>{suite.questions.filter((q) => q.answer === null).length} question waiting · ? to see</span>{/if}
		</div>
	{/if}
</dialog>

<style>
	.pal {
		margin: 12vh auto auto;
		padding: 0;
		width: min(680px, calc(100vw - 48px));
		max-height: 72vh;
		border: 1px solid var(--border);
		border-radius: 12px;
		background: var(--panel);
		color: var(--text);
		box-shadow: var(--shadow);
		overflow: hidden;
	}

	.pal[open] {
		display: flex;
		flex-direction: column;
	}

	.pal::backdrop {
		background: rgb(0 0 0 / 0.45);
	}

	.top {
		display: flex;
		align-items: center;
		gap: 10px;
		padding: 12px 14px;
		border-bottom: 1px solid var(--border-soft);
		color: var(--muted);
	}

	.q {
		flex: 1;
		min-width: 0;
		border: 0;
		background: transparent;
		color: var(--text);
		font-size: 15px;
		outline: none;
	}

	.q::placeholder {
		color: var(--faint);
	}

	.btn[aria-pressed='true'] {
		border-color: var(--primary);
		background: var(--primary-soft);
		color: var(--primary-soft-text);
	}

	.list {
		position: relative;
		list-style: none;
		margin: 0;
		padding: 6px;
		overflow-y: auto;
		flex: 1;
		min-height: 0;
	}

	.row {
		display: flex;
		align-items: center;
		gap: 10px;
		min-height: 38px;
		padding: 0 10px;
		border-radius: 8px;
		cursor: pointer;
		min-width: 0;
	}

	.row[aria-selected='true'] {
		background: var(--selected);
		box-shadow: inset 0 0 0 1px var(--selected-border);
	}

	.ic {
		display: grid;
		place-items: center;
		color: var(--muted);
		flex: 0 0 16px;
	}

	.adot {
		flex: 0 0 10px;
		width: 10px;
		height: 10px;
		border-radius: 5px;
		margin: 0 3px;
	}

	.label {
		font-size: 13px;
		flex: 0 1 auto;
	}

	.hint {
		font-size: 12px;
		color: var(--faint);
		flex: 1 1 0;
	}

	.badge {
		margin-left: auto;
		font-size: 11px;
		color: var(--muted);
		background: var(--hover);
		border-radius: 9px;
		padding: 1px 8px;
		white-space: nowrap;
	}

	.none {
		padding: 18px 10px;
		color: var(--faint);
		font-size: 13px;
		text-align: center;
	}

	.foot {
		display: flex;
		gap: 14px;
		padding: 8px 14px;
		border-top: 1px solid var(--border-soft);
		font-size: 11px;
	}

	.sp {
		flex: 1;
	}

	kbd {
		font: inherit;
		border: 1px solid var(--line);
		border-radius: 4px;
		padding: 0 4px;
		margin-right: 3px;
	}

	.ask {
		padding: 14px;
		display: flex;
		flex-direction: column;
		gap: 10px;
		overflow-y: auto;
	}

	.askrow {
		display: flex;
		align-items: flex-end;
		gap: 10px;
	}

	.to {
		flex: 1;
	}

	.small {
		font-size: 12px;
	}

	.qs {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 8px;
	}

	.qrow {
		background: var(--raised);
		border: 1px solid var(--border);
		border-radius: 8px;
		padding: 10px 12px;
		display: flex;
		flex-direction: column;
		gap: 4px;
	}

	.qh {
		display: flex;
		align-items: center;
		gap: 8px;
		font-size: 12px;
	}

	.agent {
		font-weight: 600;
	}

	.when {
		margin-left: auto;
	}

	.qq {
		font-size: 13px;
		overflow-wrap: anywhere;
	}

	.by {
		color: var(--warning);
	}

	.qa {
		font-size: 13px;
		color: var(--text-2);
		white-space: pre-wrap;
		overflow-wrap: anywhere;
		border-left: 2px solid var(--running);
		padding-left: 10px;
	}
</style>
