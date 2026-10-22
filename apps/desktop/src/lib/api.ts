import { invoke } from '@tauri-apps/api/core';

/** A failed call as the UI shows it: what went wrong, the exact fix, and whether the daemon is down. */
export interface Problem {
	message: string;
	fix: string | null;
	offline: boolean;
	/** HTTP status, 0 when there was no HTTP answer. */
	status: number;
}

/** Whatever a command rejected with (the Rust `Failure`, a "<what>\nfix: <how>" string, an Error) as a {@link Problem}. */
export function toProblem(e: unknown): Problem {
	if (e && typeof e === 'object') {
		const o = e as Record<string, unknown>;
		if (typeof o.error === 'string') {
			return {
				message: o.error,
				fix: typeof o.fix === 'string' ? o.fix : null,
				offline: o.offline === true,
				status: typeof o.status === 'number' ? o.status : 0
			};
		}
		if (typeof o.message === 'string' && 'offline' in o) return o as unknown as Problem;
	}
	const text = (e instanceof Error ? e.message : String(e ?? 'unknown error')).trim();
	const at = text.indexOf('\nfix: ');
	return at < 0
		? { message: text, fix: null, offline: false, status: 0 }
		: { message: text.slice(0, at).trim(), fix: text.slice(at + 6).trim(), offline: false, status: 0 };
}

/** One line for a toast or an inline error. */
export function describe(p: Problem): string {
	return p.fix ? `${p.message}. Fix: ${p.fix}` : p.message;
}

/** Invokes a Rust command; rejects with a {@link Problem}. */
export async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
	try {
		return await invoke<T>(cmd, args);
	} catch (e) {
		throw toProblem(e);
	}
}

/** A viewer API call through the Rust side (which holds the token). */
export function api<T>(method: string, path: string, body?: unknown): Promise<T> {
	return call<T>('api', { method, path, body: body ?? null });
}

/** `?a=1&b=x` from the set values; `undefined`, `null`, `''` and `false` are left out. */
export function qs(params: Record<string, string | number | boolean | null | undefined>): string {
	const parts = Object.entries(params)
		.filter(([, v]) => v !== undefined && v !== null && v !== '' && v !== false)
		.map(([k, v]) => `${encodeURIComponent(k)}=${encodeURIComponent(String(v))}`);
	return parts.length ? `?${parts.join('&')}` : '';
}

export interface Status {
	version: string;
	pid: number;
	addr: string;
	home: string;
	started_at: string;
	uptime_secs: number;
	rss_bytes: number;
	db_bytes: number;
	embedder: string;
	model: string;
	memories: number;
	entities: number;
	links: number;
	sessions_open: number;
	sessions_total: number;
	flagged: number;
	sync: { repo: string; last_sync_at: string | null } | null;
}

export type Id = string | number;

/** An item named by id: `{"id":"e7","name":"AgentSuite"}`. */
export interface Ref {
	id: string;
	name: string | null;
}

export interface Session {
	id: Id;
	agent: string;
	model: string | null;
	purpose: string | null;
	client: string | null;
	project: Ref | null;
	started_at: string;
	last_seen_at: string | null;
	ended_at: string | null;
	end_kind: string | null;
	summary: string | null;
	next: (string | { text: string })[];
	calls: number;
	writes: number;
	last_tool: string | null;
	last_summary: string | null;
}

export interface MemoryItem {
	id: string;
	kind: string;
	title: string | null;
	snippet: string | null;
	entity: Ref | null;
	tags: string[];
	importance: number;
	pinned: boolean;
	source: string | null;
	review: string | null;
	created_by: string;
	updated_by: string | null;
	updated_at: string;
	deleted_at: string | null;
	score?: number;
}

export interface MemoryLink {
	id: string;
	rel: string;
	dir: 'out' | 'in';
	other: string;
	other_title: string | null;
	note: string | null;
}

export interface MemoryVersion {
	version: number;
	changed_by: string;
	changed_at: string;
	reason: string | null;
	data: Record<string, unknown> | null;
}

export interface Memory extends MemoryItem {
	text: string;
	version: number;
	created_at: string;
	session: string | null;
	deleted_by: string | null;
	deleted_reason: string | null;
	links: MemoryLink[];
	history: MemoryVersion[];
}

export interface TimelineEvent {
	id: string;
	ts: string;
	type: string;
	agent: string | null;
	session: Id | null;
	item: string | null;
	summary: string;
	data?: unknown;
}

export interface Snapshot {
	name: string;
	bytes: number;
	created_at: string;
	kind: 'daily' | 'pre-import' | string;
}

/** A page of `K` items plus the cursor of the next page. */
export type Listing<K extends string, T> = { [P in K]: T[] } & { next_cursor?: string | null; mode?: string };
