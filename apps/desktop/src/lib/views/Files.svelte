<script lang="ts" module>
	// Where the human was survives switching views.
	let lastProject = '';
	let lastPath = '';
	let lastOpen = new Set<string>();
</script>

<script lang="ts">
	import { untrack } from 'svelte';
	import { api, call, qs, toProblem, type Problem, type Ref } from '../api';
	import { lineDiff, type LineRow } from '../diff';
	import Header from '../components/Header.svelte';
	import Icon from '../components/Icon.svelte';
	import { ago, bytes, count, plural, stamp } from '../format';
	import { buildTree, fileUrl, imageType, parents, visibleRows, type Entry } from '../files';
	import { arrowNav } from '../keys';
	import { suite } from '../suite.svelte';

	type Workspace = { project: string; entity: Ref | null; root: string; files: number; bytes: number };
	type Version = { version: number; size: number; sha256: string; replaced_by: string; replaced_at: string };
	type FileView = {
		project: string;
		path: string;
		size: number;
		etag: string;
		modified?: string;
		version: number;
		is_text: boolean;
		text?: string;
		base64?: string;
		truncated?: boolean;
		versions: Version[];
	};

	let workspaces = $state<Workspace[]>([]);
	let project = $state(lastProject);
	let entries = $state<Entry[]>([]);
	let root = $state('');
	let truncatedTree = $state(false);
	let open = $state(new Set(lastOpen));
	let filter = $state('');
	let path = $state(lastPath);
	let file = $state<FileView | null>(null);
	let problem = $state<Problem | null>(null);
	let fileProblem = $state<Problem | null>(null);
	let loading = $state(false);
	let diffWith = $state<number | null>(null);
	let diff = $state<LineRow[] | null>(null);
	let busy = $state<number | null>(null);
	let seq = 0;

	const ws = $derived(workspaces.find((w) => w.project === project));
	const tree = $derived(buildTree(filter.trim() ? entries.filter((e) => e.kind !== 'dir' && e.path.toLowerCase().includes(filter.trim().toLowerCase())) : entries));
	const rows = $derived(visibleRows(tree, filter.trim() ? new Set(entries.filter((e) => e.kind === 'dir').map((e) => e.path).concat(entries.flatMap((e) => parents(e.path)))) : open));
	const image = $derived(file?.base64 && imageType(file.path) ? `data:${imageType(file.path)};base64,${file.base64}` : null);
	const lineCount = $derived(file?.text ? file.text.split('\n').length : 0);
	const gutter = $derived(Array.from({ length: Math.min(lineCount, 100000) }, (_, i) => i + 1).join('\n'));

	async function loadWorkspaces() {
		try {
			const r = await api<{ workspaces: Workspace[] }>('GET', '/api/files');
			workspaces = r.workspaces;
			if (!project && workspaces.length) pick(workspaces[0].project);
			problem = null;
		} catch (e) {
			problem = toProblem(e);
		}
	}

	async function loadTree() {
		if (!project) return;
		const n = ++seq;
		loading = true;
		try {
			const r = await api<{ root: string; entries: Entry[]; truncated?: boolean }>('GET', fileUrl(project));
			if (n !== seq) return;
			entries = r.entries;
			root = r.root;
			truncatedTree = !!r.truncated;
			problem = null;
		} catch (e) {
			if (n === seq) problem = toProblem(e);
		} finally {
			if (n === seq) loading = false;
		}
	}

	function pick(p: string, at = '') {
		project = lastProject = p;
		path = lastPath = at;
		file = null;
		diff = null;
		entries = [];
		if (at) open = lastOpen = new Set([...open, ...parents(at)]);
		loadTree();
		if (at) openFile(at);
	}

	async function openFile(p: string) {
		path = lastPath = p;
		diff = null;
		diffWith = null;
		try {
			file = await api<FileView>('GET', fileUrl(project, p));
			fileProblem = null;
		} catch (e) {
			file = null;
			fileProblem = toProblem(e);
		}
	}

	function toggle(dir: string, to?: boolean) {
		const next = new Set(open);
		if (to ?? !next.has(dir)) next.add(dir);
		else next.delete(dir);
		open = lastOpen = next;
	}

	function rowKey(e: KeyboardEvent, node: { path: string; dir: boolean }) {
		if (node.dir && (e.key === 'ArrowRight' || e.key === 'ArrowLeft')) {
			e.preventDefault();
			toggle(node.path, e.key === 'ArrowRight');
		}
	}

	/** The line diff of kept version `v` against the file now. */
	async function compare(v: number) {
		if (!file?.is_text) return;
		diffWith = v;
		try {
			const old = await api<FileView>('GET', `${fileUrl(project, path)}${qs({ version: v })}`);
			if (diffWith !== v || !file) return;
			diff = lineDiff(old.text ?? '', file.text ?? '');
		} catch (e) {
			suite.fail(e);
			diffWith = null;
		}
	}

	async function restore(v: number) {
		const a = await suite.confirm({
			title: `Restore version ${v} of ${path}?`,
			body: 'It becomes the file content again. What the file holds now is kept as a version, so this can be undone the same way.',
			confirm: 'Restore'
		});
		if (!a) return;
		busy = v;
		try {
			await api('POST', `${fileUrl(project, path)}/restore`, { version: v });
			suite.toast(`Restored version ${v} of ${path}`);
			await Promise.all([openFile(path), loadTree()]);
		} catch (e) {
			suite.fail(e);
		} finally {
			busy = null;
		}
	}

	async function openFolder() {
		try {
			await call('open_path', { path: root });
		} catch (e) {
			suite.fail(e);
		}
	}

	$effect(() => {
		const f = suite.openFile;
		if (!f) return;
		suite.openFile = null;
		untrack(() => {
			// Files may name a workspace by its slug, its project id or its name.
			const w = workspaces.find((x) => x.project === f.project || x.entity?.id === f.project || x.entity?.name === f.project);
			pick(w?.project ?? f.project, f.path ?? '');
		});
	});

	$effect(() => {
		if (suite.online)
			untrack(() => {
				loadWorkspaces();
				if (project) {
					loadTree();
					if (path) openFile(path);
				}
			});
	});

	// Agents and the watcher change files: refresh what is on screen, and the workspaces (a new
	// one, the file counts) at most every 500 ms.
	let wsTimer: ReturnType<typeof setTimeout> | undefined;
	$effect(() => {
		const off = suite.onEventAny((e) => {
			if (e.type !== 'event' || !/^file\./.test(e.event)) return;
			loadTree();
			if (path && e.summary.includes(path)) openFile(path);
			wsTimer ??= setTimeout(() => {
				wsTimer = undefined;
				loadWorkspaces();
			}, 500);
		});
		return () => {
			off();
			clearTimeout(wsTimer);
		};
	});
