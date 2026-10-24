// Environments and their jobs: what the Environments view computes.

import type { Env, Job } from './api';
import { bytes, span } from './format';

/** Most live output the app keeps per job: its end (the log file has all of it). */
export const LIVE_MAX = 256 * 1024;

/** The line a cut output starts with. */
export const CUT_NOTE = '[… earlier output left out here: the log has all of it …]\n';

/** `buf` with `text` appended; past `max` chars only the end is kept, from a line start. */
export function appendTail(buf: string, text: string, max = LIVE_MAX): string {
	const all = buf + text;
	if (all.length <= max) return all;
	const end = all.slice(all.length - max);
	const nl = end.indexOf('\n');
	return CUT_NOTE + (nl >= 0 && nl < end.length - 1 ? end.slice(nl + 1) : end);
}

/** pip requirements, one per line or comma-separated: trimmed, without empties or repeats. */
export function splitList(text: string): string[] {
	return [...new Set(text.split(/[\n,]/).map((s) => s.trim()).filter(Boolean))];
}

/** Environment variable names, separated by commas or spaces. */
export function names(text: string): string[] {
	return [...new Set(text.split(/[\s,]+/).filter(Boolean))];
}

/** The create form of the Environments view. */
export interface EnvForm {
	name: string;
	/** `python`: a version on the runtime's Python; `image`: any container image. */
	base: 'python' | 'image';
	python: string;
	image: string;
	packages: string;
	network: boolean;
	secrets: string;
}

export const NEW_ENV: EnvForm = { name: '', base: 'python', python: '', image: '', packages: '', network: false, secrets: '' };

/** `POST /api/envs`'s body (`env_create`'s arguments) from the form: only what was filled in. */
export function envBody(f: EnvForm): Record<string, unknown> {
	const body: Record<string, unknown> = { name: f.name.trim() };
	if (f.base === 'image' && f.image.trim()) body.image = f.image.trim();
	if (f.base === 'python' && f.python.trim()) body.python_version = f.python.trim();
	const packages = splitList(f.packages);
	if (packages.length) body.packages = packages;
	if (f.network) body.network = true;
	const secrets = names(f.secrets);
	if (secrets.length) body.secrets = secrets;
	return body;
}

/** What an env is built from: its image (containers) or `python 3.12` (venvs). */
export function envBase(e: Pick<Env, 'image' | 'python'>): string {
	return e.image ?? (e.python ? `python ${e.python}` : 'python');
}

/** How a job ended, in a word or two: `running`, `exit 0`, `timed out`, `failed`, `lost` (its `error` says why). */
export function jobState(j: Pick<Job, 'state' | 'exit_code'>): string {
	switch (j.state) {
		case 'done':
			return `exit ${j.exit_code ?? '?'}`;
		case 'timeout':
			return 'timed out';
		default:
			return j.state;
	}
}

/**
 * The command of a job, one line: an exec job's as run; a creation's from what was asked
 * (`create ml: python 3.12 + numpy, pandas · network · secrets OPENAI_API_KEY`).
 */
export function jobCmd(j: Pick<Job, 'kind' | 'cmd' | 'env'>): string {
	if (j.kind !== 'create') return j.cmd;
	let a: Record<string, unknown> = {};
	try {
		a = JSON.parse(j.cmd) ?? {};
	} catch {
		return `create ${j.env}`;
	}
	const list = (v: unknown) => (Array.isArray(v) ? v.map(String) : []);
	const base = typeof a.image === 'string' ? a.image : typeof a.python_version === 'string' ? `python ${a.python_version}` : 'python';
	const packages = list(a.packages);
	return [`create ${j.env}: ${base}${packages.length ? ` + ${packages.join(', ')}` : ''}`, a.network ? 'network' : '', list(a.secrets).length ? `secrets ${list(a.secrets).join(', ')}` : '']
		.filter(Boolean)
		.join(' · ');
}

/** An env card's last line: `12 MB · used 2 min ago`. */
export function envUse(e: Pick<Env, 'size' | 'last_used'>, ago: (ts: string) => string): string {
	return [e.size ? bytes(e.size) : '', e.last_used ? `used ${ago(e.last_used)}` : 'not used yet'].filter(Boolean).join(' · ');
}

/** The badge color of a job: running, fine (exit 0), or not. */
export function jobTone(j: Pick<Job, 'state' | 'exit_code'>): 'run' | 'ok' | 'bad' {
	if (j.state === 'running') return 'run';
	return j.state === 'done' && j.exit_code === 0 ? 'ok' : 'bad';
}

/** `850 ms`, `1.8 s`, `2m 5s`; empty while unknown. */
export function took(ms: number | null | undefined): string {
	if (ms === null || ms === undefined || ms < 0) return '';
	if (ms < 1000) return `${Math.round(ms)} ms`;
	if (ms < 60_000) return `${(ms / 1000).toFixed(1)} s`;
	return span(ms / 1000);
}
