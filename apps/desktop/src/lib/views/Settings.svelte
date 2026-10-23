<script lang="ts">
	import { onMount, untrack } from 'svelte';
	import { api, call, toProblem, type Snapshot } from '../api';
	import { parseValue, readKey, setKey, tomlValue } from '../config';
	import Icon from '../components/Icon.svelte';
	import { ago, bytes, plural, repoName, stamp } from '../format';
	import { suite, type Theme } from '../suite.svelte';
	import { term } from '../term.svelte';

	type DesktopStatus = { installed: boolean; connected: string[] };
	type CodeStatus = { installed: boolean; connected: boolean };

	let desktop = $state<DesktopStatus | null>(null);
	let code = $state<CodeStatus | null>(null);
	let busy = $state<string | null>(null);
	let autostart = $state<boolean | null>(null);

	let configText = $state<string | null>(null);
	let repoInput = $state('');
	let engine = $state({ model: '', idle: 600, writes: 60, forgets: 5 });
	let saved = $state({ model: '', idle: 600, writes: 60, forgets: 5 });
	let snapshots = $state<Snapshot[] | null>(null);

	const on = $derived(suite.online === true);
	const savedRepo = $derived(configText ? String(parseValue(readKey(configText, 'sync', 'repo')) ?? '') : '');
	const addr = $derived(suite.status?.addr || String((configText && parseValue(readKey(configText, 'server', 'bind'))) || '127.0.0.1:7878'));
	const dirty = $derived(JSON.stringify(engine) !== JSON.stringify(saved));
	const valid = $derived([engine.idle, engine.forgets].every((n) => Number.isInteger(n) && n >= 0) && Number.isInteger(engine.writes) && engine.writes >= 1);
	const MODELS = ['bge-small-en-v1.5', 'hash', 'none'];
	/** One daemon operation at a time: a restore must not race a restart. */
	const locked = $derived(suite.starting || suite.stopping || term.running || busy === 'engine');

	async function checkApps() {
		[desktop, code, autostart] = await Promise.all([
			call<DesktopStatus>('claude_desktop_status').catch(() => ({ installed: false, connected: [] })),
			call<CodeStatus>('claude_code_status').catch(() => ({ installed: false, connected: false })),
			call<boolean>('autostart_get').catch(() => null)
		]);
	}

	async function loadConfig() {
		try {
			const r = await api<{ path: string; text: string }>('GET', '/api/config');
			const typed = repoInput.trim() !== savedRepo;
			configText = r.text;
			const num = (section: string, key: string, d: number) => {
				const v = parseValue(readKey(r.text, section, key));
				return typeof v === 'number' ? v : d;
			};
			saved = {
				model: String(parseValue(readKey(r.text, 'embedding', 'model')) ?? 'bge-small-en-v1.5'),
				idle: num('embedding', 'idle_unload_secs', 600),
				writes: num('limits', 'writes_per_minute', 60),
				forgets: num('limits', 'forgets_per_session', 5)
			};
			engine = { ...saved };
			// A URL being typed survives a reload (the daemon restarting, a sync).
			if (!typed) repoInput = String(parseValue(readKey(r.text, 'sync', 'repo')) ?? '');
		} catch {
			configText = null;
		}
	}

	async function loadSnapshots() {
		try {
			snapshots = (await api<{ snapshots: Snapshot[] }>('GET', '/api/snapshots')).snapshots;
		} catch {
			snapshots = null;
		}
	}

	onMount(() => {
		checkApps();
	});

	$effect(() => {
		if (suite.online) untrack(() => (loadConfig(), loadSnapshots()));
	});

	async function run(key: string, cmd: string) {
		busy = key;
		try {
			suite.toast(await call<string>(cmd));
		} catch (e) {
			suite.fail(e);
		} finally {
			busy = null;
			checkApps();
		}
	}

	async function copy(text: string, what: string) {
		try {
			await navigator.clipboard.writeText(text);
			suite.toast(`Copied the ${what}`);
		} catch (e) {
			suite.toast(`Could not copy: ${toProblem(e).message}`, { error: true });
		}
	}

	async function copyHeader() {
		try {
			await call('copy_auth_header');
			suite.toast('Copied the Authorization header. Treat it like a password.');
		} catch (e) {
			suite.fail(e);
		}
	}

	async function syncNow() {
		const url = repoInput.trim();
		if (!url && !savedRepo) return suite.toast('Paste the URL of your private data repo first.', { error: true });
		if (!on) await term.run(url && url !== savedRepo ? `sync --repo "${url}"` : 'sync');
		else if (!url || url === savedRepo) await suite.sync();
		else if (!savedRepo) await term.run(`sync --repo "${url}"`);
		else {
			// Another repo: save it, then sync with it (the CLI reads config.toml each run).
			try {
				const now = await api<{ text: string }>('GET', '/api/config');
				await api('PUT', '/api/config', { text: setKey(now.text, 'sync', 'repo', tomlValue(url)) });
			} catch (e) {
				return suite.fail(e);
			}
			await term.run('sync');
		}
		if (suite.online) loadConfig();
		suite.refresh();
	}

	async function exportBrain() {
		const a = await suite.confirm({
			title: 'Export the brain',
			body: 'Writes every table as JSON lines plus a manifest into a brain folder inside the folder you name. Works while agents are connected.',
			confirm: 'Export',
			input: { label: 'Folder', placeholder: 'D:\\brain-backup' }
		});
		if (!a) return;
		if (!on) return term.run(`export "${a.value}"`);
		try {
			const r = await api<{ dir: string; counts?: Record<string, number> }>('POST', '/api/export', { dir: a.value });
			suite.toast(`Exported to ${r.dir}${r.counts?.memories !== undefined ? ` (${r.counts.memories} memories)` : ''}`);
		} catch (e) {
			suite.fail(e);
		}
	}

	async function importBrain() {
		const a = await suite.confirm({
			title: 'Import a brain',
			body: 'Replaces this brain and the workspace files with the export in that folder (the folder that holds brain/). This brain is snapshotted first, and what a replaced or removed workspace file held is kept as a file version. Keys, approvals and the inbox stay as they are. The daemon stops for a moment; connected agents reconnect when their apps restart.',
			confirm: 'Import and replace',
			danger: true,
			input: { label: 'Export folder', placeholder: 'D:\\brain-backup' }
		});
		if (a) await term.run(`import "${a.value}" --yes`);
		loadSnapshots();
	}

	async function saveEngine() {
		const n = suite.sessions.length;
		if (n) {
			const a = await suite.confirm({
				title: 'Restart the daemon?',
				body: `${plural(n, 'agent is', 'agents are')} connected. They lose AgentSuite until their apps restart.`,
				confirm: 'Save and restart'
			});
			if (!a) return;
		}
		busy = 'engine';
		try {
			let text = (await api<{ text: string }>('GET', '/api/config')).text;
			if (engine.model !== saved.model) text = setKey(text, 'embedding', 'model', tomlValue(engine.model));
			if (engine.idle !== saved.idle) text = setKey(text, 'embedding', 'idle_unload_secs', tomlValue(engine.idle));
			if (engine.writes !== saved.writes) text = setKey(text, 'limits', 'writes_per_minute', tomlValue(engine.writes));
			if (engine.forgets !== saved.forgets) text = setKey(text, 'limits', 'forgets_per_session', tomlValue(engine.forgets));
			await api('PUT', '/api/config', { text });
			suite.toast('Saved config.toml. Restarting the daemon…');
			await suite.restartDaemon();
			await loadConfig();
		} catch (e) {
			suite.fail(e);
		} finally {
			busy = null;
		}
	}

	async function restore(s: Snapshot) {
		const a = await suite.confirm({
			title: `Restore the snapshot of ${stamp(s.created_at)}?`,
			body: `${s.name} replaces the current brain, which is snapshotted first. The daemon stops for a moment; connected agents reconnect when their apps restart.`,
			confirm: 'Restore',
			danger: true
		});
		if (a) await term.run(`restore ${s.name} --yes`);
		loadSnapshots();
	}

	async function setAutostart(enabled: boolean) {
		try {
			await call('autostart_set', { enabled });
			autostart = enabled;
			suite.toast(enabled ? 'The daemon now starts when you sign in to Windows.' : 'The daemon no longer starts with Windows.');
		} catch (e) {
			autostart = !enabled;
			suite.fail(e);
		}
	}

	async function openFolder() {
		try {
			await call('open_path');
		} catch (e) {
			suite.fail(e);
		}
	}

	const kindLabel = (k: string) => (k === 'pre-import' ? 'before import' : k);
	const THEMES: [Theme, string][] = [
		['dark', 'Dark'],
		['light', 'Light'],
		['system', 'Match Windows']
	];
