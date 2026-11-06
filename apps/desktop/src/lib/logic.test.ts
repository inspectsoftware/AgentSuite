import { describe, expect, it, vi } from 'vitest';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

import { describe as describeProblem, qs, toProblem } from './api';
import { readKey, parseValue, setKey, tomlValue } from './config';
import { agentColor, ago, bytes, clock, sid, span } from './format';
import { bare, buckets, capTimeline, fromTimeline, outcome, shown, toRow, type LiveEvent } from './live';
import { History, daemonInTheWay, needsStoppedDaemon, replaceRefusal, splitArgs } from './terminal';

const call = (over: Partial<Extract<LiveEvent, { type: 'call' }>> = {}): LiveEvent => ({
	type: 'call',
	ts: '2026-10-22T14:32:07.000Z',
	agent: 'claude-code',
	session: 214,
	tool: 'brain_search',
	args: { query: 'sync' },
	ok: true,
	error: null,
	ms: 21.6,
	bytes: 1100,
	summary: 'brain_search "sync" -> 2 results',
	preview: '{"results":[{"id":"m1"},{"id":"m2"}],"mode":"hybrid"}',
	...over
});

describe('activity barcode', () => {
	const now = Date.parse('2026-10-22T14:40:00.000Z');
	const at = (s: number, over: Partial<Extract<LiveEvent, { type: 'call' }>> = {}, key = `k${s}`) => toRow(call({ ts: new Date(now - s * 1000).toISOString(), ...over }), key)!;

	it('puts each row in its slot, oldest first, and leaves notes and old rows out', () => {
		const rows = [
			at(5),
			at(5, { tool: 'brain_remember', summary: 'brain_remember m9' }, 'w'),
			at(65, { ok: false, error: 'rate_limited' }, 'f'),
			at(700),
			{ ...at(5), note: true, key: 'n' }
		];
		const b = buckets(rows, now, 600_000, 10);
		expect(b).toHaveLength(10);
		expect(b[9]).toEqual({ calls: 2, writes: 1, failed: 0 });
		expect(b[8]).toEqual({ calls: 1, writes: 0, failed: 1 });
		expect(b.slice(0, 8).every((x) => x.calls === 0)).toBe(true);
	});

	it('counts one agent only when asked', () => {
		const rows = [at(5), at(6, { agent: 'codex' }, 'c')];
		expect(buckets(rows, now, 600_000, 4, 'codex')[3].calls).toBe(1);
		expect(buckets(rows, now, 600_000, 4)[3].calls).toBe(2);
	});
});

