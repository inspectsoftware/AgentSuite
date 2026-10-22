/** Splits a command line into arguments: spaces separate, "double" or 'single' quotes group, backslashes stay (Windows paths). */
export function splitArgs(line: string): string[] {
	const out: string[] = [];
	let cur = '';
	let quote: string | null = null;
	let has = false;
	for (const c of line) {
		if (quote) {
			if (c === quote) quote = null;
			else cur += c;
		} else if (c === '"' || c === "'") {
			quote = c;
			has = true;
		} else if (/\s/.test(c)) {
			if (has || cur) out.push(cur);
			cur = '';
			has = false;
		} else {
			cur += c;
		}
	}
	if (has || cur) out.push(cur);
	return out;
}

/** Command history for ↑/↓, newest last, without repeats of the previous entry. */
export class History {
	items: string[];
	private at: number;

	constructor(
		items: string[] = [],
		private max = 100
	) {
		this.items = items.slice(-max);
		this.at = this.items.length;
	}

	push(cmd: string): void {
		const c = cmd.trim();
		if (c && this.items[this.items.length - 1] !== c) this.items.push(c);
		if (this.items.length > this.max) this.items.splice(0, this.items.length - this.max);
		this.at = this.items.length;
	}

	/** The previous entry (stays on the oldest). */
	up(): string {
		if (this.at > 0) this.at--;
		return this.items[this.at] ?? '';
	}

	/** The next entry; past the newest, an empty line. */
	down(): string {
		if (this.at < this.items.length) this.at++;
		return this.items[this.at] ?? '';
	}
}

/** Subcommands that replace `brain.db`, so the daemon must be stopped first (without a target the CLI only prints its usage). */
export function needsStoppedDaemon(args: string[]): boolean {
	const [cmd, target] = args.filter((a) => !a.startsWith('-'));
	return (cmd === 'import' || cmd === 'restore') && !!target;
}

/**
 * Why the CLI would refuse an import or restore, checked before the daemon is stopped for it
 * (which ends every agent's MCP session): `--yes` missing, or no snapshot by that name in
 * `snapshots` (null: unknown). `[what, fix]`, or null when it may go ahead.
 */
export function replaceRefusal(args: string[], snapshots: string[] | null): [string, string] | null {
	const [cmd, target] = args.filter((a) => !a.startsWith('-'));
	if (cmd === 'restore' && snapshots && !snapshots.includes(target))
		return [`there is no snapshot ${target}`, snapshots.length ? `restore one of: ${snapshots.slice(0, 3).join(', ')}` : 'no snapshot exists yet; Settings › Snapshot now takes one'];
	if (args.includes('--yes') || args.includes('-y')) return null;
	const again = [...args.map((a) => (/\s/.test(a) ? `"${a}"` : a)), '--yes'].join(' ');
	return [`${cmd} replaces this brain (it is snapshotted first) and restarts the daemon, so connected agents must reconnect`, again];
}

/** `agentsuited` refused because the daemon runs: an import, or a sync that has to import. */
export function daemonInTheWay(output: string[]): boolean {
	return output.some((l) => l.includes('agentsuited is running for this home'));
}

export const HELP = [
	'Built-in:',
	'  help              this list',
	'  clear             clear the terminal',
	'  start             start the daemon in the background',
	'  status            what the daemon reports',
	'  search <query>    search memories (opens Memories)',
	'agentsuited commands (run for this data folder):',
	'  stop              stop the daemon',
	'  export <dir>      write the brain to <dir>\\brain',
	'  import <dir> --yes             replace the brain with an export (restarts the daemon)',
	'  sync [--prefer local|remote]   move the brain through your data repo',
	'  restore <snapshot> --yes       roll back to a snapshot (restarts the daemon)',
	'  --help            the full agentsuited help',
	'History: ↑ and ↓.'
];
