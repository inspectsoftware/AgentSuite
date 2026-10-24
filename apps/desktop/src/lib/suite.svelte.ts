import { listen } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { api, call, describe, qs, toProblem, type Problem, type Session, type Status, type TimelineEvent } from './api';
import { sid } from './format';
import { fromTimeline, toRow, WRITE_TOOLS, type LiveEvent, type Row } from './live';
import { store } from './store';
import { term } from './term.svelte';

export type View = 'live' | 'map' | 'memories' | 'tasks' | 'files' | 'timeline' | 'agents' | 'approvals' | 'inbox' | 'envs' | 'plugins' | 'settings';
export type Theme = 'dark' | 'light' | 'system';

/** The sidebar, in order. */
export const VIEWS: { id: View; label: string }[] = [
	{ id: 'live', label: 'Live' },
	{ id: 'map', label: 'Brain map' },
	{ id: 'memories', label: 'Memories' },
	{ id: 'tasks', label: 'Tasks' },
	{ id: 'files', label: 'Files' },
	{ id: 'timeline', label: 'Timeline' },
	{ id: 'agents', label: 'Agents' },
	{ id: 'approvals', label: 'Approvals' },
	{ id: 'inbox', label: 'Inbox' },
	{ id: 'envs', label: 'Environments' },
	{ id: 'plugins', label: 'Plugins' },
	{ id: 'settings', label: 'Settings' }
];

/** Ctrl+1–9 and Ctrl+0: the first nine views, then Settings (the palette reaches the rest). */
export const SHORTCUTS: View[] = [...VIEWS.slice(0, 9).map((v) => v.id), 'settings'];

/** What a drawer shows: an entity (project, person, topic, …), an agent, or a memory. */
export interface DrawerRef {
	kind: 'entity' | 'agent' | 'memory';
	id: string;
	/** Known from where it was opened, shown before the details arrive. */
	label?: string;
}

/** A question the human asked an agent through the palette (Ask mode). */
export interface Question {
	id: string;
	agent: string;
	question: string;
	answer: string | null;
	/** Who set it done: another agent than `agent` can, and the app says so. */
	answeredBy: string | null;
	at: string;
}

export interface Toast {
	id: number;
	text: string;
	error: boolean;
	action?: { label: string; run: () => void };
}

/** A question for the human (the app's one dialog for confirmations and short inputs). */
export interface Ask {
	title: string;
	body?: string;
	confirm: string;
	danger?: boolean;
	/** A second choice next to `confirm`. */
	alt?: string;
	input?: { label: string; value?: string; placeholder?: string };
}

export type Answer = { action: 'confirm' | 'alt'; value: string } | null;

const MAX_ROWS = 500;

/** App-wide state: daemon status, the live stream, open sessions, toasts, the dialog. */
class Suite {
	view = $state<View>('live');
	/** null until the first status check. */
	online = $state<boolean | null>(null);
	/** The live event stream is connected. */
	live = $state(false);
	status = $state<Status | null>(null);
	statusProblem = $state<Problem | null>(null);
	sessions = $state<Session[]>([]);
	rows = $state.raw<Row[]>([]);
	waiting = $state.raw<Row[]>([]);
	paused = $state(false);
	home = $state('');
	version = $state('');
	starting = $state(false);
	stopping = $state(false);
	startProblem = $state<Problem | null>(null);
	syncing = $state(false);
	toasts = $state<Toast[]>([]);
	ask = $state<(Ask & { resolve: (a: Answer) => void }) | null>(null);
	/** Set by the global search (and the terminal's `search`); Memories runs it once and clears it. */
	search = $state<{ query: string; flagged?: boolean } | null>(null);
	/** A memory to open in Memories. */
	openMemory = $state<string | null>(null);
	/** The open drawer, last, after the ones it was opened from (Back). */
	drawers = $state<DrawerRef[]>([]);
	/** Pending approvals (the sidebar badge). */
	pending = $state(0);
	/** Inbox items (the sidebar badge). */
	inbox = $state(0);
	palette = $state(false);
	/** What the palette opens with ('' for search; `? ` for Ask mode); it takes it once. */
	paletteText = $state('');
	/** Questions asked through the palette, newest first. */
	questions = $state<Question[]>([]);
	/** A workspace (and file) for Files to open. */
	openFile = $state<{ project: string; path?: string } | null>(null);
	/** A project for Tasks to show ('' for all), and a task to open there. */
	openTasks = $state<string | null>(null);
	openTask = $state<string | null>(null);
	/** An entity or memory for the brain map to select and centre once it shows it. */
	mapFocus = $state<string | null>(null);
	/** A Settings section to scroll to (its heading id). */
	settingsAt = $state<string | null>(null);
	/** The theme on screen (`system` resolved), for what reads colors in script (the map). */
	dark = $state(true);
	dockOpen = $state(store.get('dock.open') !== '0');
	dockTab = $state<'terminal' | 'log'>('terminal');
	theme = $state<Theme>((store.get('theme') as Theme) || 'dark');
	/** Ticks every second, for ages and uptimes. */
	now = $state(Date.now());