</script>

<div class="view">
	<header class="head">
		<h1>Settings</h1>
		<div class="sub">Changes are written to config.toml and apply after a daemon restart.</div>
	</header>

	<div class="grid">
		<section aria-labelledby="h-conn" class="panel sec">
			<h2 id="h-conn">Connected apps</h2>
			<div class="app">
				<div class="who">
					<span class="name">Claude Desktop</span>
					<span class="sub2">
						{#if !desktop}Checking…{:else if desktop.connected.length}Registered in claude_desktop_config.json{desktop.connected.length > 1 ? ` (${desktop.connected.length} copies)` : ''}{:else if desktop.installed}Not registered yet{:else}Not found on this PC; Connect prepares its config{/if}
					</span>
				</div>
				{#if desktop?.connected.length}
					<span class="ok">Connected</span>
					<button type="button" class="btn md outline" disabled={busy !== null} onclick={() => run('desktop', 'claude_desktop_disconnect')}>
						{#if busy === 'desktop'}<span class="spin"></span>{/if}Remove
					</button>
				{:else}
					<button type="button" class="btn md primary" disabled={!desktop || busy !== null} onclick={() => run('desktop', 'claude_desktop_connect')}>
						{#if busy === 'desktop'}<span class="spin"></span>{/if}Connect
					</button>
				{/if}
			</div>
			<div class="app">
				<div class="who">
					<span class="name">Claude Code</span>
					<span class="sub2" class:mono={code?.installed}>
						{#if !code}Checking…{:else if !code.installed}Claude Code (claude) is not on PATH{:else}claude mcp add --scope user agentsuite{/if}
					</span>
				</div>
				{#if code?.connected}
					<span class="ok">Connected</span>
					<button type="button" class="btn md outline" disabled={busy !== null} onclick={() => run('code', 'claude_code_disconnect')}>
						{#if busy === 'code'}<span class="spin"></span>{/if}Remove
					</button>
				{:else}
					<button type="button" class="btn md primary" disabled={!code?.installed || busy !== null} onclick={() => run('code', 'claude_code_connect')}>
						{#if busy === 'code'}<span class="spin"></span>{/if}Connect
					</button>
				{/if}
			</div>
			<div class="app col">
				<span class="name">Any HTTP MCP client</span>
				<div class="copyrow mono">
					<span class="ellipsis">http://{addr}/mcp</span>
					<button type="button" class="btn sm outline sans" onclick={() => copy(`http://${addr}/mcp`, 'URL')}><Icon name="copy" size={14} />Copy URL</button>
				</div>
				<div class="copyrow mono">
					<span class="ellipsis">Authorization: Bearer ••••••••••••••••</span>
					<button type="button" class="btn sm outline sans" onclick={copyHeader}><Icon name="copy" size={14} />Copy header</button>
				</div>
			</div>
		</section>

		<section aria-labelledby="h-sync" class="panel sec">
			<h2 id="h-sync">Sync and backup</h2>
			<label class="field"
				>Brain data repo
				<input class="input mono" type="url" bind:value={repoInput} placeholder="https://github.com/YOU/AgentSuite-brain" spellcheck="false" />
			</label>
			<div class="muted line">
				{#if suite.status?.sync?.last_sync_at}
					Last sync {ago(suite.status.sync.last_sync_at, suite.now)} · {repoName(suite.status.sync.repo)}
				{:else if savedRepo}
					Not synced yet with {repoName(savedRepo)}
				{:else}
					No data repo yet: create an empty private repo and paste its URL.
				{/if}
			</div>
			<div class="btns">
				<button type="button" class="btn primary" disabled={suite.syncing || locked} onclick={syncNow}>
					{#if suite.syncing}<span class="spin"></span>{/if}Sync now
				</button>
				<button type="button" class="btn raised-btn" disabled={locked} onclick={exportBrain}>Export…</button>
				<button type="button" class="btn raised-btn" disabled={locked} onclick={importBrain}>Import…</button>
			</div>
			<div class="info">Sync moves the brain between devices. It stops and asks which side wins when both changed, and snapshots this device first.</div>
		</section>

		<section aria-labelledby="h-engine" class="panel sec">
			<h2 id="h-engine">Search engine and limits</h2>
			{#if configText === null}
				<div class="muted line">{on ? 'Loading config.toml…' : 'Start the daemon to change these settings.'}</div>
			{/if}
			<fieldset class="two" disabled={configText === null}>
				<label class="field"
					>Embedding model
					<select class="input" bind:value={engine.model}>
						{#each MODELS.includes(engine.model) || !engine.model ? MODELS : [...MODELS, engine.model] as m (m)}
							<option value={m}>{m === 'hash' ? 'hash (offline, no download)' : m === 'none' ? 'none (keyword only)' : m}</option>
						{/each}
					</select>
				</label>
				<label class="field">Unload model after idle (s) <input class="input" type="number" min="0" step="1" bind:value={engine.idle} /></label>
				<label class="field">Writes per agent per minute <input class="input" type="number" min="1" step="1" bind:value={engine.writes} /></label>
				<label class="field">Forgets per agent per hour <input class="input" type="number" min="0" step="1" bind:value={engine.forgets} /></label>
			</fieldset>
			{#if !valid}<div class="err">Use whole numbers; writes per minute must be at least 1.</div>{/if}
			<button type="button" class="btn primary start" disabled={!on || !dirty || !valid || locked} onclick={saveEngine}>
				{#if busy === 'engine'}<span class="spin"></span>{/if}Save and restart daemon
			</button>
		</section>

		<section aria-labelledby="h-data" class="panel sec">
			<h2 id="h-data">Data and snapshots</h2>
			<div class="copyrow mono">
				<span class="ellipsis" title={suite.home}>{suite.home}</span>
				<button type="button" class="btn md outline sans" onclick={openFolder}>Open folder</button>
			</div>
			<div class="snaps">
				{#if snapshots === null}
					<div class="muted line">{on ? 'Loading snapshots…' : 'Start the daemon to list snapshots.'}</div>
				{:else}
					{#each snapshots as s (s.name)}
						<div class="snap">
							<span class="mono ellipsis sname" title="File names are in UTC">{s.name}</span>
							<span class="muted small">{stamp(s.created_at)} · {bytes(s.bytes)} · {kindLabel(s.kind)}</span>
							<button type="button" class="btn sm outline" disabled={locked} onclick={() => restore(s)}>Restore</button>
						</div>
					{:else}
						<div class="muted line">No snapshots yet. The daemon takes one every day.</div>
					{/each}
				{/if}
			</div>
			<button type="button" class="btn md raised-btn start" disabled={!on} onclick={async () => ((await suite.snapshot()) && loadSnapshots())}>
				<Icon name="snapshot" size={14} />Snapshot now
			</button>
			<label class="check">
				<input type="checkbox" checked={autostart ?? false} disabled={autostart === null} onchange={(e) => setAutostart(e.currentTarget.checked)} />
				Start the daemon when Windows starts
			</label>
		</section>

		<section aria-labelledby="h-look" class="panel sec">
			<h2 id="h-look">Appearance</h2>
			<div class="seg" role="radiogroup" aria-labelledby="h-look">
				{#each THEMES as [id, label] (id)}
					<label class="segbtn" class:on={suite.theme === id}>
						<input type="radio" name="theme" value={id} checked={suite.theme === id} onchange={() => suite.setTheme(id)} />
						{label}
					</label>
				{/each}
			</div>
			<div class="muted line">Shortcuts: Ctrl+K search · Ctrl+1–5 views · Ctrl+` terminal · ↑↓ in lists and the terminal history.</div>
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
		overflow-y: auto;
		padding-bottom: 16px;
	}

	.head {
		display: flex;
		flex-direction: column;
		gap: 2px;
	}

	h1 {
		font-size: 22px;
		font-weight: 700;
		letter-spacing: -0.01em;
	}

	.sub {
		color: var(--muted);
		font-size: 13px;
	}

	.grid {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(420px, 1fr));
		gap: 16px;
		align-items: start;
	}

	.sec {
		padding: 20px;
		display: flex;
		flex-direction: column;
		gap: 14px;
		min-width: 0;
	}

	h2 {
		font-size: 15px;
		font-weight: 600;
	}

	.app {
		display: flex;
		align-items: center;
		gap: 12px;
		padding: 12px;
		background: var(--raised);
		border: 1px solid var(--border);
		border-radius: 10px;
	}

	.app.col {
		flex-direction: column;
		align-items: stretch;
		gap: 6px;
	}

	.who {
		display: flex;
		flex-direction: column;
		gap: 2px;
		flex: 1;
		min-width: 0;
	}

	.name {
		font-weight: 600;
	}

	.sub2 {
		font-size: 12px;
		color: var(--muted);
	}

	.ok {
		font-size: 12px;
		font-weight: 600;
		color: var(--running);
	}

	.copyrow {
		display: flex;
		gap: 8px;
		align-items: center;
		font-size: 12px;
		color: var(--text-2);
	}

	.copyrow > span {
		flex: 1;
	}

	.sans {
		font-family: Inter, system-ui, sans-serif;
	}

	.line {
		font-size: 13px;
	}

	.btns {
		display: flex;
		flex-wrap: wrap;
		gap: 8px;
	}

	.info {
		font-size: 12px;
		color: var(--muted);
		background: var(--raised);
		border: 1px solid var(--border);
		border-radius: 8px;
		padding: 10px 12px;
	}

	fieldset {
		border: 0;
		margin: 0;
		padding: 0;
		min-width: 0;
	}

	.two {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 14px;
	}

	.err {
		font-size: 12px;
		color: var(--danger);
	}

	.start {
		align-self: flex-start;
	}

	.snaps {
		display: flex;
		flex-direction: column;
		gap: 6px;
		max-height: 260px;
		overflow-y: auto;
	}

	.snap {
		display: flex;
		align-items: center;
		gap: 12px;
		padding: 8px 10px 8px 12px;
		background: var(--raised);
		border: 1px solid var(--border);
		border-radius: 8px;
		font-size: 13px;
	}

	.sname {
		flex: 1;
		font-size: 12px;
	}

	.small {
		font-size: 12px;
		white-space: nowrap;
	}

	.check {
		display: flex;
		align-items: center;
		gap: 10px;
		font-size: 13px;
		min-height: 32px;
	}

	.check input {
		width: 18px;
		height: 18px;
		accent-color: var(--running);
	}

	.seg {
		display: inline-flex;
		align-self: flex-start;
		border: 1px solid var(--border);
		border-radius: 8px;
		padding: 3px;
		gap: 3px;
		background: var(--ground);
	}

	.segbtn {
		height: 34px;
		padding: 0 14px;
		display: inline-flex;
		align-items: center;
		border-radius: 6px;
		font-size: 13px;
		font-weight: 500;
		color: var(--muted);
		cursor: pointer;
	}

	.segbtn.on {
		background: var(--hover);
		color: var(--text);
		font-weight: 600;
	}

	.segbtn:focus-within {
		outline: 2px solid var(--focus);
		outline-offset: 1px;
	}

	.segbtn input {
		position: absolute;
		opacity: 0;
		width: 1px;
		height: 1px;
	}
</style>