describe('live stream rows', () => {
	it('formats calls with their outcome, timing and arguments', () => {
		const r = toRow(call(), 'k1')!;
		expect(r).toMatchObject({ tool: 'brain_search', agent: 'claude-code', session: 's214', summary: '"sync"', result: '2 results · 22 ms', write: false, failed: false });
		const remember = call({ tool: 'brain_remember', args: { title: 'Sync is single-writer', text: 'x' }, summary: 'brain_remember m9 created' });
		expect(toRow(remember, 'k')!.summary).toBe('Sync is single-writer');
		const start = call({ tool: 'session_start', args: { agent_name: 'a', project: 'Atoma', purpose: 'fix sync' }, summary: 's4' });
		expect(toRow(start, 'k')!.summary).toBe('s4 · Atoma · fix sync');
		expect(toRow(call({ tool: 'brain_link', args: {}, summary: 'brain_link 1 link' }), 'k')!.summary).toBe('1 link');
		expect(toRow(call({ tool: 'timeline_query', args: { limit: 5, types: ['note'] }, summary: 'timeline_query -> 2 events' }), 'k')!.summary).toBe('limit 5 · types ["note"]');
		expect(r.args).toBe('{\n  "query": "sync"\n}');
		expect(r.out).toContain('\n  "results": [');
		expect(toRow(call({ preview: '{"cut' }), 'k')!.out).toBe('{"cut');
		expect(toRow(call({ tool: 'brain_remember', preview: '{"id":"m9","action":"created"}' }), 'k')!).toMatchObject({ result: 'created m9 · 22 ms', write: true });
		expect(toRow(call({ ok: false, error: 'rate_limited', tool: 'brain_remember', preview: 'brain_remember: wait 12 s\nfix: retry' }), 'k')!).toMatchObject({
			summary: 'wait 12 s',
			result: 'failed · rate_limited',
			failed: true,
			write: false
		});
		expect(bare('brain_link', 'brain_link 1 entities, 1 links')).toBe('1 entities, 1 links');
		expect(bare('brain_get', 'started s1')).toBe('started s1');
		expect(toRow(call({ args: null }), 'k')!.args).toBeNull();
		expect(toRow(call({ tool: 'session_note' }), 'k')).toBeNull();
	});

	it('falls back to the reply size, and calls a briefing a briefing', () => {
		expect(outcome('brain_get', '{"id":"m1","kind":"fact"', 1126)).toBe('1.1 KB');
		expect(outcome('session_start', '# Briefing', 1412)).toBe('briefing');
		expect(outcome('timeline_query', '{"events":[{}]}', 10)).toBe('1 event');
		expect(outcome('x', null, 0)).toBe('');
	});

	it('shows notes in italics and hides what a call already shows', () => {
		expect(toRow({ type: 'note', ts: 't', agent: 'a', session: 's3', text: 'Checking' }, 'k')).toMatchObject({ tool: 'note', note: true, summary: 'Checking', session: 's3' });
		const ev = (agent: string): LiveEvent => ({ type: 'event', ts: 't', id: 't9', event: 'memory.created', agent, session: null, item: 'm9', summary: 'created m9' });
		expect(toRow(ev('claude-code'), 'k')).toBeNull();
		expect(toRow(ev('human'), 'k')).toMatchObject({ tool: 'memory.created', write: true, result: 'm9' });
		expect(toRow(ev('atoma'), 'k')).not.toBeNull();
		const session = (state: 'started' | 'ended', end_kind: string | null): LiveEvent => ({ type: 'session', ts: 't', session: 5, agent: 'a', model: null, purpose: null, state, end_kind });
		expect(toRow(session('started', null), 'k')).toBeNull();
		expect(toRow(session('ended', 'explicit'), 'k')).toBeNull();
		expect(toRow(session('ended', 'auto'), 'k')!.summary).toBe('s5 ended (idle or disconnected)');
		expect(toRow(session('ended', 'human'), 'k')!.summary).toBe('s5 ended (by you)');
	});

	it('fills the stream from the timeline with the same rules', () => {
		const t = (type: string, agent = 'claude-code', data: unknown = null) => ({ id: 't1', ts: 't', type, agent, session: 's1', item: 'm1', summary: 'sum', data });
		expect(fromTimeline({ ...t('tool.called', 'a', { tool: 'brain_remember', ms: 9.4 }), summary: 'brain_remember m4' })).toMatchObject({ tool: 'brain_remember', summary: 'm4', result: '9 ms', write: true });
		expect(fromTimeline(t('tool.called'))!.tool).toBe('call');
		expect(fromTimeline(t('note'))).toMatchObject({ note: true, tool: 'note' });
		expect(fromTimeline(t('session.started'))).toMatchObject({ tool: 'session.started' });
		expect(fromTimeline(t('memory.created'))).toBeNull();
		expect(fromTimeline(t('digest.created', 'atoma'))).toMatchObject({ write: true });
	});

	it('filters by agent or writes', () => {
		const r = toRow(call({ tool: 'brain_link', preview: '{}' }), 'k')!;
		expect(shown(r, 'all')).toBe(true);
		expect(shown(r, 'writes')).toBe(true);
		expect(shown(r, 'claude-code')).toBe(true);
		expect(shown(r, 'qwen-coder')).toBe(false);
		expect(shown(toRow(call(), 'k')!, 'writes')).toBe(false);
	});

	it('caps the timeline and continues "Load older" below what it cut', () => {
		const ev = (id: string) => ({ id, ts: 't', type: 'note', agent: 'a', session: 's1', item: null, summary: '' });
		const list = [ev('live2'), ev('t9'), ev('live1'), ev('t7'), ev('t6')];
		expect(capTimeline(list, 9)).toEqual({ events: list, next: undefined });
		expect(capTimeline(list, 2)).toEqual({ events: list.slice(0, 2), next: 'b8' });
		expect(capTimeline(list, 1).next).toBe('b10');
		expect(capTimeline([ev('live2'), ev('live1')], 1).next).toBeUndefined();
	});
});