	private listeners = new Set<(e: LiveEvent) => void>();
	private seq = 0;
	private toastSeq = 0;
	private sessionsSoon = false;
	private statusSoon = false;
	private countsSoon = false;

	async init(): Promise<void> {
		this.applyTheme();
		matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => this.applyTheme());
		const info = await call<{ home: string; version: string }>('app_info').catch(() => null);
		this.home = info?.home ?? '';
		this.version = info?.version ?? '';
		await listen<LiveEvent>('suite://event', (e) => this.onEvent(e.payload));
		await listen<{ online: boolean; live: boolean }>('suite://daemon', (e) => this.onLink(e.payload));
		this.onLink(await call<{ online: boolean; live: boolean }>('daemon_link').catch(() => ({ online: false, live: false })));
		await this.refresh();
		setInterval(() => {
			if (!document.hidden) this.refresh();
		}, 5000);
		// The watcher files inbox items without a live event of their own: the badges poll.
		setInterval(() => {
			if (!document.hidden && this.online) this.loadCounts();
		}, 15000);
		setInterval(() => (this.now = Date.now()), 1000);
	}

	/** Re-reads `/api/status`; this is what decides online or offline. */
	async refresh(): Promise<void> {
		try {
			this.status = await api<Status>('GET', '/api/status');
			this.statusProblem = null;
			this.setOnline(true);
		} catch (e) {
			const p = toProblem(e);
			this.statusProblem = p.offline ? null : p;
			if (p.offline) this.status = null;
			this.setOnline(!p.offline);
		}
	}

	private setOnline(on: boolean): void {
		if (this.online === on) return;
		this.online = on;
		if (on) {
			this.startProblem = null;
			this.loadSessions();
			this.loadCounts();
			this.prefill();
		} else {
			this.sessions = [];
		}
	}

	/** The sidebar's badges: pending approvals and inbox items. */
	async loadCounts(): Promise<void> {
		const [a, i] = await Promise.all([
			api<{ approvals: unknown[] }>('GET', `/api/approvals${qs({ status: 'pending', limit: 100 })}`).catch(() => null),
			api<{ items: unknown[] }>('GET', `/api/inbox${qs({ limit: 100 })}`).catch(() => null)
		]);
		if (a) this.pending = a.approvals.length;
		if (i) this.inbox = i.items.length;
	}

	private onLink(l: { online: boolean; live: boolean }): void {
		this.live = l.live;
		if (l.online !== this.online) this.refresh();
	}

	async loadSessions(): Promise<void> {
		try {
			const r = await api<{ sessions: Session[] }>('GET', `/api/sessions${qs({ open: true, limit: 100 })}`);
			this.sessions = r.sessions;
		} catch (e) {
			if (toProblem(e).offline) this.sessions = [];
		}
	}

	/** Recent activity for an empty stream, from the timeline. */
	private async prefill(): Promise<void> {
		if (this.rows.length) return;
		try {
			const r = await api<{ events: TimelineEvent[] }>('GET', `/api/timeline${qs({ calls: true, limit: 80 })}`);
			if (!this.rows.length) this.rows = r.events.map(fromTimeline).filter((x): x is Row => x !== null);
		} catch {
			// The stream fills as events arrive.
		}
	}

	/** Every live event, for views that follow the brain (Timeline, Memories). */
	onEventAny(fn: (e: LiveEvent) => void): () => void {
		this.listeners.add(fn);
		return () => this.listeners.delete(fn);
	}

	private onEvent(ev: LiveEvent): void {
		for (const fn of this.listeners) fn(ev);
		if (ev.type === 'event' && ev.event === 'approval.requested') {
			// In the app only: never an OS notification.
			this.toast(ev.summary ? `${ev.agent} ${ev.summary}` : `${ev.agent} asks for approval`, { action: { label: 'Review', run: () => (this.view = 'approvals') } });
		}
		if (ev.type === 'event' && /^(approval|inbox)\./.test(ev.event)) this.soon('countsSoon', 300, () => this.loadCounts());
		if (ev.type === 'event' && ev.item && this.questions.some((q) => q.id === ev.item && q.answer === null)) this.checkQuestion(ev.item);
		if (ev.type === 'call' && ev.tool !== 'session_note') {
			// Like /api/sessions: a note is not a call (the card shows it on its own line).
			const s = this.sessions.find((x) => sid(x.id) === sid(ev.session));
			if (s) {
				s.calls++;
				if (ev.ok && WRITE_TOOLS.has(ev.tool)) s.writes++;
				s.last_tool = ev.tool;
				s.last_summary = ev.summary;
				s.last_seen_at = ev.ts;
			}
		} else if (ev.type === 'session') {
			this.soon('sessionsSoon', 300, () => this.loadSessions());
		}
		if (ev.type === 'job.output') {
			// Environments follows the output itself; the status cards do not change with it.
		} else if (ev.type !== 'call' || WRITE_TOOLS.has(ev.tool)) {
			// Counts on the status cards follow changes without waiting for the next poll.
			this.soon('statusSoon', 500, () => this.refresh());
		}
		const row = toRow(ev, `l${++this.seq}`);
		if (!row) return;
		if (this.paused) this.waiting = [row, ...this.waiting].slice(0, MAX_ROWS);
		else this.rows = [row, ...this.rows].slice(0, MAX_ROWS);
	}

	/** Runs `fn` once `ms` from the first request; a steady stream of events cannot postpone it. */
	private soon(flag: 'sessionsSoon' | 'statusSoon' | 'countsSoon', ms: number, fn: () => void): void {
		if (this[flag]) return;
		this[flag] = true;
		setTimeout(() => {
			this[flag] = false;
			fn();
		}, ms);
	}

	setPaused(p: boolean): void {
		this.paused = p;
		if (!p && this.waiting.length) {
			this.rows = [...this.waiting, ...this.rows].slice(0, MAX_ROWS);
			this.waiting = [];
		}
	}

	async startDaemon(): Promise<boolean> {
		if (this.starting) return false;
		this.starting = true;
		this.startProblem = null;
		try {
			const addr = await call<string>('daemon_start');
			this.toast(`Daemon running at ${addr}`);
			await this.refresh();
			return true;
		} catch (e) {
			this.startProblem = toProblem(e);
			this.toast(describe(this.startProblem), { error: true });
			return false;
		} finally {
			this.starting = false;
		}
	}

	async stopDaemon(): Promise<boolean> {
		if (this.starting || this.stopping) return false;
		this.stopping = true;
		try {
			await call<string>('daemon_stop');
			this.toast('Daemon stopped');
			return true;
		} catch (e) {
			this.fail(e);
			return false;
		} finally {
			this.stopping = false;
			await this.refresh();
		}
	}

	async restartDaemon(): Promise<void> {
		if (await this.stopDaemon()) await this.startDaemon();
	}

	/** Ends an agent's session once the human confirms. */
	async endSession(s: Session): Promise<void> {
		const id = sid(s.id);
		const a = await this.confirm({
			title: `End ${s.agent}'s session ${id}?`,
			body: 'It is closed with a digest. The agent continues by starting a new session.',
			confirm: 'End session',
			danger: true
		});
		if (!a) return;
		try {
			await api('POST', `/api/sessions/${encodeURIComponent(id)}/end`);
			this.toast(`Ended ${id}`);
		} catch (e) {
			this.fail(e);
		}
		this.loadSessions();
	}

	async snapshot(): Promise<string | null> {
		try {
			const r = await api<{ name: string }>('POST', '/api/snapshot');
			this.toast(`Snapshot saved: ${r.name}`);
			return r.name;
		} catch (e) {
			this.fail(e);
			return null;
		}
	}

	/**
	 * Sync through the daemon. When the repo's brain must be imported, or both sides changed,
	 * asks, then runs `agentsuited sync` in the terminal (which stops and restarts the daemon).
	 */
	async sync(prefer?: 'local'): Promise<void> {
		this.syncing = true;
		try {
			const r = await api<{ outcome: string; message: string }>('POST', '/api/sync', prefer ? { prefer } : {});
			this.toast(r.message || 'Sync done');
			this.refresh();
		} catch (e) {
			const p = toProblem(e);
			// A 409 is also "open sessions here", which only needs the error and its fix.
			const both = p.status === 409 && /--prefer remote/.test(p.fix ?? '');
			if (!both && !(p.status === 409 && /has a brain to import/.test(p.message))) return this.fail(p);
			if (both) {
				const a = await this.confirm({
					title: 'Both brains changed',
					body: `${p.message}\n\nKeep this device's brain (pushed on top; the repo's stays in git history), or replace it with the repo's (this one is snapshotted first).`,
					confirm: "Keep this device's",
					alt: "Use the repo's"
				});
				if (a?.action === 'confirm') return this.sync('local');
				if (a?.action === 'alt') term.run('sync --prefer remote', true);
				return;
			}
			const a = await this.confirm({
				title: "Import the repo's brain?",
				body: `${p.message}\n\nImporting needs the daemon stopped for a moment. This brain is snapshotted first; agents reconnect when their apps restart.`,
				confirm: 'Stop daemon and import'
			});
			if (a) term.run('sync', true);
		} finally {
			this.syncing = false;
		}
	}

	/** Exports the brain into a folder the human names (through the daemon, or the CLI when it is stopped). */
	async exportBrain(): Promise<void> {
		const a = await this.confirm({
			title: 'Export the brain',
			body: 'Writes every table as JSON lines plus a manifest into a brain folder inside the folder you name. Works while agents are connected.',
			confirm: 'Export',
			input: { label: 'Folder', placeholder: 'D:\\brain-backup' }
		});
		if (!a) return;
		if (!this.online) return void term.run(`export "${a.value}"`);
		try {
			const r = await api<{ dir: string; counts?: Record<string, number> }>('POST', '/api/export', { dir: a.value });
			this.toast(`Exported to ${r.dir}${r.counts?.memories !== undefined ? ` (${r.counts.memories} memories)` : ''}`);
		} catch (e) {
			this.fail(e);
		}
	}

	/** Opens Settings at a section. */
	showSettings(section: string): void {
		this.view = 'settings';
		this.settingsAt = section;
	}

	globalSearch(query: string, flagged?: boolean): void {
		this.view = 'memories';
		this.search = { query, flagged };
	}

	showMemory(id: string): void {
		this.view = 'memories';
		this.openMemory = id;
	}

	/** Opens a drawer over the current view; `stack` keeps the open one for Back. */
	openDrawer(d: DrawerRef, stack = false): void {
		const top = this.drawers[this.drawers.length - 1];
		if (top?.kind === d.kind && top.id === d.id) return;
		performance.mark('drawer:open');
		this.drawers = stack ? [...this.drawers.slice(-9), d] : [d];
	}

	/** A drawer shows its item: measures `drawer` (from the click) for the < 100 ms check. */
	drawerReady(): void {
		performance.mark('drawer:ready');
		try {
			performance.measure('drawer', 'drawer:open', 'drawer:ready');
		} catch {
			// Opened before any mark (a reload): nothing to measure.
		}
	}

	closeDrawer(): void {
		this.drawers = [];
	}

	/** Back to the drawer this one was opened from. */
	drawerBack(): void {
		this.drawers = this.drawers.slice(0, -1);
	}

	/** Shows a workspace (and a file in it) in Files. */
	showFile(project: string, path?: string): void {
		this.view = 'files';
		this.openFile = { project, path };
	}

	/**
	 * Asks a connected agent a question (Ask mode). The daemon files it as a task for that agent,
	 * whose next tool reply mentions it; the answer arrives as an event and a toast.
	 */
	async askAgent(agent: string, question: string): Promise<Question | null> {
		try {
			const r = await api<{ id: string }>('POST', '/api/ask', { agent, question });
			const q: Question = { id: r.id, agent, question, answer: null, answeredBy: null, at: new Date().toISOString() };
			this.questions = [q, ...this.questions].slice(0, 20);
			return q;
		} catch (e) {
			this.fail(e);
			return null;
		}
	}

	/**
	 * The human's questions the daemon keeps (tasks labelled `question`, newest first), so Ask
	 * mode also shows those asked before this app session; an answer is the body of a done one.
	 */
	async loadQuestions(): Promise<void> {
		try {
			const r = await api<{ tasks: Record<string, unknown>[] }>('GET', `/api/tasks${qs({ label: 'question', status: 'open,in_progress,blocked,done', limit: 20 })}`);
			const num = (id: string) => Number(id.replace(/^\D+/, '')) || 0;
			const rows: Question[] = r.tasks.map((t) => {
				const by = t.status === 'done' && typeof t.updated_by === 'string' ? t.updated_by : null;
				return {
					id: String(t.id),
					agent: typeof t.assignee === 'string' ? t.assignee : '?',
					question: typeof t.title === 'string' ? t.title : '',
					// Like GET /api/ask/{id}: one the human closed has no answer.
					answer: by === null ? null : by === 'human' ? '(you closed it before an answer came)' : typeof t.body === 'string' && t.body ? t.body : '(answered with no text)',
					answeredBy: by === 'human' ? null : by,
					at: typeof t.created_at === 'string' ? t.created_at : ''
				};
			});
			const local = this.questions.filter((q) => !rows.some((x) => x.id === q.id));
			this.questions = [...local, ...rows].sort((a, b) => num(b.id) - num(a.id)).slice(0, 20);
		} catch {
			// The questions asked here stay listed.
		}
	}

	/** Re-reads a question; once it is answered, says so in a toast. */
	async checkQuestion(id: string): Promise<void> {
		try {
			const r = await api<{ answered: boolean; answer: string | null; answered_by: string | null }>('GET', `/api/ask/${encodeURIComponent(id)}`);
			const q = this.questions.find((x) => x.id === id);
			if (!q || !r.answered || q.answer !== null) return;
			q.answer = r.answer || '(answered with no text)';
			q.answeredBy = r.answered_by;
			this.toast(`${answerer(q)} answered: ${q.answer.slice(0, 160)}`, { action: { label: 'Show', run: () => this.showQuestions() } });
		} catch {
			// The next event about it tries again.
		}
	}

	/** Opens the palette in Ask mode, where the questions and their answers are. */
	showQuestions(): void {
		this.paletteText = '? ';
		this.palette = true;
	}

	confirm(a: Ask): Promise<Answer> {
		this.ask?.resolve(null);
		return new Promise((resolve) => (this.ask = { ...a, resolve }));
	}

	toast(text: string, opts: { error?: boolean; action?: Toast['action'] } = {}): void {
		const t: Toast = { id: ++this.toastSeq, text, error: !!opts.error, action: opts.action };
		this.toasts = [...this.toasts.filter((x) => x.text !== text).slice(-2), t];
		setTimeout(() => this.dismiss(t.id), opts.error ? 9000 : 5000);
	}

	dismiss(id: number): void {
		this.toasts = this.toasts.filter((t) => t.id !== id);
	}

	/** Shows a failure; an offline one re-checks the daemon so the banner appears. */
	fail(e: unknown): void {
		const p = toProblem(e);
		if (p.offline) this.refresh();
		this.toast(describe(p), { error: true });
	}

	setTheme(t: Theme): void {
		this.theme = t;
		store.set('theme', t);
		this.applyTheme();
	}

	private applyTheme(): void {
		const dark = this.theme === 'system' ? matchMedia('(prefers-color-scheme: dark)').matches : this.theme === 'dark';
		document.documentElement.dataset.theme = dark ? 'dark' : 'light';
		this.dark = dark;
		// The native title bar follows too.
		getCurrentWindow()
			.setTheme(this.theme === 'system' ? null : this.theme)
			.catch(() => {});
	}

	setDock(open: boolean, tab?: 'terminal' | 'log'): void {
		this.dockOpen = open;
		if (tab) this.dockTab = tab;
		store.set('dock.open', open ? '1' : '0');
	}
}

export const suite = new Suite();

/**
 * Who answered `q`, as the human should read it: the agent asked, or the one that actually
 * set it done, named as not the one asked (any agent with brain:write can close a task).
 */
export function answerer(q: Pick<Question, 'agent' | 'answeredBy'>): string {
	return q.answeredBy && q.answeredBy !== q.agent ? `${q.answeredBy} (not ${q.agent}, who was asked)` : q.agent;
}
