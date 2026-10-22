import { listen } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { api, call, describe, qs, toProblem, type Problem, type Session, type Status, type TimelineEvent } from './api';
import { sid } from './format';
import { fromTimeline, toRow, WRITE_TOOLS, type LiveEvent, type Row } from './live';
import { store } from './store';
import { term } from './term.svelte';

export type View = 'live' | 'memories' | 'timeline' | 'agents' | 'settings';
export type Theme = 'dark' | 'light' | 'system';

export const VIEWS: { id: View; label: string }[] = [
	{ id: 'live', label: 'Live' },
	{ id: 'memories', label: 'Memories' },
	{ id: 'timeline', label: 'Timeline' },
	{ id: 'agents', label: 'Agents' },
	{ id: 'settings', label: 'Settings' }
];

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
			this.prefill();
		} else {
			this.sessions = [];
		}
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
		if (ev.type !== 'call' || WRITE_TOOLS.has(ev.tool)) {
			// Counts on the status cards follow changes without waiting for the next poll.
			this.soon('statusSoon', 500, () => this.refresh());
		}
		const row = toRow(ev, `l${++this.seq}`);
		if (!row) return;
		if (this.paused) this.waiting = [row, ...this.waiting].slice(0, MAX_ROWS);
		else this.rows = [row, ...this.rows].slice(0, MAX_ROWS);
	}

	/** Runs `fn` once `ms` from the first request; a steady stream of events cannot postpone it. */
	private soon(flag: 'sessionsSoon' | 'statusSoon', ms: number, fn: () => void): void {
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

	globalSearch(query: string, flagged?: boolean): void {
		this.view = 'memories';
		this.search = { query, flagged };
	}

	showMemory(id: string): void {
		this.view = 'memories';
		this.openMemory = id;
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