describe('formatting', () => {
	it('gives each agent a stable palette color and reserved ids neutral ones', () => {
		expect(agentColor('claude-code')).toBe(agentColor('claude-code'));
		expect(agentColor('claude-code')).toMatch(/^var\(--agent-[0-6]\)$/);
		const colors = new Set(['claude-code', 'qwen-coder', 'llama-local', 'gpt', 'gemini', 'cursor'].map(agentColor));
		expect(colors.size).toBeGreaterThan(2);
		expect(agentColor('human')).toBe('var(--text)');
		expect(agentColor('atoma')).toBe('var(--muted)');
	});

	it('formats ids, times and sizes', () => {
		expect(sid(5)).toBe('s5');
		expect(sid('s5')).toBe('s5');
		expect(sid(null)).toBe('');
		expect(clock('2026-10-22T14:32:07Z')).toMatch(/^\d\d:\d\d:\d\d$/);
		expect(clock('nope')).toBe('');
		expect(span(8040)).toBe('2h 14m');
		expect(span(370)).toBe('6m 10s');
		expect(span(370, true)).toBe('6m');
		expect(span(45, true)).toBe('45s');
		const now = Date.parse('2026-10-22T12:00:00Z');
		expect(ago('2026-10-22T11:48:00Z', now)).toBe('12 min ago');
		expect(ago('2026-10-22T07:00:00Z', now)).toBe('5h ago');
		expect(ago('2026-10-22T11:59:30Z', now)).toBe('just now');
		expect(bytes(940)).toBe('940 B');
		expect(bytes(1126)).toBe('1.1 KB');
		expect(bytes(176 * 1024 * 1024)).toBe('176 MB');
	});
});

describe('terminal', () => {
	it('splits arguments with quotes and keeps Windows paths', () => {
		expect(splitArgs('export D:\\brain-backup')).toEqual(['export', 'D:\\brain-backup']);
		expect(splitArgs('  import "C:\\My Backups\\b"  --yes ')).toEqual(['import', 'C:\\My Backups\\b', '--yes']);
		expect(splitArgs("search 'a b' c")).toEqual(['search', 'a b', 'c']);
		expect(splitArgs('x ""')).toEqual(['x', '']);
		expect(splitArgs('   ')).toEqual([]);
	});

	it('walks the history with up and down', () => {
		const h = new History(['status']);
		h.push('sync');
		h.push('sync');
		h.push('  ');
		expect(h.items).toEqual(['status', 'sync']);
		expect(h.up()).toBe('sync');
		expect(h.up()).toBe('status');
		expect(h.up()).toBe('status');
		expect(h.down()).toBe('sync');
		expect(h.down()).toBe('');
		const capped = new History([], 2);
		['a', 'b', 'c'].forEach((c) => capped.push(c));
		expect(capped.items).toEqual(['b', 'c']);
	});

	it('knows which commands need the daemon stopped', () => {
		expect(needsStoppedDaemon(['import', 'D:\\x'])).toBe(true);
		expect(needsStoppedDaemon(['restore', 'brain-2026-10-21.db'])).toBe(true);
		expect(needsStoppedDaemon(['export', 'D:\\x'])).toBe(false);
		expect(needsStoppedDaemon(['import', '--yes'])).toBe(false);
		expect(daemonInTheWay(['atomad: https://x has a brain to import, but atomad is running for this home'])).toBe(true);
		expect(daemonInTheWay(['atomad: atomad is running for this home, and import replaces its brain.db', 'fix: atomad stop, then atomad import D:/x --yes'])).toBe(true);
		expect(daemonInTheWay(['atomad: cannot read D:/x/brain/manifest.json: not found'])).toBe(false);
		expect(daemonInTheWay(['pushed'])).toBe(false);
	});

	it('refuses an import or restore the CLI would refuse, before the daemon is stopped', () => {
		expect(replaceRefusal(['import', 'D:\\My Export'], null)).toEqual([
			'import replaces this brain (it is snapshotted first) and restarts the daemon, so connected agents must reconnect',
			'import "D:\\My Export" --yes'
		]);
		expect(replaceRefusal(['import', 'D:\\x', '--yes'], null)).toBeNull();
		expect(replaceRefusal(['restore', 'a.db', '-y'], ['a.db'])).toBeNull();
		expect(replaceRefusal(['restore', 'nope.db', '--yes'], ['a.db', 'b.db'])).toEqual(['there is no snapshot nope.db', 'restore one of: a.db, b.db']);
		expect(replaceRefusal(['restore', 'x.db', '--yes'], null)).toBeNull();
	});
});

