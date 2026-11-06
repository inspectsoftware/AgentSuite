<script lang="ts">
	import { onMount, tick, untrack } from 'svelte';
	import { api, call, qs, toProblem, type Connectors, type Credential, type Delivery, type Secret, type Snapshot, type Webhook } from '../api';
	import { parseValue, readArray, readKey, setArray, setKey, tomlValue } from '../config';
	import Dialog from '../components/Dialog.svelte';
	import Icon from '../components/Icon.svelte';
	import Scopes, { scopeText } from '../components/Scopes.svelte';
	import type { Agent } from '../drawers/AgentDrawer.svelte';
	import { ago, agentColor, bytes, plural, repoName, stamp } from '../format';
	import { byKey, eventList, outcome } from '../hooks';
	import { suite, type Theme } from '../suite.svelte';
	import { term } from '../term.svelte';

	type DesktopStatus = { installed: boolean; connected: string[] };
	type CodeStatus = { installed: boolean; connected: boolean };
	type Engine = { model: string; idle: number; writes: number; forgets: number; session: number; snapshots: number; forgotten: number };
	/** [section, key, field] of each number the engine form edits. */
	const KEYS: [string, string, Exclude<keyof Engine, 'model'>][] = [
		['embedding', 'idle_unload_secs', 'idle'],
		['limits', 'writes_per_minute', 'writes'],
		['limits', 'forgets_per_session', 'forgets'],
		['maintenance', 'session_idle_minutes', 'session'],
		['maintenance', 'snapshot_keep_days', 'snapshots'],
		['maintenance', 'soft_delete_days', 'forgotten']
	];
	const DEFAULTS: Engine = { model: 'bge-small-en-v1.5', idle: 600, writes: 60, forgets: 5, session: 120, snapshots: 30, forgotten: 30 };

	let desktop = $state<DesktopStatus | null>(null);
	let code = $state<CodeStatus | null>(null);
	let busy = $state<string | null>(null);
	let autostart = $state<boolean | null>(null);

	let configText = $state<string | null>(null);
	let repoInput = $state('');
	let engine = $state<Engine>({ ...DEFAULTS });
	let saved = $state<Engine>({ ...DEFAULTS });
	let snapshots = $state<Snapshot[] | null>(null);

	let folders = $state<string[]>([]);
	let savedFolders = $state<string[]>([]);
	let folderInput = $state('');
	let folderProblem = $state<string | null>(null);

	let connectors = $state<Connectors | null>(null);
	let calendars = $state<string[]>([]);
	let savedCalendars = $state<string[]>([]);
	let repos = $state<string[]>([]);
	let savedRepos = $state<string[]>([]);
	let calInput = $state('');
	let repoInput2 = $state('');
	let connProblem = $state<string | null>(null);
	const connDirty = $derived(JSON.stringify([calendars, repos]) !== JSON.stringify([savedCalendars, savedRepos]));

	const REMOTE_BIND = '0.0.0.0:7879';
	let savedRemote = $state({ on: false, bind: REMOTE_BIND, names: '' });
	let remoteForm = $state({ on: false, bind: REMOTE_BIND, names: '' });
	const remoteDirty = $derived(remoteForm.on !== savedRemote.on || remoteForm.bind.trim() !== savedRemote.bind || remoteForm.names.trim() !== savedRemote.names);
	const remote = $derived(suite.status?.remote ?? null);
	/** The OS the app runs on, for wording (Start with Windows / macOS / Linux). */
	const os = navigator.userAgent.includes('Windows') ? 'Windows' : navigator.userAgent.includes('Mac') ? 'macOS' : 'Linux';

	let agents = $state<Agent[] | null>(null);
	let available = $state<string[]>([]);
	let creds = $state<Credential[]>([]);
	let scopesOf = $state<string | null>(null);
	let showRevoked = $state(false);
	let newKind = $state<'agent' | 'api_key' | null>(null);
	let credForm = $state({ agent: '', name: '', scopes: ['brain:read'] as string[], expires: '', rate: 120 });
	/** A credential just created: its secret is on screen until this dialog closes, then gone. */
	let created = $state<Credential | null>(null);

	let hooks = $state<Webhook[] | null>(null);
	/** The hook whose delivery history is open, and that history. */
	let hookOpen = $state<string | null>(null);
	let deliveries = $state<Delivery[] | null>(null);
	/** The new-webhook form, and a hook just made: its secret is on screen until that dialog closes. */
	let hookForm = $state<{ key: string; url: string; events: string; project: string } | null>(null);
	let hookMade = $state<Webhook | null>(null);
	const QUICK_EVENTS = ['*', 'task.created', 'task.changed', 'memory.created', 'decision.made', 'approval.requested', 'file.written', 'env.created', 'plugin.loaded'];

	let secrets = $state<{ secrets: Secret[]; service: string } | null>(null);
	/** The secret being set (its name), and the value typed: never shown, cleared when the dialog closes. */
	let secretFor = $state<string | null>(null);
	let secretValue = $state('');
	let secretNew = $state('');

	const on = $derived(suite.online === true);
	const savedRepo = $derived(configText ? String(parseValue(readKey(configText, 'sync', 'repo')) ?? '') : '');
	const addr = $derived(suite.status?.addr || String((configText && parseValue(readKey(configText, 'server', 'bind'))) || '127.0.0.1:7878'));
	const dirty = $derived(JSON.stringify(engine) !== JSON.stringify(saved));
	const valid = $derived(
		KEYS.every(([, , f]) => Number.isInteger(engine[f]) && engine[f] >= 0) && engine.writes >= 1 && engine.session >= 1 && engine.snapshots >= 1 && engine.forgotten >= 1
	);
	const foldersDirty = $derived(JSON.stringify(folders) !== JSON.stringify(savedFolders));
	const shownCreds = $derived(showRevoked ? creds : creds.filter((c) => c.status === 'active'));
	const hookGroups = $derived(byKey(hooks ?? [], creds));
	const apiKeys = $derived(creds.filter((c) => c.kind === 'api_key' && c.status === 'active'));
	const MODELS = ['bge-small-en-v1.5', 'hash', 'none'];
	/** One daemon operation at a time: a restore must not race a restart. */
	const locked = $derived(suite.starting || suite.stopping || term.running || ['engine', 'folders', 'connectors', 'remote'].includes(busy ?? ''));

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
			const next: Engine = { ...DEFAULTS, model: String(parseValue(readKey(r.text, 'embedding', 'model')) ?? DEFAULTS.model) };
			for (const [section, key, f] of KEYS) next[f] = num(section, key, DEFAULTS[f]);
			saved = next;
			engine = { ...saved };
			savedFolders = readArray(r.text, 'watcher', 'folders') ?? [];
			folders = [...savedFolders];
			savedCalendars = readArray(r.text, 'connectors', 'calendars') ?? [];
			calendars = [...savedCalendars];
			savedRepos = readArray(r.text, 'connectors', 'git_repos') ?? [];
			repos = [...savedRepos];
			savedRemote = {
				on: readKey(r.text, 'remote', 'enabled') === 'true',
				bind: String(parseValue(readKey(r.text, 'remote', 'bind')) ?? REMOTE_BIND),
				names: (readArray(r.text, 'remote', 'hostnames') ?? []).join(', ')
			};
			remoteForm = { ...savedRemote };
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

	async function loadAccess() {
		try {
			const [a, c] = await Promise.all([api<{ agents: Agent[]; scopes_available: string[] }>('GET', '/api/agents'), api<{ credentials: Credential[] }>('GET', '/api/credentials')]);
			agents = a.agents;
			available = a.scopes_available ?? [];
			creds = c.credentials;
		} catch {
			agents = null;
		}
	}

	async function loadConnectors() {
		try {
			connectors = await api<Connectors>('GET', '/api/connectors');
		} catch {
			connectors = null;
		}
	}

	onMount(() => {
		checkApps();
	});

	$effect(() => {
		if (suite.online) untrack(() => (loadConfig(), loadSnapshots(), loadAccess(), loadHooks(), loadSecrets(), loadConnectors()));
	});

	// The palette opened a section: scroll to it.
	$effect(() => {
		const at = suite.settingsAt;
		if (!at) return;
		suite.settingsAt = null;
		tick().then(() => {
			const h = document.getElementById(at);
			const view = h?.closest<HTMLElement>('.view');
			if (!h || !view) return;
			view.scrollTop += h.getBoundingClientRect().top - view.getBoundingClientRect().top - 4;
			h.closest('section')?.querySelector<HTMLElement>('input, select, button')?.focus({ preventScroll: true });
		});
	});

	$effect(() =>
		suite.onEventAny((e) => {
			if (e.type === 'session' || (e.type === 'event' && /^(scopes|approval|credential)\./.test(e.event))) loadAccess();
			// A new env may ask for secrets; an approved env_secrets request makes it matter.
			if (e.type === 'event' && /^(env|approval)\./.test(e.event)) loadSecrets();
		})
	);

	function startCredential(kind: 'agent' | 'api_key') {
		credForm = { agent: agents?.[0]?.id ?? '', name: '', scopes: ['brain:read'], expires: '', rate: 120 };
		newKind = kind;
	}

	async function createCredential() {
		if (!newKind) return;
		const f = credForm;
		const body: Record<string, unknown> = { kind: newKind };
		if (newKind === 'agent') {
			body.agent = f.agent.trim();
			if (f.name.trim()) body.name = f.name.trim();
		} else {
			body.name = f.name.trim();
			body.scopes = f.scopes;
		}
		// The end of the chosen day, local time.
		if (f.expires) body.expires_at = new Date(`${f.expires}T23:59:59`).toISOString();
		if (f.rate > 0) body.rate_limit_per_min = Math.trunc(f.rate);
		busy = 'cred';
		try {
			created = await api<Credential>('POST', '/api/credentials', body);
			newKind = null;
			loadAccess();
		} catch (e) {
			suite.fail(e);
		} finally {
			busy = null;
		}
	}

	async function revoke(c: Credential) {
		const a = await suite.confirm({
			title: `Revoke ${c.name}?`,
			body: `Requests with this ${c.kind === 'api_key' ? 'API key' : 'agent token'} are refused at once. This cannot be undone; create a new one instead.`,
			confirm: 'Revoke',
			danger: true
		});
		if (!a) return;
		try {
			await api('POST', `/api/credentials/${c.id}/revoke`);
			suite.toast(`Revoked ${c.name}`);
		} catch (e) {
			suite.fail(e);
		}
		loadAccess();
	}

	async function loadHooks() {
		try {
			hooks = (await api<{ webhooks: Webhook[] }>('GET', '/api/webhooks?limit=100')).webhooks;
		} catch {
			hooks = null;
		}
		if (hookOpen) loadDeliveries(hookOpen);
	}

	async function loadDeliveries(id: string) {
		try {
			const d = (await api<{ deliveries: Delivery[] }>('GET', `/api/webhooks/${id}/deliveries?limit=50`)).deliveries;
			if (hookOpen === id) deliveries = d;
		} catch (e) {
			suite.fail(e);
		}
	}

	function toggleHook(h: Webhook) {
		hookOpen = hookOpen === h.id ? null : h.id;
		deliveries = null;
		if (hookOpen) loadDeliveries(h.id);
	}

	async function deleteHook(h: Webhook) {
		const pending = h.pending ? `; ${plural(h.pending, 'pending delivery is', 'pending deliveries are')} dropped` : '';
		const a = await suite.confirm({ title: `Delete webhook ${h.id}?`, body: `${h.url} stops receiving ${h.agent}'s events${pending}.`, confirm: 'Delete', danger: true });
		if (!a) return;
		try {
			await api('DELETE', `/api/webhooks/${h.id}`);
			suite.toast(`Deleted webhook ${h.id}`);
		} catch (e) {
			suite.fail(e);
		}
		if (hookOpen === h.id) hookOpen = null;
		loadHooks();
	}

	function startHook(key: string) {
		hookForm = { key, url: '', events: 'task.created', project: '' };
	}

	async function createHook() {
		if (!hookForm) return;
		const f = hookForm;
		busy = 'hook';
		try {
			const body: Record<string, unknown> = { key: f.key, url: f.url.trim(), events: eventList(f.events) };
			if (f.project.trim()) body.project = f.project.trim();
			hookMade = await api<Webhook>('POST', '/api/webhooks', body);
			hookForm = null;
			loadHooks();
		} catch (e) {
			suite.fail(e);
		} finally {
			busy = null;
		}
	}

	/** Sends a delivery again now (one more try); the history shows how it went. */
	async function retry(h: string, d: Delivery) {
		try {
			await api('POST', `/api/webhooks/${h}/deliveries/${d.id}/retry`);
			suite.toast(`Sending ${d.id} again`);
		} catch (e) {
			suite.fail(e);
		}
		if (hookOpen === h) loadDeliveries(h);
		// The try takes a moment (a refused connection about 2 s on Windows).
		for (const ms of [1500, 5000]) setTimeout(loadHooks, ms);
	}

	async function loadSecrets() {
		try {
			secrets = await api<{ secrets: Secret[]; service: string }>('GET', '/api/secrets');
		} catch {
			secrets = null;
		}
	}

	function openSecret(name: string) {
		secretValue = '';
		secretFor = name.trim();
	}

	async function saveSecret() {
		if (!secretFor || !secretValue) return;
		const name = secretFor;
		busy = 'secret';
		try {
			await api('PUT', `/api/secrets/${encodeURIComponent(name)}`, { value: secretValue });
			suite.toast(`Saved ${name} in the OS keychain`);
			secretFor = null;
			secretNew = '';
		} catch (e) {
			suite.fail(e);
		} finally {
			secretValue = '';
			busy = null;
			loadSecrets();
		}
	}

	async function clearSecret(s: Secret) {
		const users = s.envs.length ? ` ${s.envs.join(', ')} ${s.envs.length === 1 ? 'needs it: its' : 'need it: their'} jobs fail until it is set again.` : '';
		const a = await suite.confirm({ title: `Clear ${s.name}?`, body: `Removes its value from the OS keychain.${users}`, confirm: 'Clear', danger: true });
		if (!a) return;
		try {
			await api('DELETE', `/api/secrets/${encodeURIComponent(s.name)}`);
			suite.toast(`Cleared ${s.name}`);
		} catch (e) {
			suite.fail(e);
		}
		loadSecrets();
	}

	async function addFolder(path: string) {
		folderProblem = null;
		try {
			const p = await call<string>('check_folder', { path });
			if (!folders.some((f) => f.toLowerCase() === p.toLowerCase())) folders = [...folders, p];
			folderInput = '';
		} catch (e) {
			const p = toProblem(e);
			folderProblem = p.fix ? `${p.message}. ${p.fix}` : p.message;
		}
	}

	async function browse() {
		try {
			const p = await call<string | null>('pick_folder');
			if (p) await addFolder(p);
		} catch (e) {
			suite.fail(e);
		}
	}

	function addCalendar(raw: string) {
		const v = raw.trim();
		const url = /^(https?|webcal):\/\/\S+$/i.test(v);
		const file = /^([a-zA-Z]:[\\/]|\/)/.test(v);
		if (!url && !file) {
			connProblem = 'Paste an https:// or webcal:// calendar address, or the full path of an .ics file.';
			return;
		}
		connProblem = null;
		if (!calendars.includes(v)) calendars = [...calendars, v];
		calInput = '';
	}

	async function addRepo(path: string) {
		connProblem = null;
		try {
			const p = await call<string>('check_folder', { path });
			if (!repos.some((r) => r.toLowerCase() === p.toLowerCase())) repos = [...repos, p];
			repoInput2 = '';
		} catch (e) {
			const p = toProblem(e);
			connProblem = p.fix ? `${p.message}. ${p.fix}` : p.message;
		}
	}

	async function browseRepo() {
		try {
			const p = await call<string | null>('pick_folder');
			if (p) await addRepo(p);
		} catch (e) {
			suite.fail(e);
		}
	}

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

	/** Writes what changed into config.toml (read fresh, so other edits survive), then restarts the daemon. */
	async function saveConfig(what: 'engine' | 'folders' | 'connectors' | 'remote', change: (text: string) => string) {
		const n = suite.sessions.length;
		if (n) {
			const a = await suite.confirm({
				title: 'Restart the daemon?',
				body: `${plural(n, 'agent is', 'agents are')} connected. They lose Atoma until their apps restart.`,
				confirm: 'Save and restart'
			});
			if (!a) return;
		}
		busy = what;
		try {
			const text = change((await api<{ text: string }>('GET', '/api/config')).text);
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

	const saveEngine = () =>
		saveConfig('engine', (text) => {
			if (engine.model !== saved.model) text = setKey(text, 'embedding', 'model', tomlValue(engine.model));
			for (const [section, key, f] of KEYS) if (engine[f] !== saved[f]) text = setKey(text, section, key, tomlValue(engine[f]));
			return text;
		});

	const saveFolders = () => saveConfig('folders', (text) => setArray(text, 'watcher', 'folders', folders));

	const saveConnectors = async () => {
		await saveConfig('connectors', (text) => setArray(setArray(text, 'connectors', 'calendars', calendars), 'connectors', 'git_repos', repos));
		loadConnectors();
	};

	async function saveRemote() {
		if (remoteForm.on && !savedRemote.on) {
			const a = await suite.confirm({
				title: 'Let other computers connect?',
				body: `Atoma will also listen on ${remoteForm.bind.trim() || REMOTE_BIND}, over TLS only. Programs elsewhere need an agent token or API key from Agents and keys, and get exactly its scopes; daemon.token and this app's own API never leave this computer. Your firewall may ask you to allow atomad.`,
				confirm: 'Turn on'
			});
			if (!a) return;
		}
		const names = remoteForm.names.split(/[\s,]+/).filter(Boolean);
		await saveConfig('remote', (text) => {
			text = setKey(text, 'remote', 'enabled', remoteForm.on ? 'true' : 'false');
			text = setKey(text, 'remote', 'bind', tomlValue(remoteForm.bind.trim() || REMOTE_BIND));
			return setArray(text, 'remote', 'hostnames', names);
		});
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
			suite.toast(enabled ? `The daemon now starts when you sign in to ${os}.` : `The daemon no longer starts with ${os}.`);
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
		['system', `Match ${os}`]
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
						{#if !code}Checking…{:else if !code.installed}Claude Code (claude) is not on PATH{:else}claude mcp add --scope user atoma{/if}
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
				<input class="input mono" type="url" bind:value={repoInput} placeholder="https://github.com/YOU/Atoma-brain" spellcheck="false" />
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
				<button type="button" class="btn raised-btn" disabled={locked} onclick={() => suite.exportBrain()}>Export…</button>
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
				<label class="field">Close idle sessions after (min) <input class="input" type="number" min="1" step="1" bind:value={engine.session} /></label>
				<label class="field">Keep snapshots (days) <input class="input" type="number" min="1" step="1" bind:value={engine.snapshots} /></label>
				<label class="field">Purge forgotten items after (days) <input class="input" type="number" min="1" step="1" bind:value={engine.forgotten} /></label>
			</fieldset>
			{#if !valid}<div class="err">Use whole numbers. Writes per minute, idle minutes and the day counts must be at least 1.</div>{/if}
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
				Start the daemon when I sign in to {os}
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
			<div class="muted line">Shortcuts: Ctrl+K search and commands · Ctrl+1–9, Ctrl+0 views · Ctrl+` terminal · Esc closes a drawer · ↑↓ in lists and the terminal history.</div>
		</section>

		<section aria-labelledby="h-watch" class="panel sec">
			<h2 id="h-watch">Watched folders</h2>
			<div class="muted line">The project workspaces are always watched. New and changed files in these folders show up in agents' briefings and the Inbox.</div>
			<ul class="folders">
				{#each folders as f (f)}
					<li class="snap">
						<span class="mono ellipsis sname" title={f}>{f}</span>
						{#if !savedFolders.includes(f)}<span class="small new">not saved</span>{/if}
						<button type="button" class="btn sm outline" aria-label="Stop watching {f}" onclick={() => (folders = folders.filter((x) => x !== f))}>Remove</button>
					</li>
				{:else}
					<li class="muted line">{configText === null ? (on ? 'Loading config.toml…' : 'Start the daemon to change these settings.') : 'No extra folders. Downloads is a good first one.'}</li>
				{/each}
			</ul>
			<form
				class="addrow"
				onsubmit={(e) => {
					e.preventDefault();
					if (folderInput.trim()) addFolder(folderInput);
				}}
			>
				<label class="sr-only" for="folder-add">Folder to watch</label>
				<input id="folder-add" class="input mono" bind:value={folderInput} placeholder="C:\Users\you\Downloads" spellcheck="false" disabled={configText === null} />
				<button type="submit" class="btn md outline" disabled={!folderInput.trim() || configText === null}>Add</button>
				<button type="button" class="btn md outline" disabled={configText === null} onclick={browse}><Icon name="folder" size={14} />Browse…</button>
			</form>
			{#if folderProblem}<div class="err">{folderProblem}</div>{/if}
			<button type="button" class="btn primary start" disabled={!on || !foldersDirty || locked} onclick={saveFolders}>
				{#if busy === 'folders'}<span class="spin"></span>{/if}Save and restart daemon
			</button>
		</section>

		<section aria-labelledby="h-connectors" class="panel sec">
			<h2 id="h-connectors">Connectors</h2>
			<div class="muted line">
				Agents reach this computer through connectors. Each is a scope you grant per agent (in Agents and keys, or when you approve its request), and every terminal command
				asks you first, each time. What they read reaches agents marked as untrusted.
			</div>
			{#if connectors}
				<ul class="folders">
					{#each connectors.connectors as c (c.name)}
						<li class="snap">
							<span class="cname">{c.name}</span>
							<span class="small ellipsis" class:muted={c.ready} class:new={!c.ready} title={c.detail}>{c.ready ? c.detail : `not set up: ${c.detail}`}</span>
							<span class="small muted ellipsis" title={c.agents.join(', ')}>{c.agents.length ? c.agents.join(', ') : 'no agent'}</span>
						</li>
					{/each}
				</ul>
			{:else}
				<div class="muted line">{on ? 'Loading connectors…' : 'Start the daemon to set up connectors.'}</div>
			{/if}
			<h3 class="label-caps">Calendars (ICS files and feeds)</h3>
			<ul class="folders">
				{#each calendars as c (c)}
					<li class="snap">
						<span class="mono ellipsis sname" title={c}>{c}</span>
						{#if !savedCalendars.includes(c)}<span class="small new">not saved</span>{/if}
						<button type="button" class="btn sm outline" aria-label="Remove calendar {c}" onclick={() => (calendars = calendars.filter((x) => x !== c))}>Remove</button>
					</li>
				{:else}
					<li class="muted line">No calendars. A calendar app's "secret address in iCal format" or an exported .ics file works.</li>
				{/each}
			</ul>
			<form
				class="addrow"
				onsubmit={(e) => {
					e.preventDefault();
					if (calInput.trim()) addCalendar(calInput);
				}}
			>
				<label class="sr-only" for="cal-add">Calendar address or .ics file</label>
				<input id="cal-add" class="input mono" bind:value={calInput} placeholder="https://calendar.example.com/basic.ics" spellcheck="false" disabled={configText === null} />
				<button type="submit" class="btn md outline" disabled={!calInput.trim() || configText === null}>Add</button>
			</form>
			<h3 class="label-caps">Git repositories (read-only)</h3>
			<ul class="folders">
				{#each repos as r (r)}
					<li class="snap">
						<span class="mono ellipsis sname" title={r}>{r}</span>
						{#if !savedRepos.includes(r)}<span class="small new">not saved</span>{/if}
						<button type="button" class="btn sm outline" aria-label="Remove repository {r}" onclick={() => (repos = repos.filter((x) => x !== r))}>Remove</button>
					</li>
				{:else}
					<li class="muted line">No repositories. Agents see status, log, diffs and commits of the ones you add.</li>
				{/each}
			</ul>
			<form
				class="addrow"
				onsubmit={(e) => {
					e.preventDefault();
					if (repoInput2.trim()) addRepo(repoInput2);
				}}
			>
				<label class="sr-only" for="repo-add">Repository folder</label>
				<input id="repo-add" class="input mono" bind:value={repoInput2} placeholder="C:\code\webapp" spellcheck="false" disabled={configText === null} />
				<button type="submit" class="btn md outline" disabled={!repoInput2.trim() || configText === null}>Add</button>
				<button type="button" class="btn md outline" disabled={configText === null} onclick={browseRepo}><Icon name="folder" size={14} />Browse…</button>
			</form>
			{#if connProblem}<div class="err">{connProblem}</div>{/if}
			{#if connectors?.profiles.length}
				<div class="muted line small">Browser profiles found (read from copies, never changed): {connectors.profiles.map((p) => `${p.browser} (${p.profile})`).join(', ')}.</div>
			{/if}
			<button type="button" class="btn primary start" disabled={!on || !connDirty || locked} onclick={saveConnectors}>
				{#if busy === 'connectors'}<span class="spin"></span>{/if}Save and restart daemon
			</button>
		</section>

		<section aria-labelledby="h-remote" class="panel sec">
			<h2 id="h-remote">Remote access</h2>
			<div class="muted line">
				Lets programs on other computers use this brain over TLS, with an agent token or API key from Agents and keys (and only its scopes). daemon.token and this app's API
				stay on this computer.
			</div>
			<label class="check">
				<input type="checkbox" bind:checked={remoteForm.on} disabled={configText === null} />
				Let other computers connect
			</label>
			<label class="field">Listen on <input class="input mono" bind:value={remoteForm.bind} placeholder={REMOTE_BIND} spellcheck="false" disabled={configText === null || !remoteForm.on} /></label>
			<label class="field"
				>Names (optional) <input class="input mono" bind:value={remoteForm.names} placeholder="this computer's name and addresses" spellcheck="false" disabled={configText === null || !remoteForm.on} /></label
			>
			{#if remote?.enabled && remote.error}
				<div class="err">Remote access is off: {remote.error}</div>
			{:else if remote?.enabled && remote.urls}
				<div class="line small">Clients connect to <span class="mono">{remote.urls[0]}</span>{remote.urls.length > 1 ? ` (or ${remote.urls.slice(1, 3).join(', ')})` : ''}.</div>
				<div class="line small">
					{remote.self_signed ? 'Self-signed certificate' : 'Certificate'}: <span class="mono">{remote.cert_file}</span>. Fingerprint (SHA-256), for clients to pin:
				</div>
				<div class="addrow">
					<span class="mono small ellipsis" title={remote.fingerprint}>{remote.fingerprint}</span>
					<button type="button" class="btn sm outline" onclick={() => copy(remote.fingerprint ?? '', 'fingerprint')}>Copy</button>
				</div>
			{/if}
			<button type="button" class="btn primary start" disabled={!on || !remoteDirty || locked} onclick={saveRemote}>
				{#if busy === 'remote'}<span class="spin"></span>{/if}Save and restart daemon
			</button>
		</section>

		<section aria-labelledby="h-keys" class="panel sec wide">
			<div class="shead">
				<h2 id="h-keys">Agents and keys</h2>
				<button type="button" class="btn md outline" disabled={!on} onclick={() => startCredential('agent')}><Icon name="plus" size={14} />Agent token</button>
				<button type="button" class="btn md outline" disabled={!on} onclick={() => startCredential('api_key')}><Icon name="plus" size={14} />API key</button>
			</div>
			<div class="muted line">New agents may read and write the brain. Other scopes are granted here or when you approve an agent's request; changes apply at the agent's next call.</div>
			{#if agents === null}
				<div class="muted line">{on ? 'Loading agents…' : 'Start the daemon to manage agents and keys.'}</div>
			{:else}
				<table class="tbl">
					<thead><tr><th>Agent</th><th>Last seen</th><th>Scopes</th><th class="num">Sessions</th><th class="num">Keys</th><th><span class="sr-only">Actions</span></th></tr></thead>
					<tbody>
						{#each agents as a (a.id)}
							<tr>
								<td>
									<button type="button" class="link nm" style:color={agentColor(a.id)} onclick={() => suite.openDrawer({ kind: 'agent', id: a.id, label: a.name })}>{a.name}</button>
									<div class="faint small ellipsis">{a.models.join(', ') || a.model || ''}</div>
								</td>
								<td class="small">{ago(a.last_seen_at, suite.now)}</td>
								<td><span class="chips">{#each a.scopes as s (s)}<span class="sc mono" title={scopeText(s)}>{s}</span>{:else}<span class="faint small">none</span>{/each}</span></td>
								<td class="num small">{a.sessions_open ? `${a.sessions_open} open · ` : ''}{a.sessions_total}</td>
								<td class="num small">{a.credentials}</td>
								<td class="end"><button type="button" class="btn sm outline" aria-expanded={scopesOf === a.id} onclick={() => (scopesOf = scopesOf === a.id ? null : a.id)}>Scopes</button></td>
							</tr>
							{#if scopesOf === a.id}
								<tr class="sub">
									<td colspan="6"><Scopes agent={a.id} scopes={a.scopes} {available} onchange={(s) => (a.scopes = s)} /></td>
								</tr>
							{/if}
						{:else}
							<tr><td colspan="6" class="muted">No agent has connected yet.</td></tr>
						{/each}
					</tbody>
				</table>

				<div class="shead">
					<h3>Tokens and API keys</h3>
					<label class="check small"><input type="checkbox" bind:checked={showRevoked} />Show revoked and expired</label>
				</div>
				<table class="tbl">
					<thead><tr><th>Name</th><th>For</th><th>Scopes</th><th>Limit</th><th>Expires</th><th>Last used</th><th><span class="sr-only">Actions</span></th></tr></thead>
					<tbody>
						{#each shownCreds as c (c.id)}
							<tr class:off={c.status !== 'active'}>
								<td><span class="nm">{c.name}</span><div class="faint small mono">{c.prefix}… · {c.kind === 'api_key' ? 'API key' : 'agent token'}</div></td>
								<td class="small">{c.agent}</td>
								<td><span class="chips">{#each c.scopes as s (s)}<span class="sc mono">{s}</span>{/each}</span></td>
								<td class="small">{c.rate_limit_per_min ? `${c.rate_limit_per_min}/min` : '—'}</td>
								<td class="small">{c.expires_at ? stamp(c.expires_at) : 'never'}</td>
								<td class="small">{c.last_used_at ? ago(c.last_used_at, suite.now) : 'never'}</td>
								<td class="end">
									{#if c.status === 'active'}<button type="button" class="btn sm danger-text" onclick={() => revoke(c)}>Revoke</button>{:else}<span class="small faint">{c.status}</span>{/if}
								</td>
							</tr>
						{:else}
							<tr><td colspan="7" class="muted">No tokens or keys. Local apps connect with the daemon's own token; make one for a remote agent or a script.</td></tr>
						{/each}
					</tbody>
				</table>
			{/if}
		</section>

		<section aria-labelledby="h-hooks" class="panel sec wide">
			<div class="shead">
				<h2 id="h-hooks">Webhooks</h2>
				<button type="button" class="btn sm outline" disabled={!on} onclick={loadHooks}>Refresh</button>
				<button type="button" class="btn sm outline" disabled={!on || !apiKeys.length} onclick={() => startHook(apiKeys[0].agent)}><Icon name="plus" size={14} />Webhook</button>
			</div>
			<div class="muted line">
				Each API key's hooks get the brain's events at a URL, signed (X-Atoma-Signature: sha256=HMAC of the body) with a secret only the key's program holds; programs also
				register them with POST /v1/webhooks. A failed delivery is tried again after 1, 3, 9, 27, 81 and 243 minutes and 6 hours, then given up; Retry sends it once more now.
			</div>
			{#if hooks === null}
				<div class="muted line">{on ? 'Loading webhooks…' : 'Start the daemon to see webhooks.'}</div>
			{:else}
				{#each hookGroups as g (g.agent)}
					<div class="keyhead">
						<h3 class="nm">{g.key?.name ?? g.agent}</h3>
						<span class="faint small mono">{g.agent}{g.key ? ` · API key ${g.key.prefix}…` : ' · its key was revoked: these hooks get nothing'}</span>
						{#if g.key}<button type="button" class="btn sm outline" onclick={() => startHook(g.agent)}><Icon name="plus" size={14} />Add webhook</button>{/if}
					</div>
					<table class="tbl">
						<thead><tr><th>Webhook</th><th>Events</th><th>Deliveries</th><th>Last try</th><th><span class="sr-only">Actions</span></th></tr></thead>
						<tbody>
							{#each g.hooks as h (h.id)}
								<tr>
									<td>
										<span class="nm mono">{h.id}</span>
										<div class="faint small mono ellipsis why" title={h.url}>{h.url}</div>
									</td>
									<td><span class="chips">{#each h.events as e (e)}<span class="sc mono">{e === '*' ? 'every event' : e}</span>{/each}{#if h.project}<span class="sc mono">in {h.project}</span>{/if}</span></td>
									<td class="small">
										{h.delivered} delivered{#if h.failed}, <span class="bad">{h.failed} failed</span>{/if}{#if h.pending}, {h.pending} pending{/if}
									</td>
									<td class="small">
										{#if h.last}
											<div class="ellipsis why" title={`${outcome(h.last)} (${stamp(h.last.at)})`}>{ago(h.last.at, suite.now)} · {outcome(h.last)}</div>
										{:else}
											<span class="faint">none yet</span>
										{/if}
									</td>
									<td class="end">
										<button type="button" class="btn sm outline" aria-expanded={hookOpen === h.id} onclick={() => toggleHook(h)}>History</button>
										<button type="button" class="btn sm danger-text" onclick={() => deleteHook(h)}>Delete</button>
									</td>
								</tr>
								{#if hookOpen === h.id}
									<tr class="sub">
										<td colspan="5">
											{#if deliveries === null}
												<span class="muted small">Loading deliveries…</span>
											{:else}
												<table class="tbl">
													<thead><tr><th>Delivery</th><th>Event</th><th>State</th><th class="num">Tries</th><th>Last answer</th><th>When</th><th><span class="sr-only">Actions</span></th></tr></thead>
													<tbody>
														{#each deliveries as d (d.id)}
															<tr>
																<td class="mono small">{d.id}</td>
																<td class="small nowrap"><span class="mono">{d.event}</span> {d.type}</td>
																<td class="small" class:bad={d.state === 'failed'}>{d.state}</td>
																<td class="num small">{d.attempts}</td>
																<td class="small"><div class="ellipsis why" title={d.attempts ? outcome(d) : ''}>{d.attempts ? outcome(d) : '—'}</div></td>
																<td class="small nowrap" title={stamp(d.created_at)}>
																	{d.state === 'pending' && d.next_attempt_at ? `next ${stamp(d.next_attempt_at)}` : ago(d.last_attempt_at ?? d.created_at, suite.now)}
																</td>
																<td class="end">
																	{#if d.state !== 'pending'}
																		<button type="button" class="btn sm outline" title="One more try, now" onclick={() => retry(h.id, d)}>{d.state === 'failed' ? 'Retry' : 'Resend'}</button>
																	{/if}
																</td>
															</tr>
														{:else}
															<tr><td colspan="7" class="muted small">No deliveries yet (finished ones are kept 7 days).</td></tr>
														{/each}
													</tbody>
												</table>
											{/if}
										</td>
									</tr>
								{/if}
							{:else}
								<tr><td colspan="5" class="muted small">No webhooks for this key.</td></tr>
							{/each}
						</tbody>
					</table>
				{:else}
					<div class="muted line">No API keys yet. Make one in Agents and keys above, then add its webhooks here.</div>
				{/each}
			{/if}
		</section>

		<section aria-labelledby="h-secrets" class="panel sec">
			<h2 id="h-secrets">Secrets</h2>
			<div class="muted line">
				Values environments ask for (env_create "secrets"), kept in this computer's OS keychain{secrets?.service ? ` (service ${secrets.service})` : ''}. Atoma never shows
				them; an env gets one only after you approve its request, as an environment variable redacted from job output, logs and replies.
			</div>
			<ul class="folders">
				{#each secrets?.secrets ?? [] as x (x.name)}
					<li class="snap">
						<span class="mono sname ellipsis" title={x.envs.length ? `Asked for by ${x.envs.join(', ')}` : ''}>{x.name}</span>
						<span class="small faint ellipsis">{x.envs.join(', ')}</span>
						<span class="small" class:new={!x.set} class:ok={x.set}>{x.set ? 'set' : 'not set'}</span>
						<button type="button" class="btn sm outline" onclick={() => openSecret(x.name)}>{x.set ? 'Replace…' : 'Set…'}</button>
						{#if x.set}<button type="button" class="btn sm danger-text" onclick={() => clearSecret(x)}>Clear</button>{/if}
					</li>
				{:else}
					<li class="muted line">{secrets ? 'No environment asks for a secret yet.' : on ? 'Loading secrets…' : 'Start the daemon to manage secrets.'}</li>
				{/each}
			</ul>
			<form
				class="addrow"
				onsubmit={(e) => {
					e.preventDefault();
					if (secretNew.trim()) openSecret(secretNew);
				}}
			>
				<label class="sr-only" for="secret-add">Secret name</label>
				<input id="secret-add" class="input mono" bind:value={secretNew} placeholder="OPENAI_API_KEY" spellcheck="false" autocomplete="off" disabled={!secrets} />
				<button type="submit" class="btn md outline" disabled={!secretNew.trim() || !secrets}>Set…</button>
			</form>
		</section>
	</div>
</div>

<Dialog open={newKind !== null} title={newKind === 'api_key' ? 'New API key' : 'New agent token'} wide onclose={() => (newKind = null)}>
	<form
		id="new-cred"
		class="form"
		onsubmit={(e) => {
			e.preventDefault();
			createCredential();
		}}
	>
		{#if newKind === 'agent'}
			<p class="muted line">An agent token lets one agent connect over HTTP (/mcp or /v1) as itself, with that agent's scopes.</p>
			<label class="field">Agent <input class="input" bind:value={credForm.agent} list="cred-agents" required placeholder="claude-code" /></label>
			<datalist id="cred-agents">{#each agents ?? [] as a (a.id)}<option value={a.id}></option>{/each}</datalist>
			<label class="field">Name (optional) <input class="input" bind:value={credForm.name} placeholder="laptop" /></label>
		{:else}
			<p class="muted line">An API key acts as agent key-&lt;name&gt; with exactly the scopes picked here, for scripts and other apps (/v1 and /mcp).</p>
			<label class="field">Name <input class="input" bind:value={credForm.name} required placeholder="release-notes" /></label>
			<fieldset class="scopepick">
				<legend class="field">Scopes</legend>
				{#each [...new Set(['brain:read', 'brain:write', ...available])] as s (s)}
					<label class="check small">
						<input
							type="checkbox"
							checked={credForm.scopes.includes(s)}
							onchange={(e) => (credForm.scopes = e.currentTarget.checked ? [...credForm.scopes, s] : credForm.scopes.filter((x) => x !== s))}
						/>
						<span class="mono">{s}</span><span class="muted">{scopeText(s)}</span>
					</label>
				{/each}
			</fieldset>
		{/if}
		<div class="two">
			<label class="field">Expires (optional) <input class="input" type="date" bind:value={credForm.expires} /></label>
			<label class="field">Requests per minute (0: no limit) <input class="input" type="number" min="0" step="1" bind:value={credForm.rate} /></label>
		</div>
	</form>
	{#snippet actions()}
		<button type="button" class="btn md outline" onclick={() => (newKind = null)}>Cancel</button>
		<button
			type="submit"
			form="new-cred"
			class="btn md primary"
			disabled={busy === 'cred' || (newKind === 'agent' ? !credForm.agent.trim() : !credForm.name.trim() || !credForm.scopes.length)}>Create</button
		>
	{/snippet}
</Dialog>

<Dialog open={created !== null} title="Copy it now: it is shown only once" onclose={() => (created = null)}>
	{#if created}
		<p class="muted line">{created.note ?? `The ${created.kind === 'api_key' ? 'API key' : 'agent token'} ${created.name} for ${created.agent}. Atoma keeps only its hash.`}</p>
		<div class="secret mono" aria-label="Secret">{created.secret}</div>
	{/if}
	{#snippet actions()}
		<button type="button" class="btn md outline" onclick={() => created?.secret && copy(created.secret, 'secret')}><Icon name="copy" size={14} />Copy</button>
		<button type="button" class="btn md primary" onclick={() => (created = null)}>Done</button>
	{/snippet}
</Dialog>

<Dialog open={hookForm !== null} title="New webhook" wide onclose={() => (hookForm = null)}>
	{#if hookForm}
		<form
			id="new-hook"
			class="form"
			onsubmit={(e) => {
				e.preventDefault();
				createHook();
			}}
		>
			<p class="muted line">Events reach the URL as the key's program would get them: only while the key holds brain:read, never the daemon itself.</p>
			<label class="field"
				>API key
				<select class="input" bind:value={hookForm.key}>
					{#each apiKeys as k (k.id)}<option value={k.agent}>{k.name} ({k.agent})</option>{/each}
				</select>
			</label>
			<label class="field">URL (https, or http to this computer or a private network) <input class="input mono" type="url" bind:value={hookForm.url} required placeholder="https://example.com/atoma" spellcheck="false" /></label>
			<label class="field">Events (comma-separated; * for every event) <input class="input mono" bind:value={hookForm.events} required spellcheck="false" /></label>
			<div class="quick" role="group" aria-label="Common events">
				{#each QUICK_EVENTS as ev (ev)}
					<button
						type="button"
						class="chip"
						aria-pressed={eventList(hookForm.events).includes(ev)}
						onclick={() => {
							if (!hookForm) return;
							const now = eventList(hookForm.events);
							hookForm.events = (now.includes(ev) ? now.filter((x) => x !== ev) : ev === '*' ? ['*'] : [...now.filter((x) => x !== '*'), ev]).join(', ');
						}}>{ev === '*' ? 'every event' : ev}</button
					>
				{/each}
			</div>
			<label class="field">Only events of this project (optional) <input class="input" bind:value={hookForm.project} placeholder="webapp" /></label>
		</form>
	{/if}
	{#snippet actions()}
		<button type="button" class="btn md outline" onclick={() => (hookForm = null)}>Cancel</button>
		<button type="submit" form="new-hook" class="btn md primary" disabled={busy === 'hook' || !hookForm?.url.trim() || !eventList(hookForm?.events ?? '').length}>
			{#if busy === 'hook'}<span class="spin"></span>{/if}Create
		</button>
	{/snippet}
</Dialog>

<Dialog open={hookMade !== null} title="Copy the secret now: it is shown only once" onclose={() => (hookMade = null)}>
	{#if hookMade}
		<p class="muted line">Webhook {hookMade.id} for {hookMade.url}. Its program checks each POST: X-Atoma-Signature is sha256= and the hex HMAC-SHA256 of the raw body, keyed with this secret.</p>
		<div class="secret mono" aria-label="Webhook secret">{hookMade.secret}</div>
	{/if}
	{#snippet actions()}
		<button type="button" class="btn md outline" onclick={() => hookMade?.secret && copy(hookMade.secret, 'secret')}><Icon name="copy" size={14} />Copy</button>
		<button type="button" class="btn md primary" onclick={() => (hookMade = null)}>Done</button>
	{/snippet}
</Dialog>

<Dialog open={secretFor !== null} title="Set {secretFor ?? ''}" onclose={() => ((secretFor = null), (secretValue = ''))}>
	<form
		id="set-secret"
		class="form"
		onsubmit={(e) => {
			e.preventDefault();
			saveSecret();
		}}
	>
		<p class="muted line">Stored in the OS keychain, not in the brain; it is not shown again, here or anywhere in Atoma.</p>
		<label class="field"
			>Value
			<!-- svelte-ignore a11y_autofocus -->
			<input class="input mono" type="password" autocomplete="off" spellcheck="false" bind:value={secretValue} maxlength="8192" required autofocus />
		</label>
	</form>
	{#snippet actions()}
		<button type="button" class="btn md outline" onclick={() => ((secretFor = null), (secretValue = ''))}>Cancel</button>
		<button type="submit" form="set-secret" class="btn md primary" disabled={busy === 'secret' || !secretValue}>
			{#if busy === 'secret'}<span class="spin"></span>{/if}Save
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

	.cname {
		width: 72px;
		flex: none;
		font-weight: 600;
		font-size: 13px;
	}

	.snap .ellipsis + .ellipsis {
		flex: 1;
		text-align: right;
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

	.wide {
		grid-column: 1 / -1;
	}

	.shead {
		display: flex;
		align-items: center;
		gap: 8px;
		flex-wrap: wrap;
	}

	.shead h2,
	.shead h3 {
		margin-right: auto;
	}

	h3 {
		font-size: 14px;
		font-weight: 600;
		margin-top: 6px;
	}

	.tbl {
		width: 100%;
		border-collapse: collapse;
		font-size: 13px;
	}

	.tbl th {
		text-align: left;
		font-size: 11px;
		font-weight: 600;
		letter-spacing: 0.04em;
		text-transform: uppercase;
		color: var(--muted);
		padding: 0 10px 8px;
		border-bottom: 1px solid var(--border);
	}

	.tbl td {
		padding: 8px 10px;
		border-bottom: 1px solid var(--border-soft);
		vertical-align: middle;
		max-width: 320px;
	}

	.tbl tr.sub td {
		background: var(--raised);
	}

	.tbl tr.off {
		opacity: 0.6;
	}

	.bad {
		color: var(--danger);
	}

	/* A hook's URL, a delivery's last answer: one line, the whole text on hover. */
	.why {
		max-width: 240px;
	}

	.nowrap {
		white-space: nowrap;
	}

	.num {
		text-align: right;
		white-space: nowrap;
	}

	.end {
		text-align: right;
		white-space: nowrap;
	}

	.nm {
		font-weight: 600;
		text-decoration: none;
	}

	.chips {
		display: flex;
		flex-wrap: wrap;
		gap: 4px;
	}

	.sc {
		font-size: 11px;
		padding: 1px 6px;
		border-radius: 4px;
		background: var(--hover);
		color: var(--text-2);
		white-space: nowrap;
	}

	.folders {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 6px;
	}

	.new {
		color: var(--warning);
		white-space: nowrap;
	}

	.addrow {
		display: flex;
		gap: 8px;
	}

	.addrow .input {
		flex: 1;
	}

	.form {
		display: flex;
		flex-direction: column;
		gap: 12px;
	}

	.scopepick {
		display: flex;
		flex-direction: column;
		gap: 2px;
		max-height: 220px;
		overflow-y: auto;
	}

	.scopepick .check {
		gap: 8px;
		min-height: 28px;
	}

	.keyhead {
		display: flex;
		align-items: baseline;
		gap: 8px;
		flex-wrap: wrap;
		margin-top: 4px;
	}

	.keyhead .faint {
		margin-right: auto;
	}

	.quick {
		display: flex;
		flex-wrap: wrap;
		gap: 4px;
	}

	.quick .chip {
		height: 26px;
		padding: 0 10px;
		font-size: 11px;
	}

	.secret {
		user-select: all;
		background: var(--ground);
		border: 1px solid var(--border);
		border-radius: 8px;
		padding: 12px;
		font-size: 13px;
		word-break: break-all;
	}
</style>
