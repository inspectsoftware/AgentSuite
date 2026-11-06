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
	/** Remote mode as the daemon started it. */
	remote?: RemoteStatus;
}

export interface RemoteStatus {
	enabled: boolean;
	addr?: string;
	names?: string[];
	fingerprint?: string;
	cert_file?: string;
	self_signed?: boolean;
	urls?: string[];
	error?: string;
}

/** `GET /api/connectors`. */
export interface Connectors {
	connectors: { name: string; scope: string; ready: boolean; detail: string; actions: string[]; agents: string[] }[];
	profiles: { browser: string; profile: string; dir: string }[];
}

export type Id = string | number;

/** An item named by id: `{"id":"e7","name":"Atoma"}`. */
export interface Ref {
	id: string;
	name: string | null;
}

/** An agent as `/api/agents` lists it. */
export interface Agent {
	id: string;
	name: string;
	model: string | null;
	models: string[];
	created_at: string;
	last_seen_at: string;
	scopes: string[];
	sessions_open: number;
	sessions_total: number;
	credentials: number;
	memories: number;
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

/** An entity row in `/api/entities` lists. */
export interface EntityItem {
	id: string;
	kind: string;
	name: string;
	summary: string;
	status: string | null;
	importance: number;
	pinned: boolean;
	memories: number;
}

/** `/api/entities/{id}`: the row, its 20 newest memories, links and replaced versions. */
export interface Entity extends Omit<EntityItem, 'memories'> {
	source: string;
	created_by: string;
	session: string | null;
	created_at: string;
	updated_by: string;
	updated_at: string;
	version: number;
	deleted_at: string | null;
	memories: { id: string; kind: string; title: string; updated_at: string }[];
	memories_total: number;
	links: MemoryLink[];
	history: MemoryVersion[];
}

/** An approval as `/api/approvals` lists it; `details` depends on the kind (a delete's: `{ids, reason}`). */
export interface Approval {
	id: string;
	kind: string;
	agent: string;
	session: Id | null;
	subject: string;
	reason: string | null;
	details: Record<string, unknown> | null;
	status: 'pending' | 'approved' | 'denied' | 'expired';
	created_at: string;
	expires_at: string | null;
	decided_at: string | null;
	decided_by: string | null;
	note?: string | null;
	/** When an approved terminal command ran (each approval runs it once). */
	used_at?: string | null;
	/**
	 * What deciding would do, as the daemon sees it now: a delete's items (`found`, `forgotten`),
	 * a scope's meaning and the agent's current scopes; null for other kinds.
	 */
	preview?: {
		items?: { id: string; kind?: string; title?: string; found: boolean; forgotten?: boolean }[];
		grants?: string;
		agent_scopes?: string[];
	} | null;
}

/** An agent token or API key (never its secret, except once in the answer that creates it). */
export interface Credential {
	id: number;
	kind: 'agent' | 'api_key';
	name: string;
	agent: string;
	prefix: string;
	scopes: string[];
	rate_limit_per_min: number | null;
	created_at: string;
	expires_at: string | null;
	last_used_at: string | null;
	revoked_at: string | null;
	status: 'active' | 'expired' | 'revoked';
	secret?: string;
	note?: string;
}

/** A watcher item: what changed, where, and for which project. */
export interface InboxItem {
	id: string;
	kind: string;
	summary: string;
	data: Record<string, unknown> | null;
	project: Ref | null;
	created_at: string;
}

/** An environment as `/api/envs` lists it (`env_list` plus who made it). */
export interface Env {
	name: string;
	state: 'creating' | 'ready' | 'failed';
	/** docker, podman, uv or venv. */
	runtime: string;
	image?: string;
	python?: string;
	packages: string[];
	network: boolean;
	/** Names of the keychain secrets its jobs get. */
	secrets?: string[];
	size?: number;
	error?: string;
	last_used?: string;
	/** Jobs running in it now (`j7`). */
	running?: string[];
	/** The job that built it. */
	job?: string | null;
	created_by?: string;
	created_at?: string;
}

/** `/api/envs`: what new environments get here, whether that is a sandbox, and the envs. */
export interface EnvList {
	runtime: string;
	sandboxed: boolean;
	envs: Env[];
	note?: string;
}

/** A job (`j5`): an env's creation or one command. `output` is raw head and tail (so far, while it runs). */
export interface Job {
	id: string;
	kind: 'create' | 'exec';
	env: string;
	cmd: string;
	project: string | null;
	state: 'running' | 'done' | 'failed' | 'timeout' | 'lost';
	exit_code: number | null;
	error: string | null;
	output: string;
	bytes: number;
	/** The full log, relative to the project workspace (exec jobs). */
	log: string | null;
	agent: string;
	session: string | null;
	started_at: string;
	ended_at: string | null;
	ms: number | null;
}

/** What a plugin version's approval shows the human (and the Plugins view's source viewer). */
export interface PluginReview {
	plugin?: string;
	version?: number;
	tool?: string;
	language?: string;
	capabilities?: string[];
	http_allow?: string[];
	manifest?: unknown;
	description?: string;
	input_schema?: unknown;
	sha256?: string;
	built_with?: string;
	source?: string;
	approval?: string;
	status?: Approval['status'];
	decided_by?: string | null;
	decided_at?: string | null;
}

/** A plugin as `/api/plugins` lists it; `/api/plugins/{name}` adds `review`, `description`, `log`, `last_error`. */
export interface Plugin {
	name: string;
	tool: string;
	state: 'building' | 'pending' | 'active' | 'disabled' | 'failed' | 'replaced';
	version: number;
	language: string;
	capabilities: string[];
	calls: number;
	http_allow?: string[];
	approval?: string;
	note?: string;
	errors?: string[];
	/** A newer version than the main one (pending, building, failed). */
	latest?: { version: number; state: Plugin['state']; approval?: string; note?: string; errors?: string[]; review?: PluginReview | null };
	description?: string;
	last_error?: string;
	log?: string;
	review?: PluginReview | null;
}

/** The last try of a webhook. */
export interface HookTry {
	state: string;
	status: number | null;
	error: string | null;
	at: string | null;
}

/** A webhook (`w3`), owned by an API key's agent; never its secret. */
export interface Webhook {
	id: string;
	url: string;
	events: string[];
	project: string | null;
	agent: string;
	created_at: string;
	pending: number;
	delivered: number;
	failed: number;
	last: HookTry | null;
	/** Only in the answer that creates it. */
	secret?: string;
	note?: string;
}

/** One event sent (or to be sent) to a webhook. */
export interface Delivery {
	id: string;
	event: string;
	type: string;
	state: 'pending' | 'delivered' | 'failed';
	attempts: number;
	status: number | null;
	error: string | null;
	created_at: string;
	last_attempt_at: string | null;
	next_attempt_at: string | null;
	delivered_at: string | null;
}

/** An env secret's name, the envs asking for it, and whether the OS keychain holds it. Never a value. */
export interface Secret {
	name: string;
	envs: string[];
	set: boolean;
}
