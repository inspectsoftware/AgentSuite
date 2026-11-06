import type { Id, TimelineEvent } from './api';
import { bytes, sid } from './format';

/** What `/api/events` sends (DESKTOP.md, "Live events"). */
export type LiveEvent =
	| {
			type: 'call';
			ts: string;
			/** null for calls made before `session_start` (`suite_help`). */
			agent: string | null;
			session: Id | null;
			tool: string;
			args: unknown;
			ok: boolean;
			error: string | null;
			ms: number;
			bytes: number;
			summary: string;
			preview: string | null;
	  }
	| { type: 'event'; ts: string; id: string; event: string; agent: string; session: Id | null; item: string | null; entity?: string | null; summary: string }
	| { type: 'note'; ts: string; agent: string; session: Id | null; text: string }
	| {
			type: 'session';
			ts: string;
			session: Id;
			agent: string;
			model: string | null;
			purpose: string | null;
			state: 'started' | 'ended';
			end_kind: string | null;
	  }
	/** What a running job printed (secrets redacted); `/api/events` only. */
	| { type: 'job.output'; ts: string; job: string; env: string; agent: string; session: Id | null; text: string }
	| { type: 'job.ended'; ts: string; job: string; env: string; agent: string; session: Id | null; entity: string | null; state: string; exit_code: number | null };

/** One line of the live stream. */
export interface Row {
	key: string;
	ts: string;
	agent: string;
	session: string;
	/** Tool name, event type, `note` or `session`. */
	tool: string;
	summary: string;
	result: string;
	failed: boolean;
	write: boolean;
	note: boolean;
	args: string | null;
	out: string | null;
}

/** Tools that write to the brain. */
export const WRITE_TOOLS = new Set(['brain_remember', 'brain_link', 'brain_forget', 'session_end']);
const WRITE_EVENTS = /^(memory|entity|link|decision|digest)\./;

/** Writes that are not tool calls: the human's edits and the daemon's own upkeep (digests). */
const OWN = new Set(['human', 'atoma']);

function row(ev: { ts: string; agent: string | null; session: Id | null }, key: string, rest: Partial<Row>): Row {
	return {
		key,
		ts: ev.ts,
		agent: ev.agent ?? 'unknown',
		session: sid(ev.session),
		tool: '',
		summary: '',
		result: '',
		failed: false,
		write: false,
		note: false,
		args: null,
		out: null,
		...rest
	};
}

/** A call summary without the tool name it starts with: `brain_search "q" -> 5 results` → `"q" -> 5 results`. */
export function bare(tool: string, summary: string): string {
	for (const lead of [`${tool}: `, `${tool} `]) if (summary.startsWith(lead)) return summary.slice(lead.length);
	return summary;
}

/**
 * What a human reads first in a successful call: the query, the title written, the session's
 * project and purpose. The result column already says what came back (`5 results`, `created m12`).
 */
export function headline(tool: string, args: unknown, summary: string): string {
	const a = (args && typeof args === 'object' ? args : {}) as Record<string, unknown>;
	const str = (v: unknown) => (typeof v === 'string' ? v : '');
	switch (tool) {
		case 'brain_search':
			if (str(a.query)) return `"${str(a.query)}"`;
			break;
		case 'brain_remember':
			if (str(a.title) || str(a.text)) return str(a.title) || str(a.text);
			break;
		case 'session_start':
			return [bare(tool, summary), str(a.project), str(a.purpose)].filter(Boolean).join(' · ');
		case 'session_end':
			if (str(a.summary)) return str(a.summary);
	}
	const rest = bare(tool, summary);
	// Only the outcome (`-> 5 events`), which the result column shows: the arguments say more.
	if (!rest.startsWith('->')) return rest;
	return Object.entries(a).map(([k, v]) => `${k} ${typeof v === 'string' ? v : JSON.stringify(v)}`).join(' · ') || rest;
}

/** Reply text, indented when it is whole JSON (a preview cut at 1,500 chars stays as sent). */
function pretty(text: string | null): string | null {
	try {
		return JSON.stringify(JSON.parse(text ?? ''), null, 2);
	} catch {
		return text;
	}
}

/** What a tool returned, in a few words: `5 results`, `created m12`, else its size. */
export function outcome(tool: string, preview: string | null, size: number): string {
	if (tool === 'session_start' && preview) return 'briefing';
	try {
		const v = JSON.parse(preview ?? '');
		if (Array.isArray(v?.results)) return `${v.results.length} result${v.results.length === 1 ? '' : 's'}`;
		if (Array.isArray(v?.events)) return `${v.events.length} event${v.events.length === 1 ? '' : 's'}`;
		if (typeof v?.action === 'string' && typeof v?.id === 'string') return `${v.action} ${v.id}`;
	} catch {
		// Markdown or a cut preview: fall back to the size.
	}
	return size ? bytes(size) : '';
}

