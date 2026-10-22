import { listen } from '@tauri-apps/api/event';
import { api, call, describe, toProblem, type Snapshot, type Status } from './api';
import { count } from './format';
import { store } from './store';
import { suite } from './suite.svelte';
import { HELP, History, daemonInTheWay, needsStoppedDaemon, replaceRefusal, splitArgs } from './terminal';

interface CliLine {
	id: number;
	stream: 'out' | 'err';
	line: string;
}

export type LineKind = 'cmd' | 'out' | 'err' | 'info' | 'error' | 'fix' | 'ok';

export interface Line {
	id: number;
	kind: LineKind;
	text: string;
}

const MAX_LINES = 2000;

/** The terminal dock: built-ins plus `agentsuited <args>` run hidden, output streamed line by line. */
class Term {
	lines = $state.raw<Line[]>([]);
	running = $state(false);
	history = new History(JSON.parse(store.get('term.history') ?? '[]'));
	private lineSeq = 0;
	private runSeq = 0;
	private current = 0;
	/** A run whose lines are only captured, until it is clear they are worth showing. */
	private quiet = 0;
	private captured: CliLine[] = [];

	async init(): Promise<void> {
		await listen<CliLine>('suite://cli', ({ payload }) => {
			if (payload.id !== this.current) return;
			this.captured.push(payload);
			if (payload.id !== this.quiet) this.show(payload);
		});
	}

	private show({ line, stream }: CliLine): void {
		this.print(line, /^agentsuited: /.test(line) ? 'error' : /^fix: /.test(line) ? 'fix' : stream);
	}

	print(text: string, kind: LineKind = 'info'): void {
		const add = text.split('\n').map((t) => ({ id: ++this.lineSeq, kind, text: t }));
		this.lines = [...this.lines, ...add].slice(-MAX_LINES);
	}

	clear(): void {
		this.lines = [];
	}

	/**
	 * Runs one command line, as typed. Opens the dock so the output is seen. `stopFirst`: the
	 * caller knows the command replaces the brain (an import the human confirmed).
	 */
	async run(line: string, stopFirst = false): Promise<void> {
		const args = splitArgs(line);
		if (!args.length || this.running) return;
		if (suite.starting || suite.stopping) return this.print('The daemon is starting or stopping; run it again in a moment.', 'error');
		suite.setDock(true, 'terminal');
		this.history.push(line);
		store.set('term.history', JSON.stringify(this.history.items));
		this.print(line, 'cmd');
		this.running = true;
		try {
			await this.dispatch(args[0] === 'agentsuited' ? args.slice(1) : args, stopFirst);
		} catch (e) {
			this.print(describe(toProblem(e)), 'error');
		} finally {
			this.running = false;
		}
	}

	private async dispatch(args: string[], stopFirst: boolean): Promise<void> {
		const [cmd, ...rest] = args;
		switch (cmd) {
			case undefined:
			case 'help':
				return this.print(HELP.join('\n'));
			case 'clear':
				return this.clear();
			case 'start':
				if (await suite.startDaemon()) this.print(`Daemon running at ${suite.status?.addr ?? '?'}`, 'ok');
				else this.print(describe(suite.startProblem ?? toProblem('the daemon did not start')), 'error');
				return;
			case 'status':
				return this.status();
			case 'search':
				if (!rest.length) return this.print('usage: search <query>', 'error');
				suite.globalSearch(rest.join(' '));
				return this.print(`Searching Memories for "${rest.join(' ')}"`);
		}
		await this.agentsuited(args, stopFirst);
	}

	private async status(): Promise<void> {
		await suite.refresh();
		const s: Status | null = suite.status;
		if (!s) return this.print(suite.online ? describe(suite.statusProblem ?? toProblem('no status')) : 'agentsuited is not running (type start)', suite.online ? 'error' : 'out');
		this.print(`agentsuited ${s.version} · running · ${s.addr} · pid ${s.pid}`, 'out');
		this.print(`embedder ${s.embedder} (${s.model}) · ${count(s.memories)} memories · ${count(s.entities)} entities · ${count(s.sessions_open)} sessions open`, 'out');
	}

	/** `agentsuited <args>`; commands that replace brain.db stop the daemon first and start it again after. */
	private async agentsuited(args: string[], stopFirst: boolean): Promise<void> {
		const replaces = needsStoppedDaemon(args) && suite.online === true;
		if (replaces && !stopFirst) {
			const names = args[0] === 'restore' ? await api<{ snapshots: Snapshot[] }>('GET', '/api/snapshots').then((r) => r.snapshots.map((s) => s.name), () => null) : null;
			const no = replaceRefusal(args, names);
			if (no) return (this.print(`agentsuited: ${no[0]}`, 'error'), this.print(`fix: ${no[1]}`, 'fix'));
		}
		// An import runs once quietly first: the CLI names a mistyped folder before it asks for
		// the daemon to be stopped, which would end every agent's MCP session for nothing.
		const tryFirst = replaces && !stopFirst && args[0] === 'import';
		let restart = (stopFirst || replaces) && suite.online === true && !tryFirst;
		if (restart) {
			this.print(`Stopping the daemon for ${args[0]}…`);
			if (!(await suite.stopDaemon())) return this.print('The daemon did not stop; nothing was changed.', 'error');
		}
		let code = await this.exec(args, tryFirst);
		if ((args[0] === 'sync' || tryFirst) && code !== 0 && daemonInTheWay(this.captured.map((c) => c.line)) && suite.online) {
			this.print(tryFirst ? 'Stopping the daemon for import…' : 'The repo has a brain to import: stopping the daemon, then syncing again…');
			if (await suite.stopDaemon()) {
				restart = true;
				code = await this.exec(args);
			} else if (tryFirst) return this.print('The daemon did not stop; nothing was changed.', 'error');
		} else if (tryFirst) this.captured.forEach((c) => this.show(c));
		if (restart) {
			this.print('Starting the daemon again…');
			if (await suite.startDaemon()) this.print('Daemon running. Restart MCP clients that were connected.', 'ok');
		}
		if (code !== 0) this.print(`exit ${code}`, 'error');
	}

	private async exec(args: string[], quiet = false): Promise<number> {
		this.current = ++this.runSeq;
		this.quiet = quiet ? this.current : 0;
		this.captured = [];
		try {
			return await call<number>('run_cli', { id: this.current, args });
		} catch (e) {
			this.print(describe(toProblem(e)), 'error');
			return -1;
		}
	}
}

export const term = new Term();

/** `/api/log` needs the daemon; the Rust side reads the file even when it is down. */
export async function readLog(lines = 300): Promise<{ path: string; lines: string[] }> {
	return call('read_log', { lines });
}
