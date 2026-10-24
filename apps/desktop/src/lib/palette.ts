// The command palette's query language and ranking (Ctrl/Cmd+K).

/** What the palette searches: everything, or one source picked by the first character. */
export type Mode = 'all' | 'actions' | 'agents' | 'entities' | 'ask';

const PREFIX: Record<string, Mode> = { '>': 'actions', '@': 'agents', '#': 'entities', '?': 'ask' };

/** `>snap` → actions "snap"; `@cl` → agents; `#agentsuite` → entities; `?why…` → ask; else all. */
export function parse(input: string): { mode: Mode; q: string } {
	const s = input.trimStart();
	const mode = PREFIX[s[0]];
	return mode ? { mode, q: s.slice(1).trim() } : { mode: 'all', q: s.trim() };
}

/** One palette entry. `kind` decides the icon, the badge and what Enter does. */
export interface Item {
	kind: 'action' | 'agent' | 'entity' | 'memory' | 'task' | 'file' | 'approval';
	id: string;
	label: string;
	/** Shown dimmed after the label (an id, a kind, a project). */
	hint?: string;
	/** Matched too, but not shown (synonyms of an action). */
	keywords?: string;
}

/**
 * How well `q` matches `text`, 0 for no match: whole text 1000, start 800, a word start 600, a
 * substring 400, the letters in order (fuzzy) up to 200. Shorter texts win ties.
 */
export function score(q: string, text: string): number {
	const query = q.toLowerCase().trim();
	const t = text.toLowerCase();
	if (!query) return 1;
	if (t === query) return 1000;
	const len = Math.min(text.length, 99) / 100;
	if (t.startsWith(query)) return 800 - len;
	const at = t.indexOf(query);
	if (at >= 0) return (/[\p{L}\p{N}]/u.test(t[at - 1]) ? 400 : 600) - len - Math.min(at, 99) / 1000;
	// Fuzzy: every query letter in order; runs of adjacent letters count more.
	let i = 0;
	let run = 0;
	let best = 0;
	for (const ch of t) {
		if (ch === query[i]) {
			i++;
			run++;
			best += run;
			if (i === query.length) break;
		} else run = 0;
	}
	if (i < query.length) return 0;
	return Math.min(200, 50 + (best * 100) / (query.length * (query.length + 1))) - len;
}

/** The best score over an item's label, hint and keywords; the label counts most. */
export function itemScore(q: string, it: Item): number {
	return Math.max(score(q, it.label), score(q, it.id) * 0.9, it.keywords ? score(q, it.keywords) * 0.85 : 0, it.hint ? score(q, it.hint) * 0.5 : 0);
}

/** Items matching `q`, best first (stable for equal scores), at most `limit`. */
export function rank(items: Item[], q: string, limit = 50): Item[] {
	return items
		.map((it, i) => ({ it, i, s: itemScore(q, it) }))
		.filter((x) => x.s > 0)
		.sort((a, b) => b.s - a.s || a.i - b.i)
		.slice(0, limit)
		.map((x) => x.it);
}

/**
 * Local matches and the daemon's memory search as one list: strong local matches (a name that
 * starts or has a word starting with the query) first, then the memories in search order,
 * then the weaker local ones.
 */
export function merge(local: Item[], memories: Item[], q: string, limit = 50): Item[] {
	const strong = local.filter((it) => itemScore(q, it) >= 590);
	const weak = local.filter((it) => !strong.includes(it));
	const seen = new Set<string>();
	return [...strong, ...memories, ...weak].filter((it) => !seen.has(`${it.kind}:${it.id}`) && seen.add(`${it.kind}:${it.id}`)).slice(0, limit);
}
