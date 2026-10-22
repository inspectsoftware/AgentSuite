import type { Id } from './api';

const PALETTE = 7;

/** A stable color per agent id (FNV-1a into a fixed palette of theme variables), the same in every view. */
export function agentColor(agent: string): string {
	if (agent === 'human') return 'var(--text)';
	if (agent === 'agentsuite') return 'var(--muted)';
	let h = 0x811c9dc5;
	for (let i = 0; i < agent.length; i++) {
		h ^= agent.charCodeAt(i);
		h = Math.imul(h, 0x01000193);
	}
	return `var(--agent-${(h >>> 0) % PALETTE})`;
}

/** `s5` for a session id sent as `5` or `"s5"`. */
export function sid(id: Id | null | undefined): string {
	if (id === null || id === undefined || id === '') return '';
	const s = String(id);
	return /^\d+$/.test(s) ? `s${s}` : s;
}

const pad = (n: number) => String(n).padStart(2, '0');

/** Local `HH:MM:SS`. */
export function clock(ts: string): string {
	const d = new Date(ts);
	return Number.isNaN(d.getTime()) ? '' : `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

/** Local `2026-10-22 14:32`. */
export function stamp(ts: string | null | undefined): string {
	if (!ts) return '';
	const d = new Date(ts);
	if (Number.isNaN(d.getTime())) return ts;
	return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

/**
 * A span of seconds: `45s`, `6m 10s`, `2h 14m`, `3d 4h`. `coarse` drops the seconds after the
 * first minute (`6m`), so a clock on screen repaints once a minute instead of every second.
 */
export function span(secs: number, coarse = false): string {
	const s = Math.max(0, Math.floor(secs));
	if (s < 60) return `${s}s`;
	if (s < 3600) return coarse ? `${Math.floor(s / 60)}m` : `${Math.floor(s / 60)}m ${s % 60}s`;
	if (s < 86400) return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
	return `${Math.floor(s / 86400)}d ${Math.floor((s % 86400) / 3600)}h`;
}

/** `just now`, `12 min ago`, `5h ago`, `3d ago`, else the date. */
export function ago(ts: string | null | undefined, now = Date.now()): string {
	if (!ts) return '';
	const t = new Date(ts).getTime();
	if (Number.isNaN(t)) return '';
	const s = Math.max(0, (now - t) / 1000);
	if (s < 60) return 'just now';
	if (s < 3600) return `${Math.floor(s / 60)} min ago`;
	if (s < 86400) return `${Math.floor(s / 3600)}h ago`;
	if (s < 7 * 86400) return `${Math.floor(s / 86400)}d ago`;
	return new Date(t).toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
}

/** `940 B`, `1.1 KB`, `176 MB`. */
export function bytes(n: number | null | undefined): string {
	if (!n || n < 0) return '0 B';
	if (n < 1024) return `${n} B`;
	const units = ['KB', 'MB', 'GB', 'TB'];
	let v = n / 1024;
	let u = 0;
	while (v >= 1024 && u < units.length - 1) {
		v /= 1024;
		u++;
	}
	return `${v < 10 ? v.toFixed(1) : Math.round(v)} ${units[u]}`;
}

/** `1,284`. */
export function count(n: number | null | undefined): string {
	return (n ?? 0).toLocaleString('en-US');
}

/** `1 memory`, `3 memories`. */
export function plural(n: number, one: string, many: string): string {
	return `${count(n)} ${n === 1 ? one : many}`;
}

/** The last part of a repo URL: `https://github.com/me/AgentSuite-brain.git` → `AgentSuite-brain`. */
export function repoName(url: string): string {
	return url.replace(/\/+$/, '').split(/[/:]/).pop()?.replace(/\.git$/, '') || url;
}
