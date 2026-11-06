<script lang="ts">
	import { tick, untrack } from 'svelte';
	import { api, qs, toProblem, type Env, type EnvList, type Job, type Problem } from '../api';
	import Dialog from '../components/Dialog.svelte';
	import Header from '../components/Header.svelte';
	import Icon from '../components/Icon.svelte';
	import { appendTail, envBase, envBody, envUse, jobCmd, jobState, jobTone, NEW_ENV, took, type EnvForm } from '../envs';
	import { ago, agentColor, bytes, plural, stamp } from '../format';
	import { suite } from '../suite.svelte';

	type Log = { path: string; size: number; text: string; truncated: boolean };

	let list = $state<EnvList | null>(null);
	let problem = $state<Problem | null>(null);
	let jobs = $state<Job[]>([]);
	let jobsNext = $state<string | null>(null);
	/** Only this env's jobs ('' for all). */
	let envFilter = $state('');
	let picked = $state<string | null>(null);
	let job = $state<Job | null>(null);
	/** The picked running job's output: what the daemon had when it was picked, then what arrived live. */
	let stream = $state<Record<string, string>>({});
	let tab = $state<'output' | 'log'>('output');
	let log = $state<Log | null>(null);
	let logProblem = $state<string | null>(null);
	let follow = $state(true);
	let dialog = $state(false);
	let form = $state<EnvForm>({ ...NEW_ENV });
	let busy = $state<string | null>(null);
	let outEl = $state<HTMLPreElement>();
	let seq = 0;
	let jobsSoon = false;

	const shown = $derived(job ? (stream[job.id] ?? job.output) : '');
	const envNames = $derived(list?.envs.map((e) => e.name) ?? []);
	const none = $derived(!!list?.runtime.startsWith('none'));

	async function loadEnvs() {
		try {
			list = await api<EnvList>('GET', '/api/envs');
			problem = null;
		} catch (e) {
			problem = toProblem(e);
		}
	}

	async function loadJobs(more = false) {
		const n = ++seq;
		try {
			const r = await api<{ jobs: Job[]; next_cursor: string | null }>('GET', `/api/jobs${qs({ env: envFilter, limit: 50, cursor: more ? jobsNext : null })}`);
			if (n !== seq) return;
			jobs = more ? [...jobs, ...r.jobs] : r.jobs;
			jobsNext = r.next_cursor;
			// The open job ended meanwhile (no event seen): read how.
			const fresh = job && r.jobs.find((j) => j.id === job?.id);
			if (fresh && job && fresh.state !== job.state) loadJob(fresh.id);
			if (!picked && jobs.length) pick((jobs.find((j) => j.state === 'running') ?? jobs[0]).id);
		} catch (e) {
			if (n === seq) problem = toProblem(e);
		}
	}

	/** Reloads the list once, 300 ms from the first ask (a stream of events cannot postpone it). */
	function soonJobs() {
		if (jobsSoon) return;
		jobsSoon = true;
		setTimeout(() => {
			jobsSoon = false;
			loadJobs();
		}, 300);
	}

	async function pick(id: string) {
		picked = id;
		log = null;
		logProblem = null;
		const j = await loadJob(id);
		if (!j) return;
		tab = j.state !== 'running' && j.log ? 'log' : 'output';
		if (tab === 'log') loadLog();
	}

	async function loadJob(id: string): Promise<Job | null> {
		try {
			const j = await api<Job>('GET', `/api/jobs/${id}`);
			if (picked !== id) return null;
			job = j;
			// Live output from here on joins what the daemon captured so far.
			if (j.state === 'running') stream = { [id]: j.output };
			else if (stream[id] === undefined) stream = {};
			return j;
		} catch (e) {
			suite.fail(e);
			return null;
		}
	}

	async function loadLog() {
		if (!job) return;
		const id = job.id;
		try {
			const l = await api<Log>('GET', `/api/jobs/${id}/log`);
			if (picked === id) [log, logProblem] = [l, null];
		} catch (e) {
			if (picked === id) logProblem = toProblem(e).message;
		}
	}

	async function stop(j: Job) {
		busy = j.id;
		try {
			await api('POST', `/api/jobs/${j.id}/stop`);
			suite.toast(`Stopping ${j.id}`);
		} catch (e) {
			suite.fail(e);
		} finally {
			busy = null;
		}
	}

	async function remove(e: Env) {
		const what = e.runtime === 'venv' || e.runtime === 'uv' ? `Its venv folder${e.size ? ` (${bytes(e.size)})` : ''} is deleted.` : 'The image Atoma built for it is removed (a base image it only pulled stays).';
		const a = await suite.confirm({
			title: `Delete env ${e.name}?`,
			body: `${what} Its jobs and their logs stay. Agents that use it get "no environment '${e.name}'" and can create it again.`,
			confirm: 'Delete env',
			danger: true
		});
		if (!a) return;
		busy = e.name;
		try {
			const r = await api<{ note?: string }>('DELETE', `/api/envs/${encodeURIComponent(e.name)}`);
			suite.toast(r.note ? `Deleted ${e.name}. ${r.note}` : `Deleted ${e.name}`);
			if (envFilter === e.name) envFilter = '';
		} catch (err) {
			suite.fail(err);
		} finally {
			busy = null;
			loadEnvs();
		}
	}

	function startCreate() {
		form = { ...NEW_ENV };
		dialog = true;
	}

	async function create() {
		busy = 'create';
		try {
			const r = await api<Env & { job?: string }>('POST', '/api/envs', envBody(form));
			dialog = false;
			suite.toast(r.job ? `Creating ${r.name} (${r.job}): its output is below` : `${r.name} exists already`);
			envFilter = '';
			await Promise.all([loadEnvs(), loadJobs()]);
			if (r.job) pick(r.job);
		} catch (e) {
			suite.fail(e);
		} finally {
			busy = null;
		}
	}

	function filterTo(name: string) {
		envFilter = envFilter === name ? '' : name;
	}

	$effect(() => {
		void envFilter;
		if (suite.online) untrack(() => loadJobs());
	});

	$effect(() => {
		if (suite.online) untrack(() => loadEnvs());
	});

	// Jobs started with no output yet show up within seconds.
	$effect(() => {
		const t = setInterval(() => {
			if (!document.hidden && suite.online) loadJobs();
		}, 5000);
		return () => clearInterval(t);
	});

	$effect(() =>
		suite.onEventAny((e) => {
			if (e.type === 'job.output') {
				if (stream[e.job] !== undefined) stream[e.job] = appendTail(stream[e.job], e.text);
				if (!jobs.some((j) => j.id === e.job)) soonJobs();
			} else if (e.type === 'job.ended') {
				soonJobs();
				loadEnvs();
				if (picked === e.job) loadJob(e.job);
			} else if (e.type === 'event' && e.event.startsWith('env.')) {
				loadEnvs();
			} else if (e.type === 'call' && (e.tool === 'env_exec' || e.tool === 'env_create')) {
				soonJobs();
			}
		})
	);

	// Follow the end of a running job's output, unless the human scrolled up.
	$effect(() => {
		void shown;
		if (follow && outEl) tick().then(() => outEl && (outEl.scrollTop = outEl.scrollHeight));
	});

	const TONE: Record<string, string> = { run: 'running', ok: 'fine', bad: 'failed' };
