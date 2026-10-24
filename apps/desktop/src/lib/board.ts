// The task board: tasks as the app shows them, grouped into status columns.

import type { Ref } from './api';

export const COLUMNS = [
	{ id: 'open', label: 'Open' },
	{ id: 'in_progress', label: 'In progress' },
	{ id: 'blocked', label: 'Blocked' },
	{ id: 'done', label: 'Done' }
] as const;

export type Status = (typeof COLUMNS)[number]['id'] | 'cancelled';

/** A task with its live claim (a lease another session holds). */
export interface Task {
	id: string;
	title: string;
	body: string;
	status: Status;
	priority: number;
	assignee: string | null;
	project: Ref | null;
	depends_on: string[];
	/** Dependencies not done yet. */
	waits_for: string[];
	claim: { by: string; session: string | null; expires_at: string } | null;
	version: number;
	updated_at: string | null;
	labels: string[];
}

const str = (v: unknown): string | null => (typeof v === 'string' && v ? v : null);
const list = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []);

/**
 * A task row from `/api/tasks` (or `brain_get`) as a {@link Task}. Tolerates both shapes the
 * daemon uses: `project` as a name or `{id, name}`, the claim as `claim {by, expires_at}` or
 * `claimed_by` + `claim_expires_at`.
 */
export function normTask(raw: Record<string, unknown>): Task {
	const p = raw.project;
	const project: Ref | null = p && typeof p === 'object' ? (p as Ref) : str(p) ? { id: str(p)!, name: str(p) } : null;
	const c = raw.claim as Record<string, unknown> | null | undefined;
	const by = str(c?.by) ?? str(raw.claimed_by);
	const until = str(c?.expires_at) ?? str(raw.claim_expires_at) ?? (by ? str(raw.expires_at) : null);
	return {
		id: String(raw.id),
		title: str(raw.title) ?? '',
		body: str(raw.body) ?? '',
		status: (str(raw.status) ?? 'open') as Status,
		priority: typeof raw.priority === 'number' ? raw.priority : 3,
		assignee: str(raw.assignee),
		project,
		depends_on: list(raw.depends_on),
		waits_for: list(raw.waits_for),
		claim: by ? { by, session: str(c?.session) ?? str(raw.claim_session), expires_at: until ?? '' } : null,
		version: typeof raw.version === 'number' ? raw.version : 0,
		updated_at: str(raw.updated_at),
		labels: list(raw.labels)
	};
}

const num = (id: string) => Number(id.replace(/^\D+/, '')) || 0;

/** Tasks by column (cancelled ones left out), each column by priority (1 first), then oldest first. */
export function group(tasks: Task[]): Record<(typeof COLUMNS)[number]['id'], Task[]> {
	const out = { open: [], in_progress: [], blocked: [], done: [] } as Record<(typeof COLUMNS)[number]['id'], Task[]>;
	for (const t of tasks) if (t.status in out) out[t.status as keyof typeof out].push(t);
	for (const col of Object.values(out)) col.sort((a, b) => a.priority - b.priority || num(a.id) - num(b.id));
	return out;
}

/** Seconds left on the task's claim (≤ 0 once it lapsed), or null when nobody holds it. */
export function leaseLeft(t: Task, now: number): number | null {
	if (!t.claim?.expires_at) return null;
	const end = new Date(t.claim.expires_at).getTime();
	return Number.isNaN(end) ? null : Math.floor((end - now) / 1000);
}

/** The column left (-1) or right (+1) of `status`, or `status` at either end. */
export function shift(status: Status, dir: -1 | 1): Status {
	const i = COLUMNS.findIndex((c) => c.id === status);
	if (i < 0) return status;
	return COLUMNS[Math.max(0, Math.min(COLUMNS.length - 1, i + dir))].id;
}

/** Task ids out of free text: `k3, k12 k4` → `['k3','k12','k4']`. */
export function taskIds(s: string): string[] {
	return [...new Set(s.match(/\bk\d+\b/gi)?.map((x) => x.toLowerCase()) ?? [])];
}

/** The task dialog's fields, as the form holds them. */
export type TaskForm = { title: string; body: string; status: Status; priority: number; assignee: string; project: string; depends: string };

/** What the human reads for each {@link TaskForm} field. */
const FIELD: Record<keyof TaskForm, string> = { title: 'title', body: 'details', status: 'status', priority: 'priority', assignee: 'assignee', project: 'project', depends: 'dependencies' };

/** The dialog's fields for `t`. */
export function toForm(t: Task): TaskForm {
	return { title: t.title, body: t.body, status: t.status, priority: t.priority, assignee: t.assignee ?? '', project: t.project?.id ?? '', depends: t.depends_on.join(', ') };
}

/**
 * The human's `form` (opened on `old`) moved onto `fresh`, the task after someone else changed
 * it: a field the human left alone takes the new value (`taken`); one both changed keeps the
 * human's (`clash`), which wins on Save.
 */
export function rebase(form: TaskForm, old: Task, fresh: Task): { form: TaskForm; taken: string[]; clash: string[] } {
	const was = toForm(old);
	const now = toForm(fresh);
	const out = { ...form };
	const taken: string[] = [];
	const clash: string[] = [];
	for (const k of Object.keys(FIELD) as (keyof TaskForm)[]) {
		if (String(now[k]) === String(was[k])) continue;
		if (String(form[k]) === String(was[k])) {
			(out as Record<string, unknown>)[k] = now[k];
			taken.push(FIELD[k]);
		} else if (String(form[k]) !== String(now[k])) clash.push(FIELD[k]);
	}
	return { form: out, taken, clash };
}
