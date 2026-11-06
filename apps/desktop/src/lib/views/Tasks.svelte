<script lang="ts" module>
	// The project picked survives switching views.
	let lastProject = '';
</script>

<script lang="ts">
	import { untrack } from 'svelte';
	import { api, qs, toProblem, type EntityItem, type Problem } from '../api';
	import { COLUMNS, group, leaseLeft, normTask, rebase, shift, taskIds, toForm, type Status, type Task, type TaskForm as Form } from '../board';
	import Dialog from '../components/Dialog.svelte';
	import Header from '../components/Header.svelte';
	import Icon from '../components/Icon.svelte';
	import { agentColor, span } from '../format';
	import { suite } from '../suite.svelte';

	let project = $state(lastProject);
	let tasks = $state<Task[]>([]);
	let projects = $state<EntityItem[]>([]);
	let agents = $state<string[]>([]);
	let loading = $state(false);
	let problem = $state<Problem | null>(null);
	let editing = $state<Task | null>(null);
	let creating = $state(false);
	let form = $state<Form>(blank());
	let saving = $state(false);
	let dragging = $state<string | null>(null);
	let over = $state<string | null>(null);
	let timer: ReturnType<typeof setTimeout> | undefined;

	const cols = $derived(group(tasks));
	const byId = $derived(new Map(tasks.map((t) => [t.id, t])));

	function blank(): Form {
		return { title: '', body: '', status: 'open', priority: 3, assignee: '', project, depends: '' };
	}

	async function load() {
		loading = true;
		try {
			const r = await api<{ tasks: Record<string, unknown>[] }>('GET', `/api/tasks${qs({ project, status: 'open,in_progress,blocked,done', limit: 500 })}`);
			tasks = r.tasks.map(normTask);
			problem = null;
			// The palette picked a task: open it, also one the board leaves out (cancelled).
			const want = suite.openTask;
			if (want) suite.openTask = null;
			const t = want ? (tasks.find((x) => x.id === want) ?? (await fetchTask(want))) : null;
			if (t) edit(t);
		} catch (e) {
			problem = toProblem(e);
		} finally {
			loading = false;
		}
	}

	async function loadLists() {
		const [p, a] = await Promise.all([
			api<{ items: EntityItem[] }>('GET', `/api/entities${qs({ kind: 'project', limit: 100 })}`).catch(() => null),
			api<{ agents: { id: string }[] }>('GET', '/api/agents').catch(() => null)
		]);
		if (p) projects = p.items;
		if (a) agents = a.agents.map((x) => x.id);
	}

	async function fetchTask(id: string): Promise<Task | null> {
		return api<Record<string, unknown>>('GET', `/api/tasks/${encodeURIComponent(id)}`)
			.then(normTask)
			.catch(() => null);
	}

	/**
	 * Only the fields the human changed, with the version the form showed. When the task moved on
	 * meanwhile (a Conflict), the open dialog takes the new version and what the human left alone,
	 * keeps the human's edits and says what changed: Save again then wins.
	 */
	async function patch(t: Task, body: Record<string, unknown>, done: string): Promise<boolean> {
		try {
			const r = await api<{ version: number }>('PATCH', `/api/tasks/${encodeURIComponent(t.id)}`, { ...body, if_version: t.version });
			// Cancelled tasks leave the board: a mis-click can be undone right here.
			const undo = body.status === 'cancelled' && t.status !== 'cancelled' ? { label: 'Undo', run: () => patch({ ...t, version: r.version, status: 'cancelled' }, { status: t.status }, `${t.id} is back`) } : undefined;
			suite.toast(done, { action: undo });
			return true;
		} catch (e) {
			const p = toProblem(e);
			if (p.status !== 409) {
				suite.fail(p);
				return false;
			}
			const fresh = await fetchTask(t.id);
			if (fresh && editing?.id === t.id) {
				const r = rebase(form, editing, fresh);
				form = r.form;
				editing = fresh;
				const took = r.taken.length ? ` Took the new ${r.taken.join(', ')}.` : '';
				suite.toast(`${t.id} changed since you opened it (now version ${fresh.version}).${took} ${r.clash.length ? `Save again to overwrite the ${r.clash.join(', ')} with yours.` : 'Save again to keep your edits.'}`, { error: true });
			} else suite.toast(`${t.id} changed meanwhile${fresh ? ` (now version ${fresh.version})` : ''}: the board shows it now. Try again.`, { error: true });
			return false;
		} finally {
			load();
		}
	}

	function move(t: Task, status: Status) {
		if (t.status === status) return;
		t.status = status; // at once on screen; the reload puts it back if refused
		patch(t, { status }, `${t.id} → ${COLUMNS.find((c) => c.id === status)?.label ?? status}`);
	}

	async function release(t: Task) {
		const left = leaseLeft(t, suite.now);
		if (left !== null && left > 0) {
			const a = await suite.confirm({
				title: `Release ${t.claim?.by}'s claim on ${t.id}?`,
				body: `The lease still runs ${span(left, true)}. If ${t.claim?.by} is still working on it, its next update is refused.`,
				confirm: 'Release',
				danger: true
			});
			if (!a) return;
		}
		try {
			await api('POST', `/api/tasks/${encodeURIComponent(t.id)}/release`);
			suite.toast(`Released ${t.id}`);
		} catch (e) {
			suite.fail(e);
		}
		load();
	}

	function edit(t: Task) {
		editing = t;
		form = toForm(t);
	}

	function changes(t: Task): Record<string, unknown> {
		const p: Record<string, unknown> = {};
		if (form.title.trim() !== t.title) p.title = form.title.trim();
		if (form.body !== t.body) p.body = form.body;
		if (form.status !== t.status) p.status = form.status;
		if (Number(form.priority) !== t.priority) p.priority = Number(form.priority);
		if (form.assignee.trim() !== (t.assignee ?? '')) p.assignee = form.assignee.trim();
		if (form.project !== (t.project?.id ?? '') && form.project) p.project = form.project;
		if (taskIds(form.depends).join(',') !== t.depends_on.join(',')) p.depends_on = taskIds(form.depends);
		return p;
	}

	async function save() {
		const t = editing;
		if (!t) return;
		const p = changes(t);
		if (!Object.keys(p).length) return (editing = null);
		saving = true;
		if (await patch(t, p, `Saved ${t.id}`)) editing = null;
		saving = false;
	}

	async function create() {
		if (!form.title.trim()) return;
		saving = true;
		try {
			const body: Record<string, unknown> = { title: form.title.trim(), status: form.status, priority: Number(form.priority) };
			if (form.body.trim()) body.body = form.body;
			if (form.assignee.trim()) body.assignee = form.assignee.trim();
			if (form.project) body.project = form.project;
			if (taskIds(form.depends).length) body.depends_on = taskIds(form.depends);
			const r = await api<{ id: string; note?: string }>('POST', '/api/tasks', body);
			suite.toast(r.note ? `Created ${r.id}. ${r.note}` : `Created ${r.id}`);
			creating = false;
			load();
		} catch (e) {
			suite.fail(e);
		} finally {
			saving = false;
		}
	}

	/** `[` / `]` (or Alt+←/→) move the focused card a column; Enter opens it. */
	function cardKey(e: KeyboardEvent, t: Task) {
		const dir = e.key === '[' || (e.altKey && e.key === 'ArrowLeft') ? -1 : e.key === ']' || (e.altKey && e.key === 'ArrowRight') ? 1 : 0;
		if (!dir) return;
		e.preventDefault();
		const to = shift(t.status, dir);
		move(t, to);
		requestAnimationFrame(() => document.querySelector<HTMLElement>(`[data-task="${t.id}"]`)?.focus());
	}

	function drop(e: DragEvent, status: Status) {
		e.preventDefault();
		over = null;
		const t = byId.get(e.dataTransfer?.getData('text/plain') ?? '');
		if (t) move(t, status);
	}

	$effect(() => {
		const p = suite.openTasks;
		if (p === null) return;
		suite.openTasks = null;
		untrack(() => {
			project = lastProject = p;
			load();
		});
	});

	$effect(() => {
		if (suite.online) untrack(() => (load(), loadLists()));
	});

	$effect(() =>
		suite.onEventAny((e) => {
			if (e.type !== 'event' || !e.event.startsWith('task.')) return;
			clearTimeout(timer);
			timer = setTimeout(load, 300);
		})
	);

	const prio = (p: number) => (p <= 1 ? 'p1' : p === 2 ? 'p2' : p >= 4 ? 'p4' : 'p3');