</script>

<div class="view">
	<Header title="Environments" subtitle="Where agents run code: named, reusable, each command a job you can watch." search={false}>
		<button type="button" class="btn outline" disabled={!suite.online} onclick={() => (loadEnvs(), loadJobs())}><Icon name="refresh" />Refresh</button>
		<button type="button" class="btn primary" disabled={!suite.online || none} onclick={startCreate}><Icon name="plus" />New environment</button>
	</Header>

	{#if list}
		<div class="rt panel" class:warn={!list.sandboxed}>
			<span class="label-caps">Runtime</span>
			<span class="mono">{list.runtime}</span>
			<span class="muted small">
				{#if list.sandboxed}Jobs run in containers: no network unless you approved it, only the project workspace mounted at /work, CPU, memory and time limits.
				{:else if none}No environments can be made until Docker, Podman, uv or Python 3 is installed.
				{:else}Venvs isolate nothing: jobs see the network and your files. Start Docker or Podman for sandboxed containers.{/if}
			</span>
		</div>
	{/if}

	<section class="envs" aria-label="Environments">
		{#each list?.envs ?? [] as e (e.name)}
			<article class="env" class:on={envFilter === e.name} class:creating={e.state === 'creating'} aria-labelledby="env-{e.name}">
				<div class="r1">
					<h2 id="env-{e.name}" class="mono nm">{e.name}</h2>
					<span class="tag" class:ok={e.state !== 'failed'} class:bad={e.state === 'failed'}>{#if e.state === 'creating'}<span class="spin"></span>{/if}{e.state}</span>
					<span class="tag">{e.runtime}</span>
				</div>
				<div class="mono small base">{envBase(e)}</div>
				<div class="chips">
					{#each e.packages.slice(0, 6) as p (p)}<span class="tag val">{p}</span>{/each}
					{#if e.packages.length > 6}<span class="tag num" title={e.packages.join(', ')}>+{e.packages.length - 6}</span>{/if}
					{#if e.network}<span class="tag ask">network</span>{:else if e.runtime === 'docker' || e.runtime === 'podman'}<span class="tag">no network</span>{/if}
					{#each e.secrets ?? [] as s (s)}<span class="tag val" title="Secret from the OS keychain">{s}</span>{/each}
				</div>
				{#if e.error}<p class="err small">{e.error}</p>{/if}
				<div class="muted small meta">
					{envUse(e, (t) => ago(t, suite.now))}{#if e.created_by}&nbsp;· made by <span style:color={agentColor(e.created_by)}>{e.created_by}</span>{/if}
				</div>
				<div class="acts">
					<button type="button" class="btn sm outline" aria-pressed={envFilter === e.name} onclick={() => filterTo(e.name)}>
						{#if e.running?.length}<span class="dot on"></span>{plural(e.running.length, 'job running', 'jobs running')}{:else}Jobs{/if}
					</button>
					<button type="button" class="btn sm danger-text" disabled={busy === e.name || e.state === 'creating' || !!e.running?.length} onclick={() => remove(e)}>Delete</button>
				</div>
			</article>
		{:else}
			<div class="empty wide">
				{#if problem}{problem.offline ? 'Start the daemon to see environments.' : problem.message}{:else if suite.online === false}Start the daemon to see environments.{:else if !list}Loading…{:else}No environments yet. Agents make them with env_create, or press New environment.{/if}
			</div>
		{/each}
	</section>

	<div class="cols">
		<section class="panel jobs" aria-label="Jobs">
			<div class="jh">
				<h2>Jobs</h2>
				<label class="sr-only" for="job-env">Environment</label>
				<select id="job-env" class="input sel" bind:value={envFilter}>
					<option value="">All environments</option>
					{#each envNames as n (n)}<option value={n}>{n}</option>{/each}
				</select>
			</div>
			<div class="jl" role="listbox" aria-label="Jobs">
				{#each jobs as j (j.id)}
					<button type="button" role="option" class="job" aria-selected={picked === j.id} onclick={() => pick(j.id)}>
						<span class="dot t-{jobTone(j)}" aria-label={TONE[jobTone(j)]}></span>
						<span class="mono jid">{j.id}</span>
						<span class="ellipsis mono cmd">{jobCmd(j)}</span>
						<span class="small faint when num">{ago(j.started_at, suite.now)}</span>
						<span class="small sub2 ellipsis"><span style:color={agentColor(j.agent)}>{j.agent}</span> · {j.env} · {jobState(j)}</span>
					</button>
				{:else}
					<div class="empty">{suite.online ? 'No jobs yet.' : 'Start the daemon to see jobs.'}</div>
				{/each}
				{#if jobsNext}<button type="button" class="btn sm outline more" onclick={() => loadJobs(true)}>Load older</button>{/if}
			</div>
		</section>

		<section class="panel detail" aria-label="Job">
			{#if job}
				<div class="dh">
					<div class="titles">
						<h2 class="mono">{job.id} <span class="tag t-{jobTone(job)}" class:ok={jobTone(job) !== 'bad'} class:bad={jobTone(job) === 'bad'}>{jobState(job)}</span></h2>
						<div class="mono cmdfull">{job.kind === 'create' ? jobCmd(job) : `$ ${job.cmd}`}</div>
					</div>
					{#if job.state === 'running'}
						<button type="button" class="btn md danger" disabled={busy === job.id} onclick={() => job && stop(job)}><Icon name="stop" size={12} />Stop</button>
					{/if}
				</div>
				<div class="muted small meta num">
					env {job.env}{job.project ? ` · workspace ${job.project}` : ''} · <span style:color={agentColor(job.agent)}>{job.agent}</span>{job.session ? ` (${job.session})` : ''} · started
					{stamp(job.started_at)}{job.ms !== null ? ` · took ${took(job.ms)}` : ''} · {bytes(job.bytes)} of output
				</div>
				<div class="tabs" role="tablist" aria-label="Output">
					<button type="button" role="tab" class="tab" aria-selected={tab === 'output'} onclick={() => (tab = 'output')}>{job.state === 'running' ? 'Live output' : 'Output'}</button>
					<button
						type="button"
						role="tab"
						class="tab"
						aria-selected={tab === 'log'}
						disabled={!job.log}
						title={job.log ? job.log : "An env's creation keeps no log file"}
						onclick={() => ((tab = 'log'), loadLog())}>Log file</button
					>
				</div>
				{#if tab === 'output'}
					<div class="obar small muted">
						<span>What it printed, secrets redacted.{job.bytes > 4096 && !stream[job.id] ? ' The first 1 KB and the last 3 KB; the log file has all of it.' : ''}</span>
						<label class="check"><input type="checkbox" bind:checked={follow} />Follow</label>
					</div>
					<pre class="out" bind:this={outEl} aria-label="Output of {job.id}">{shown || (job.state === 'running' ? 'Waiting for output…' : '(no output)')}</pre>
				{:else}
					<div class="obar small muted">
						{#if log}<span class="mono">{log.path}</span><span>{bytes(log.size)}{log.truncated ? ' · showing the last 512 KB' : ''}</span>{/if}
						<button type="button" class="btn sm outline" onclick={loadLog}>Reload</button>
					</div>
					{#if logProblem}<div class="empty">{logProblem}</div>{:else}<pre class="out" aria-label="Log of {job.id}">{log?.text ?? 'Loading…'}</pre>{/if}
				{/if}
				{#if job.error && job.state !== 'running'}<p class="err small">{job.error}</p>{/if}
			{:else}
				<div class="empty">Pick a job to see what it printed, live while it runs, and its full log.</div>
			{/if}
		</section>
	</div>
</div>

<Dialog bind:open={dialog} title="New environment" wide>
	<form
		id="new-env"
		class="form"
		onsubmit={(e) => {
			e.preventDefault();
			create();
		}}
	>
		<p class="muted small">Made as you, so nothing waits for an approval. Its build runs as a job; agents use it by name (env_exec).</p>
		<label class="field">Name <input class="input mono" bind:value={form.name} required maxlength="40" placeholder="py" /></label>
		{#if list?.sandboxed}
			<div class="seg" role="radiogroup" aria-label="Built from">
				<label class="segbtn" class:on={form.base === 'python'}><input type="radio" bind:group={form.base} value="python" />Python version</label>
				<label class="segbtn" class:on={form.base === 'image'}><input type="radio" bind:group={form.base} value="image" />Container image</label>
			</div>
		{/if}
		{#if form.base === 'image' && list?.sandboxed}
			<label class="field">Image <input class="input mono" bind:value={form.image} placeholder="node:22-slim" /></label>
		{:else}
			<label class="field"
				>Python version (optional) <input class="input mono" bind:value={form.python} placeholder={list?.sandboxed ? '3.12' : 'the Python on PATH'} inputmode="decimal" /></label
			>
		{/if}
		<label class="field">Packages (pip requirements, one per line or comma-separated) <textarea class="input mono" rows="3" bind:value={form.packages} placeholder="numpy&#10;pandas==2.2"></textarea></label>
		<label class="field">Secrets (names from Settings › Secrets: every job in this env gets them, whichever agent runs it) <input class="input mono" bind:value={form.secrets} placeholder="OPENAI_API_KEY" /></label>
		<label class="check">
			<input type="checkbox" bind:checked={form.network} />
			<span>Network access for its jobs{list && !list.sandboxed ? ' (venvs have it anyway: they cannot block it)' : ''}</span>
		</label>
	</form>
	{#snippet actions()}
		<button type="button" class="btn md outline" onclick={() => (dialog = false)}>Cancel</button>
		<button type="submit" form="new-env" class="btn md primary" disabled={busy === 'create' || !form.name.trim()}>
			{#if busy === 'create'}<span class="spin"></span>{/if}Create
		</button>
	{/snippet}
</Dialog>

<style>
	.view {
		display: flex;
		flex-direction: column;
		gap: 16px;
		height: 100%;
		min-height: 0;
		overflow-y: auto;
		padding-bottom: 16px;
	}

	.rt {
		display: flex;
		align-items: baseline;
		gap: 10px;
		flex-wrap: wrap;
		padding: 10px 14px;
		font-size: 13px;
	}

	.rt.warn {
		border-color: var(--warning-border);
		background: var(--warning-bg);
	}

	.rt.warn .label-caps,
	.rt.warn .muted {
		color: var(--warning);
	}

	/* Env tiles sharing hairlines: the gap shows the rule behind them. */
	.envs {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(260px, 1fr));
		gap: 1px;
		background: var(--rule);
		border: 1px solid var(--rule);
	}

	.wide {
		grid-column: 1 / -1;
	}

	.envs .empty {
		background: var(--panel);
		border: 0;
	}

	.env {
		background: var(--panel);
		padding: 14px 16px;
		display: flex;
		flex-direction: column;
		gap: 8px;
		min-width: 0;
	}

	.env.on {
		background: var(--selected);
		box-shadow: inset 0 0 0 1px var(--selected-border);
	}

	/* Not there yet: a dashed slot while it builds. */
	.env.creating {
		outline: 1px dashed var(--line);
		outline-offset: -1px;
	}

	.r1 {
		display: flex;
		align-items: center;
		gap: 8px;
	}

	/* Names are values: keep their case. */
	.nm {
		font-size: 13px;
		color: var(--text);
		text-transform: none;
		letter-spacing: normal;
		margin-right: auto;
		overflow-wrap: anywhere;
	}

	.tag .spin {
		width: 10px;
		height: 10px;
		margin-right: 6px;
	}

	.base {
		color: var(--text-2);
		overflow-wrap: anywhere;
	}

	.chips {
		display: flex;
		flex-wrap: wrap;
		gap: 4px;
	}

	.chips:empty {
		display: none;
	}

	/* Package and secret names are values: keep their case. */
	.val {
		text-transform: none;
		color: var(--text-2);
	}

	.small {
		font-size: 12px;
	}

	.meta {
		overflow-wrap: anywhere;
	}

	.err {
		color: var(--danger);
		overflow-wrap: anywhere;
		margin: 0;
	}

	.acts {
		display: flex;
		gap: 8px;
		margin-top: auto;
	}

	.cols {
		display: grid;
		grid-template-columns: minmax(260px, 340px) minmax(0, 1fr);
		gap: 16px;
		min-height: 420px;
	}

	.jobs {
		display: flex;
		flex-direction: column;
		min-height: 0;
		max-height: 640px;
	}

	.jh {
		display: flex;
		align-items: center;
		gap: 8px;
		padding: 10px 14px;
		border-bottom: 1px solid var(--rule);
	}

	.jh h2 {
		margin-right: auto;
	}

	.sel {
		width: auto;
		height: 32px;
		font-size: 12px;
		max-width: 170px;
	}

	.jl {
		flex: 1;
		min-height: 0;
		overflow-y: auto;
		display: flex;
		flex-direction: column;
	}

	.jl .empty {
		margin: 12px;
	}

	.job {
		display: grid;
		grid-template-columns: 8px auto minmax(0, 1fr) auto;
		align-items: center;
		gap: 4px 10px;
		padding: 9px 14px;
		border: 0;
		border-bottom: 1px solid var(--border-soft);
		background: transparent;
		text-align: left;
		font-size: 13px;
		white-space: normal;
	}

	.job:hover {
		background: var(--raised);
	}

	.job[aria-selected='true'] {
		background: var(--selected);
		box-shadow: inset 0 0 0 1px var(--selected-border);
	}

	.jid {
		font-size: 12px;
		color: var(--muted);
	}

	.cmd {
		font-size: 12px;
	}

	.when {
		white-space: nowrap;
	}

	.sub2 {
		grid-column: 2 / -1;
		color: var(--muted);
	}

	.dot.t-run {
		background: var(--primary);
	}

	.dot.t-ok {
		background: var(--running);
	}

	.dot.t-bad {
		background: var(--danger);
	}

	.more {
		align-self: center;
		margin: 8px 0;
	}

	.detail {
		display: flex;
		flex-direction: column;
		gap: 10px;
		padding: 16px 18px;
		min-width: 0;
	}

	.dh {
		display: flex;
		align-items: flex-start;
		gap: 12px;
	}

	.titles {
		flex: 1;
		min-width: 0;
		display: flex;
		flex-direction: column;
		gap: 4px;
	}

	/* The job id is a value: keep its case. */
	.titles h2 {
		display: flex;
		align-items: center;
		gap: 10px;
		font-size: 13px;
		color: var(--text);
		text-transform: none;
		letter-spacing: normal;
	}

	.cmdfull {
		font-size: 12px;
		color: var(--text-2);
		white-space: pre-wrap;
		overflow-wrap: anywhere;
		max-height: 72px;
		overflow-y: auto;
	}

	.obar {
		display: flex;
		align-items: center;
		gap: 12px;
		flex-wrap: wrap;
	}

	.obar > span:first-child {
		margin-right: auto;
	}

	.check {
		display: flex;
		align-items: center;
		gap: 6px;
	}

	.out {
		margin: 0;
		background: var(--ground);
		border: 1px solid var(--rule);
		padding: 10px 12px;
		font-family: var(--font-mono);
		font-size: 12px;
		line-height: 1.5;
		color: var(--text-2);
		white-space: pre-wrap;
		word-break: break-word;
		min-height: 220px;
		max-height: 480px;
		overflow: auto;
	}

	.form {
		display: flex;
		flex-direction: column;
		gap: 12px;
	}

	.form .check {
		font-size: 13px;
		gap: 10px;
	}

	.form .check input {
		width: 18px;
		height: 18px;
	}

	/* Square segments sharing edges; the picked one lights up. */
	.seg {
		display: inline-flex;
		align-self: flex-start;
	}

	.segbtn {
		position: relative;
		height: 32px;
		padding: 0 12px;
		display: inline-flex;
		align-items: center;
		border: 1px solid var(--line);
		font-family: var(--font-mono);
		font-size: 11px;
		font-weight: 500;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		color: var(--muted);
		cursor: pointer;
	}

	.segbtn + .segbtn {
		margin-left: -1px;
	}

	.segbtn.on {
		z-index: 1;
		background: var(--accent-tint);
		color: var(--accent);
		border-color: var(--accent-2);
	}

	.segbtn input {
		position: absolute;
		opacity: 0;
		width: 1px;
		height: 1px;
	}
</style>