describe('errors', () => {
	it('maps every rejection to a problem with a fix', () => {
		expect(toProblem({ error: 'Atoma is not running', fix: 'start the daemon', status: 0, offline: true })).toEqual({
			message: 'Atoma is not running',
			fix: 'start the daemon',
			offline: true,
			status: 0
		});
		expect(toProblem({ error: 'bad', fix: null, status: 400, offline: false })).toMatchObject({ fix: null, status: 400 });
		expect(toProblem('atomad: nope\nfix: atomad stop')).toEqual({ message: 'atomad: nope', fix: 'atomad stop', offline: false, status: 0 });
		expect(toProblem(new Error('boom'))).toMatchObject({ message: 'boom', fix: null });
		const p = toProblem({ error: 'x', fix: 'y', status: 1, offline: false });
		expect(toProblem(p)).toBe(p);
		expect(toProblem(undefined).message).toBe('unknown error');
		expect(describeProblem(p)).toBe('x. Fix: y');
	});

	it('builds query strings from set values only', () => {
		expect(qs({ query: 'a b', kind: '', flagged: false, deleted: true, limit: 50, cursor: null })).toBe('?query=a%20b&deleted=true&limit=50');
		expect(qs({})).toBe('');
	});
});

describe('config.toml edits', () => {
	const text = `# Atoma daemon settings\n\n[server]\nbind = "127.0.0.1:7878"\n\n[embedding]\n# comment\nmodel = "bge-small-en-v1.5"  # the model\nidle_unload_secs = 600\n\n[limits]\nwrites_per_minute = 60\n`;

	it('reads keys by section', () => {
		expect(parseValue(readKey(text, 'embedding', 'model'))).toBe('bge-small-en-v1.5');
		expect(parseValue(readKey(text, 'embedding', 'idle_unload_secs'))).toBe(600);
		expect(readKey(text, 'server', 'model')).toBeNull();
		expect(readKey(text, 'sync', 'repo')).toBeNull();
	});

	it('sets keys and keeps comments, adding missing keys and sections', () => {
		let t = setKey(text, 'embedding', 'model', tomlValue('hash'));
		expect(t).toContain('model = "hash"  # the model');
		expect(t).toContain('# comment');
		t = setKey(t, 'limits', 'forgets_per_session', tomlValue(7));
		expect(readKey(t, 'limits', 'forgets_per_session')).toBe('7');
		expect(t.indexOf('forgets_per_session')).toBeGreaterThan(t.indexOf('writes_per_minute'));
		t = setKey(t, 'sync', 'repo', tomlValue('https://github.com/me/brain'));
		expect(t.trimEnd().endsWith('[sync]\nrepo = "https://github.com/me/brain"')).toBe(true);
		expect(parseValue(readKey(t, 'sync', 'repo'))).toBe('https://github.com/me/brain');
		expect(setKey('a = 1\r\n[x]\r\nb = 2\r\n', 'x', 'b', '3')).toBe('a = 1\r\n[x]\r\nb = 3\r\n');
	});
});