</script>

<div class="view">
	<Header title="Tasks" subtitle="The shared board: what agents and you plan, claim and finish." search={false}>
		<label class="sr-only" for="task-project">Project</label>
		<select
			id="task-project"
			class="input proj"
			bind:value={project}
			onchange={() => {
				lastProject = project;
				load();
			}}
		>
			<option value="">All projects</option>
			{#each projects as p (p.id)}<option value={p.id}>{p.name}</option>{/each}
		</select>
		<button
			type="button"
			class="btn primary"
			disabled={!suite.online}
			onclick={() => {
				form = blank();
				creating = true;
			}}><Icon name="plus" stroke={2.2} />New task</button
		>
	</Header>

	{#if problem && !tasks.length}
		<div class="empty panel">{problem.offline ? 'Start the daemon to see the task board.' : problem.message}</div>
	{/if}

	<div class="board" aria-busy={loading}>
		{#each COLUMNS as c (c.id)}
			<section
				class="col"
				class:over={over === c.id}
				aria-labelledby="col-{c.id}"
				ondragover={(e) => {
					e.preventDefault();
					over = c.id;
				}}
				ondragleave={() => over === c.id && (over = null)}
				ondrop={(e) => drop(e, c.id)}
			>
				<h2 id="col-{c.id}" class="ch"><span class="cdot cd-{c.id}"></span>{c.label}<span class="n">{cols[c.id].length}</span></h2>
				<div class="cards">
					{#each cols[c.id] as t (t.id)}
						{@const left = leaseLeft(t, suite.now)}
						<article
							class="card"
							class:dragging={dragging === t.id}
							class:free={t.status !== 'done' && !t.assignee && (!t.claim || (left !== null && left <= 0))}
							draggable="true"
							ondragstart={(e) => {
								dragging = t.id;
								e.dataTransfer?.setData('text/plain', t.id);
							}}
							ondragend={() => (dragging = null)}
						>
							<div class="r1">
								<span class="mono faint">{t.id}</span>
								<span class="tag prio {prio(t.priority)}" title="Priority {t.priority} of 5 (1 is most urgent)">P{t.priority}</span>
								{#each t.labels as l (l)}<span class="tag lbl">{l}</span>{/each}
								{#if !project && t.project}<span class="proj-name ellipsis">{t.project.name}</span>{/if}
							</div>
							<button type="button" class="title" data-task={t.id} aria-keyshortcuts="[ ] Alt+ArrowLeft Alt+ArrowRight" title="Open (Enter) · move with [ and ]" onclick={() => edit(t)} onkeydown={(e) => cardKey(e, t)}
								>{t.title}</button
							>
							{#if t.assignee}
								<div class="meta"><span class="adot" style:background={agentColor(t.assignee)}></span>{t.assignee}</div>
							{/if}
							{#if t.claim}
								<div class="meta claim" class:stale={left !== null && left <= 0}>
									<span>claimed by {t.claim.by} · {left === null ? 'lease' : left > 0 ? `${span(left, true)} left` : 'lease lapsed'}</span>
									<button type="button" class="btn sm outline" onclick={() => release(t)}>Release</button>
								</div>
							{/if}
							{#if t.depends_on.length}
								<div class="meta deps">
									{t.waits_for.length ? 'waits for' : 'after'}
									{#each t.depends_on as d (d)}<span class="mono" class:done={!t.waits_for.includes(d)}>{d}</span>{/each}
								</div>
							{/if}
						</article>
					{:else}
						<div class="none">{loading ? '…' : c.id === 'open' ? 'Nothing open.' : 'None.'}</div>
					{/each}
				</div>
			</section>
		{/each}
	</div>
</div>

{#snippet fields(f: Form)}
	<label class="field">Title <input class="input" bind:value={f.title} required placeholder="What needs doing" /></label>
	<label class="field">Details <textarea class="input" bind:value={f.body} placeholder="Context, acceptance, notes"></textarea></label>
	<div class="two">
		<label class="field"
			>Status
			<select class="input" bind:value={f.status}>
				{#each COLUMNS as c (c.id)}<option value={c.id}>{c.label}</option>{/each}
				<option value="cancelled">Cancelled</option>
			</select>
		</label>
		<label class="field"
			>Priority
			<select class="input" bind:value={f.priority}>
				{#each [1, 2, 3, 4, 5] as n (n)}<option value={n}>P{n}{n === 1 ? ' (urgent)' : n === 5 ? ' (someday)' : ''}</option>{/each}
			</select>
		</label>
		<label class="field"
			>Assignee
			<input class="input" bind:value={f.assignee} list="task-agents" placeholder="Anyone" />
		</label>
		<label class="field"
			>Project
			<select class="input" bind:value={f.project}>
				<option value="">None</option>
				{#each projects as p (p.id)}<option value={p.id}>{p.name}</option>{/each}
			</select>
		</label>
	</div>
	<label class="field">Waits for (task ids) <input class="input mono" bind:value={f.depends} placeholder="k3, k12" /></label>
	<datalist id="task-agents">{#each agents as a (a)}<option value={a}></option>{/each}</datalist>
{/snippet}

<Dialog open={!!editing} title={editing ? `${editing.id} · version ${editing.version}` : ''} wide onclose={() => (editing = null)}>
	<form
		id="edit-task"
		class="form"
		onsubmit={(e) => {
			e.preventDefault();
			save();
		}}
	>
		{@render fields(form)}
		{#if editing?.claim}<p class="muted small">Claimed by {editing.claim.by}. Your change wins; the agent sees it on its next read.</p>{/if}
	</form>
	{#snippet actions()}
		<button type="button" class="btn md outline" onclick={() => (editing = null)}>Cancel</button>
		<button type="submit" form="edit-task" class="btn md primary" disabled={saving || !form.title.trim()}>Save</button>
	{/snippet}
</Dialog>

<Dialog bind:open={creating} title="New task" wide>
	<form
		id="new-task"
		class="form"
		onsubmit={(e) => {
			e.preventDefault();
			create();
		}}
	>
		{@render fields(form)}
	</form>
	{#snippet actions()}
		<button type="button" class="btn md outline" onclick={() => (creating = false)}>Cancel</button>
		<button type="submit" form="new-task" class="btn md primary" disabled={saving || !form.title.trim()}>Create task</button>
	{/snippet}
</Dialog>

<style>
	.view {
		display: flex;
		flex-direction: column;
		gap: 16px;
		height: 100%;
		min-height: 0;
	}

	.proj {
		width: auto;
		min-width: 180px;
	}

	/* Four columns sharing hairlines: the gap shows the rule behind them. */
	.board {
		flex: 1;
		min-height: 0;
		display: grid;
		grid-template-columns: repeat(4, minmax(200px, 1fr));
		gap: 1px;
		background: var(--rule);
		border: 1px solid var(--rule);
		overflow-x: auto;
	}

	.col {
		display: flex;
		flex-direction: column;
		min-height: 0;
		padding: 14px 12px;
		gap: 12px;
		background: var(--panel);
	}

	.col.over {
		background: var(--selected);
		box-shadow: inset 0 0 0 1px var(--selected-border);
	}

	.ch {
		display: flex;
		align-items: center;
		gap: 8px;
		padding: 0 2px;
	}

	/* The column's status square stands in for the heading's own marker. */
	.ch::before {
		display: none;
	}

	.n {
		margin-left: auto;
		color: var(--faint);
		font-variant-numeric: tabular-nums;
	}

	.cdot {
		flex: none;
		width: 7px;
		height: 7px;
		background: var(--faint);
	}

	.cd-in_progress {
		background: var(--primary);
	}

	.cd-blocked {
		background: var(--danger);
	}

	.cd-done {
		background: var(--running);
	}

	.cards {
		flex: 1;
		min-height: 0;
		overflow-y: auto;
		display: flex;
		flex-direction: column;
		gap: 8px;
	}

	.card {
		background: var(--raised);
		border: 1px solid var(--border);
		padding: 10px 12px;
		display: flex;
		flex-direction: column;
		gap: 6px;
		cursor: grab;
	}

	/* Nobody has it yet: the not-yet dashed edge. */
	.card.free {
		border: 1px dashed var(--line);
	}

	.card.dragging {
		opacity: 0.5;
	}

	.r1 {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		gap: 6px;
		font-size: 11px;
		min-width: 0;
	}

	.prio.p1 {
		color: var(--danger);
		border-color: var(--danger-border);
		background: var(--danger-bg);
	}

	.prio.p2 {
		color: var(--warning);
		border-color: var(--warning-border);
		background: var(--warning-bg);
	}

	.prio.p4 {
		color: var(--faint);
	}

	.proj-name {
		margin-left: auto;
		color: var(--muted);
		max-width: 50%;
	}

	.title {
		border: 0;
		background: none;
		padding: 0;
		text-align: left;
		font-size: 13px;
		font-weight: 500;
		color: var(--text);
		overflow-wrap: anywhere;
		line-height: 1.4;
	}

	.title:hover {
		color: var(--accent);
	}

	.meta {
		display: flex;
		align-items: center;
		gap: 6px;
		font-size: 12px;
		color: var(--muted);
		flex-wrap: wrap;
	}

	.adot {
		flex: none;
		width: 8px;
		height: 8px;
		border-radius: 50%;
	}

	.claim {
		justify-content: space-between;
		color: var(--text-2);
	}

	.claim.stale {
		color: var(--warning);
	}

	.deps .done {
		text-decoration: line-through;
		color: var(--faint);
	}

	/* An empty column is an empty slot. */
	.none {
		font-size: 12px;
		color: var(--faint);
		padding: 14px 8px;
		text-align: center;
		border: 1px dashed var(--line);
	}

	.form {
		display: flex;
		flex-direction: column;
		gap: 12px;
	}

	.two {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 12px;
	}

	.small {
		font-size: 12px;
	}
</style>