</script>

<div class="view">
	<Header title="Files" subtitle="Project workspaces: what agents wrote, every version kept." search={false}>
		<label class="sr-only" for="ws-pick">Workspace</label>
		<select id="ws-pick" class="input ws" value={project} onchange={(e) => pick(e.currentTarget.value)}>
			{#if !workspaces.some((w) => w.project === project)}<option value={project}>{project || 'No workspace'}</option>{/if}
			{#each workspaces as w (w.project)}
				<option value={w.project}>{w.entity?.name ?? w.project} · {plural(w.files, 'file', 'files')}</option>
			{/each}
		</select>
		<button type="button" class="btn" disabled={!root || !entries.length} onclick={openFolder}><Icon name="folder" />Open folder</button>
	</Header>

	<div class="cols">
		<section class="panel treep" aria-label="Files of {ws?.entity?.name ?? project}">
			<div class="filter">
				<Icon name="search" size={14} />
				<label class="sr-only" for="file-filter">Filter files</label>
				<input id="file-filter" type="search" placeholder="Filter by path" bind:value={filter} autocomplete="off" />
			</div>
			<div class="tree" role="tree" tabindex="-1" aria-label="Files" onkeydown={(e) => arrowNav(e, '.node')}>
				{#each rows as { node, depth } (node.path)}
					<button
						type="button"
						class="node"
						role="treeitem"
						aria-level={depth + 1}
						aria-expanded={node.dir ? open.has(node.path) || !!filter.trim() : undefined}
						aria-selected={!node.dir && node.path === path}
						style:padding-left="{10 + depth * 16}px"
						onclick={() => (node.dir ? toggle(node.path) : openFile(node.path))}
						onkeydown={(e) => rowKey(e, node)}
					>
						<span class="twist" aria-hidden="true">{node.dir ? (open.has(node.path) || filter.trim() ? '▾' : '▸') : ''}</span>
						<span class="ellipsis nm" class:dir={node.dir}>{node.name}</span>
						{#if !node.dir}<span class="faint sz num">{bytes(node.size)}</span>{/if}
					</button>
				{:else}
					<div class="empty">
						{#if problem}{problem.offline ? 'Start the daemon to browse files.' : problem.message}{:else if !project}No workspaces yet: agents create one with files_write.{:else if loading}Loading…{:else if filter.trim()}No file matches.{:else}This workspace is empty.{/if}
					</div>
				{/each}
			</div>
			{#if truncatedTree}<div class="muted small pad">Showing the first {count(entries.length)} entries.</div>{/if}
		</section>

		<section class="panel preview" aria-label="Preview">
			{#if file}
				<div class="fh">
					<h2 class="mono path">{file.path}</h2>
					<span class="muted small num">{bytes(file.size)}{file.modified ? ` · changed ${ago(file.modified, suite.now)}` : ''} · version {file.version}</span>
				</div>
				{#if diff}
					<div class="dbar">
						<span class="small num">Version {diffWith} → now</span>
						<button type="button" class="btn sm outline" onclick={() => ((diff = null), (diffWith = null))}>Close diff</button>
					</div>
					<div class="lines" role="table" aria-label="Line diff">
						{#each diff as r, i (i)}
							<div class="dl-row {r.op}" role="row">
								<span class="ln" role="cell">{r.a ?? ''}</span><span class="ln" role="cell">{r.b ?? ''}</span><span class="sign" role="cell">{r.op === 'add' ? '+' : r.op === 'del' ? '−' : ''}</span><span
									class="code"
									role="cell">{r.text}</span
								>
							</div>
						{/each}
					</div>
				{:else if image}
					<div class="img"><img src={image} alt={file.path} /></div>
				{:else if file.is_text}
					<div class="code-view"><pre class="gutter" aria-hidden="true">{gutter}</pre><pre class="src">{file.text}</pre></div>
				{:else}
					<div class="empty">A binary file ({bytes(file.size)}). Open the folder to use it.</div>
				{/if}
				{#if file.truncated}<div class="muted small">Showing the first 2 MB.</div>{/if}

				<h3 class="sh label-caps">Versions <span class="faint num">{file.versions.length} kept</span></h3>
				<ol class="versions">
					{#each file.versions as v (v.version)}
						<li class="vrow" class:on={diffWith === v.version}>
							<span class="mono muted">v{v.version}</span>
							<span class="grow small num">replaced by {v.replaced_by} · {stamp(v.replaced_at)} · {bytes(v.size)}</span>
							{#if file.is_text && !image}<button type="button" class="btn sm outline" onclick={() => compare(v.version)}>Diff with now</button>{/if}
							<button type="button" class="btn sm outline" disabled={busy !== null} onclick={() => restore(v.version)}>
								{#if busy === v.version}<span class="spin"></span>{/if}Restore
							</button>
						</li>
					{:else}
						<li class="muted small">No earlier versions. A version is kept each time an agent or you replace the file through Atoma; edits made outside it are not.</li>
					{/each}
				</ol>
			{:else if fileProblem}
				<div class="empty">{fileProblem.message}</div>
			{:else}
				<div class="empty">Pick a file to read it, compare its versions or restore one.</div>
			{/if}
		</section>
	</div>
</div>

<style>
	.view {
		display: flex;
		flex-direction: column;
		gap: 16px;
		height: 100%;
		min-height: 0;
	}

	.ws {
		width: auto;
		min-width: 220px;
	}

	.cols {
		flex: 1;
		min-height: 0;
		display: grid;
		grid-template-columns: minmax(240px, 320px) minmax(0, 1fr);
		gap: 16px;
		padding-bottom: 16px;
	}

	.treep {
		display: flex;
		flex-direction: column;
		min-height: 0;
	}

	.filter {
		display: flex;
		align-items: center;
		gap: 6px;
		height: 34px;
		padding: 0 10px;
		margin: 10px;
		border: 1px solid var(--line);
		background: var(--ground);
		color: var(--faint);
	}

	.filter:hover {
		border-color: var(--control);
	}

	.filter:focus-within {
		border-color: var(--accent);
	}

	.filter input {
		flex: 1;
		min-width: 0;
		border: 0;
		background: transparent;
		color: var(--text);
		font-size: 12px;
		outline: none;
	}

	.tree {
		flex: 1;
		min-height: 0;
		overflow-y: auto;
		display: flex;
		flex-direction: column;
		border-top: 1px solid var(--rule);
	}

	.tree .empty {
		margin: 12px;
	}

	.node {
		display: flex;
		align-items: center;
		gap: 6px;
		min-height: 30px;
		padding-right: 14px;
		border: 0;
		border-bottom: 1px solid var(--border-soft);
		background: transparent;
		text-align: left;
		font-size: 13px;
		min-width: 0;
		flex: none;
	}

	.node:hover {
		background: var(--raised);
	}

	.node[aria-selected='true'] {
		background: var(--selected);
		box-shadow: inset 0 0 0 1px var(--selected-border);
	}

	.twist {
		flex: 0 0 10px;
		font-size: 11px;
		color: var(--faint);
	}

	.nm {
		flex: 1;
	}

	.nm.dir {
		font-weight: 600;
	}

	.sz {
		font-size: 11px;
		white-space: nowrap;
	}

	.pad {
		padding: 8px 14px;
		border-top: 1px solid var(--rule);
	}

	.small {
		font-size: 12px;
	}

	.preview {
		min-height: 0;
		overflow-y: auto;
		padding: 16px 18px;
		display: flex;
		flex-direction: column;
		gap: 12px;
	}

	.fh {
		display: flex;
		flex-direction: column;
		gap: 2px;
	}

	/* A path is a value: keep its case. */
	.path {
		font-size: 13px;
		color: var(--text);
		text-transform: none;
		letter-spacing: normal;
		overflow-wrap: anywhere;
	}

	.code-view {
		display: flex;
		background: var(--ground);
		border: 1px solid var(--rule);
		max-height: 60vh;
		overflow: auto;
		font-family: var(--font-mono);
		font-size: 12px;
		line-height: 1.55;
	}

	.code-view pre {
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

	.img {
		background: var(--ground);
		border: 1px solid var(--rule);
		padding: 12px;
		display: grid;
		place-items: center;
	}

	.img img {
		max-width: 100%;
		max-height: 60vh;
	}

	.dbar {
		display: flex;
		align-items: center;
		justify-content: space-between;
	}

	.lines {
		background: var(--ground);
		border: 1px solid var(--rule);
		max-height: 60vh;
		overflow: auto;
		font-family: var(--font-mono);
		font-size: 12px;
		line-height: 1.55;
		padding: 6px 0;
	}

	.dl-row {
		display: grid;
		grid-template-columns: 44px 44px 16px max-content;
	}

	.dl-row.add {
		background: var(--diff-add);
	}

	.dl-row.del {
		background: var(--diff-del);
	}

	.ln {
		color: var(--faint);
		text-align: right;
		padding-right: 8px;
		user-select: none;
	}

	.sign {
		color: var(--muted);
	}

	.code {
		white-space: pre;
		padding-right: 12px;
		color: var(--text-2);
	}

	.sh {
		margin: 4px 0 0;
	}

	.sh .faint {
		margin-left: 6px;
	}

	.versions {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		border-top: 1px solid var(--rule);
	}

	.vrow {
		display: flex;
		align-items: center;
		gap: 10px;
		padding: 8px 10px;
		border-bottom: 1px solid var(--border-soft);
	}

	.vrow.on {
		background: var(--selected);
		box-shadow: inset 0 0 0 1px var(--selected-border);
	}

	.versions > li:not(.vrow) {
		padding: 10px 0;
	}

	.grow {
		flex: 1;
		min-width: 0;
	}
</style>
