// Webhooks in Settings: hooks per API key, and what a try came to.

import type { Credential, Webhook } from './api';

/** Event types a webhook can ask for: the brain's timeline types without tool.called and note. */
export const HOOK_EVENTS = [
	'task.created',
	'task.changed',
	'task.claimed',
	'task.released',
	'memory.created',
	'memory.updated',
	'memory.merged',
	'memory.proposed',
	'memory.forgotten',
	'memory.restored',
	'decision.made',
	'entity.created',
	'entity.updated',
	'entity.forgotten',
	'entity.restored',
	'link.created',
	'link.updated',
	'link.forgotten',
	'link.restored',
	'digest.created',
	'session.started',
	'session.ended',
	'approval.requested',
	'approval.decided',
	'file.written',
	'file.changed',
	'question.answered',
	'scopes.changed',
	'env.created',
	'env.deleted',
	'plugin.loaded'
];

/** One API key (or an agent no live key holds any more) and its hooks. */
export interface KeyHooks {
	agent: string;
	key: Credential | null;
	hooks: Webhook[];
}

/** Every live API key with its hooks (none yet, too), then hooks whose key is revoked or gone. */
export function byKey(hooks: Webhook[], creds: Credential[]): KeyHooks[] {
	const keys = creds.filter((c) => c.kind === 'api_key' && c.status === 'active');
	const out: KeyHooks[] = keys.map((k) => ({ agent: k.agent, key: k, hooks: hooks.filter((h) => h.agent === k.agent) }));
	for (const h of hooks) {
		if (out.some((g) => g.agent === h.agent)) continue;
		out.push({ agent: h.agent, key: null, hooks: hooks.filter((x) => x.agent === h.agent) });
	}
	return out;
}

/** Event types typed comma- or space-separated; `*` alone means every type. */
export function eventList(text: string): string[] {
	const list = [...new Set(text.split(/[\s,]+/).filter(Boolean))];
	return list.includes('*') ? ['*'] : list;
}

/** A try's outcome in a few words: the error, `HTTP 500`, or the state. */
export function outcome(x: { state: string; status: number | null; error: string | null }): string {
	return x.error ?? (x.status ? `HTTP ${x.status}` : x.state);
}