/**
 * The stream row for a live event, or `null` for events the stream already shows another way:
 * an agent's timeline events come with its tool call, session starts and explicit ends are
 * `session_start`/`session_end` calls, and a `session_note` call arrives as its note. The
 * Timeline view shows everything.
 */
export function toRow(ev: LiveEvent, key: string): Row | null {
	switch (ev.type) {
		case 'call':
			if (ev.tool === 'session_note' && ev.ok) return null;
			return row(ev, key, {
				tool: ev.tool,
				// A failed call's preview is the error itself, which says more than "failed: <code>".
				summary: ev.ok ? headline(ev.tool, ev.args, ev.summary) : bare(ev.tool, ev.preview?.split('\n')[0] || ev.summary),
				result: ev.ok ? [outcome(ev.tool, ev.preview, ev.bytes), `${Math.round(ev.ms)} ms`].filter(Boolean).join(' · ') : `failed · ${ev.error ?? 'error'}`,
				failed: !ev.ok,
				write: ev.ok && WRITE_TOOLS.has(ev.tool),
				args: ev.args === null || ev.args === undefined ? null : JSON.stringify(ev.args, null, 2),
				out: pretty(ev.preview)
			});
		case 'note':
			return row(ev, key, { tool: 'note', summary: ev.text, note: true, out: 'Shown in Live and the timeline only' });
		case 'event':
			if (!OWN.has(ev.agent)) return null;
			return row(ev, key, { tool: ev.event, summary: ev.summary, result: ev.item ?? '', write: WRITE_EVENTS.test(ev.event) });
		case 'session':
			if (ev.state !== 'ended' || ev.end_kind === 'explicit') return null;
			return row(ev, key, {
				tool: 'session',
				summary: `${sid(ev.session)} ended (${ev.end_kind === 'human' ? 'by you' : 'idle or disconnected'})`
			});
		case 'job.ended':
			return row(ev, key, {
				tool: 'job',
				summary: `${ev.job} in ${ev.env} ${ev.state}${ev.exit_code === null ? '' : ` (exit ${ev.exit_code})`}`,
				result: ev.job,
				failed: ev.state !== 'done' || (ev.exit_code ?? 0) !== 0
			});
		// Environments shows it, live; the stream would drown in it.
		case 'job.output':
			return null;
	}
}

/** A row for a stored timeline event, to fill the stream when the app opens. */
export function fromTimeline(e: TimelineEvent): Row | null {
	const data = (e.data && typeof e.data === 'object' ? e.data : {}) as Record<string, unknown>;
	if (e.type === 'tool.called') {
		const tool = typeof data.tool === 'string' ? data.tool : 'call';
		const ms = typeof data.ms === 'number' ? `${Math.round(data.ms)} ms` : '';
		return row(e, e.id, { tool, summary: bare(tool, e.summary), result: ms, write: WRITE_TOOLS.has(tool) });
	}
	if (e.type === 'note') return row(e, e.id, { tool: 'note', summary: e.summary, note: true });
	if (!e.type.startsWith('session.') && !OWN.has(e.agent ?? '')) return null;
	return row(e, e.id, { tool: e.type, summary: e.summary, result: e.item ?? '', write: WRITE_EVENTS.test(e.type) });
}

/**
 * The newest `max` timeline events, and the cursor that makes "Load older" continue at the newest
 * stored event (`t<n>`) cut off; none when only live rows were cut.
 */
// ponytail: live calls and notes carry no timeline id, so once only they are cut, "Load older"
// skips their stored rows; a filter toggle reloads the exact list. Send the id with `call` to fix.
export function capTimeline(events: TimelineEvent[], max: number): { events: TimelineEvent[]; next?: string } {
	const cut = events.slice(max).find((e) => /^t\d+$/.test(e.id));
	return { events: events.slice(0, max), next: cut && `b${Number(cut.id.slice(1)) + 1}` };
}

/** Activity in one time slot of a barcode. */
export interface Bucket {
	calls: number;
	writes: number;
	failed: number;
}

/**
 * Activity per time slot, oldest first: `n` slots of `spanMs / n` ending at `now`, from the rows
 * held (notes and session ends are not activity). With `agent`, only that agent's rows.
 */
export function buckets(rows: readonly Row[], now: number, spanMs: number, n: number, agent?: string): Bucket[] {
	const out = Array.from({ length: n }, () => ({ calls: 0, writes: 0, failed: 0 }));
	const start = now - spanMs;
	for (const r of rows) {
		if (r.note || r.tool === 'session' || (agent !== undefined && r.agent !== agent)) continue;
		const t = Date.parse(r.ts);
		if (!(t >= start && t <= now)) continue;
		const b = out[Math.min(n - 1, Math.floor(((t - start) * n) / spanMs))];
		b.calls++;
		if (r.write) b.writes++;
		if (r.failed) b.failed++;
	}
	return out;
}

/** Stream filter: `all`, `writes`, or an agent id. */
export function shown(r: Row, filter: string): boolean {
	return filter === 'all' || (filter === 'writes' ? r.write : r.agent === filter);
}
